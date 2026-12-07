//! Outlook / Microsoft 365 calendars through Microsoft Graph (v1.0), for work,
//! school and personal Microsoft accounts.
//!
//! An object is a series master with its changed instances
//! (`exceptionOccurrences`) and deleted ones (`cancelledOccurrences`), or one
//! single event. `href` is the Graph event id of the master or single event.
//!
//! - The UID: Graph makes its own `iCalUId` and won't take ours, so events
//!   made here carry our UID in an extended property and keep it; events made
//!   in Outlook use their `iCalUId`.
//! - Every pull lists the whole calendar (v1.0 has no change tracking for a
//!   calendar without a date window). Series masters are read again with their
//!   instances; unchanged objects are skipped by the engine through the etag,
//!   which is the master's `changeKey` joined with its instances'.
//! - Times are read in UTC (`Prefer: outlook.timezone`) and shown in the
//!   event's zone, which Outlook names the Windows way ("W. Europe Standard
//!   Time"); `winzones.rs` maps those to IANA names and back.
//! - Repeats: Outlook's patterns map to RRULEs and back. A rule Outlook can't
//!   hold (hourly, several month days, extra dates) is refused with a message.
//!   Deleting one instance deletes it on the server; a deleted instance can't
//!   be brought back from here.
//! - Bodies are read and written as plain text.
//! - One reminder per event in Outlook: the earliest one is kept.
//! - Guests: Outlook emails a meeting's guests itself when its organizer
//!   changes it; Graph has no switch to stop that. A guest's answer goes up
//!   with accept / tentativelyAccept / decline (`sendResponse` = notify).
//! - Teams links come from `onlineMeeting` and are not written back.
//!
//! `raw` is `{"master": <event JSON>, "exceptions": [<event JSON>…]}`.

use std::time::Duration;

use chrono::{DateTime, Datelike, NaiveDate, NaiveDateTime, NaiveTime, Utc, Weekday};
use chrono_tz::Tz;
use serde_json::{Map, Value, json};
use ureq::Agent;

use super::winzones::WINDOWS_ZONES;
use super::{Change, Error, Provider, Pull, RemoteCalendar, RemoteObject, Result, http_error};
use crate::model::{Attendee, Event, Partstat, Status};
use crate::oauth::{OAuthTokens, url_encode};
use crate::tz;

const BASE: &str = "https://graph.microsoft.com/v1.0";
/// Our UID on events made here (a named MAPI property in our own namespace).
const UID_PROP: &str = "String {9b4f369f-a0f3-49b0-a1f7-9ef0453ed966} Name CalinatorUID";
/// The event fields Calinator reads.
const FIELDS: &str = "id,iCalUId,subject,body,location,start,end,isAllDay,isCancelled,isOrganizer,type,seriesMasterId,\
recurrence,originalStart,originalStartTimeZone,organizer,attendees,isReminderOn,reminderMinutesBeforeStart,onlineMeeting,\
lastModifiedDateTime,changeKey,responseStatus";
/// Times in UTC, bodies as plain text.
const PREFER: &str = "outlook.timezone=\"UTC\", outlook.body-content-type=\"text\"";

/// One Microsoft account.
pub struct Outlook {
    agent: Agent,
    tokens: OAuthTokens,
    email: String,
    base: String,
    /// The user's addresses, read once per sync.
    addresses: Option<Vec<String>>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Method {
    Get,
    Post,
    Patch,
    Delete,
}

impl Outlook {
    /// `email`: the account's address (from the login).
    pub fn new(tokens: OAuthTokens, email: String) -> Self {
        Self::with_base(tokens, email, BASE)
    }

    /// Talks to another Graph address (a test server).
    pub fn with_base(tokens: OAuthTokens, email: String, base: &str) -> Self {
        let config = Agent::config_builder().timeout_global(Some(Duration::from_secs(30))).http_status_as_error(false).build();
        Outlook { agent: Agent::new_with_config(config), tokens, email, base: base.trim_end_matches('/').to_string(), addresses: None }
    }

    /// One call, any status. On 401 the token is refreshed once and the call retried.
    fn request(&mut self, method: Method, url: &str, body: Option<&str>) -> Result<(u16, String)> {
        let token = self.tokens.token()?;
        let (mut status, mut text) = call(&self.agent, method, url, body, &token)?;
        if status == 401 {
            let token = self.tokens.refresh()?;
            (status, text) = call(&self.agent, method, url, body, &token)?;
        }
        Ok((status, text))
    }

    /// One call; the reply body of a 2xx answer.
    fn send(&mut self, method: Method, url: &str, body: Option<&str>) -> Result<String> {
        let (status, text) = self.request(method, url, body)?;
        if (200..300).contains(&status) { Ok(text) } else { Err(status_error(status, &text)) }
    }

    fn get(&mut self, url: &str) -> Result<Value> {
        serde_json::from_str(&self.send(Method::Get, url, None)?).map_err(parse_error)
    }

    /// Every item of a listing, all pages.
    fn list(&mut self, url: &str) -> Result<Vec<Value>> {
        let mut items = Vec::new();
        let mut next = Some(url.to_string());
        while let Some(url) = next {
            let mut v = self.get(&url)?;
            if let Value::Array(a) = v["value"].take() {
                items.extend(a);
            }
            next = v["@odata.nextLink"].as_str().map(str::to_string);
        }
        Ok(items)
    }

    fn event_url(&self, id: &str) -> String {
        format!("{}/me/events/{}", self.base, url_encode(id))
    }

    /// A single event, or a series master with its changed and deleted instances.
    fn read_event(&mut self, id: &str) -> Result<Value> {
        let url = format!(
            "{}?$select={}&$expand={}",
            self.event_url(id),
            url_encode(&format!("{FIELDS},cancelledOccurrences")),
            url_encode(&format!("exceptionOccurrences($select={FIELDS}),{}", uid_expand()))
        );
        self.get(&url)
    }

    /// The object as the server has it, from a listed event.
    fn object_of(&mut self, listed: Value) -> Result<RemoteObject> {
        let me = self.addresses()?;
        let v = if listed["type"].as_str() == Some("seriesMaster") { self.read_event(&id_of(&listed)?)? } else { listed };
        Ok(object(&v, &me))
    }

    /// The user's own addresses.
    fn addresses(&mut self) -> Result<Vec<String>> {
        if let Some(a) = &self.addresses {
            return Ok(a.clone());
        }
        let v = self.get(&format!("{}/me?$select=mail,userPrincipalName", self.base))?;
        let mut a: Vec<String> = [v["mail"].as_str(), v["userPrincipalName"].as_str(), Some(self.email.as_str())]
            .into_iter()
            .flatten()
            .filter(|s| s.contains('@'))
            .map(str::to_lowercase)
            .collect();
        a.sort();
        a.dedup();
        self.addresses = Some(a.clone());
        Ok(a)
    }

    /// The id of one instance of a series, by its original start.
    fn instance_id(&mut self, master: &str, original: DateTime<Utc>, all_day: bool, zone: Tz) -> Result<Option<String>> {
        let fmt = |t: DateTime<Utc>| t.format("%Y-%m-%dT%H:%M:%SZ").to_string();
        let url = format!(
            "{}/instances?startDateTime={}&endDateTime={}&$select=id,originalStart",
            self.event_url(master),
            url_encode(&fmt(original - chrono::Duration::days(1))),
            url_encode(&fmt(original + chrono::Duration::days(2)))
        );
        let found = self.list(&url)?.into_iter().find(|i| {
            let Some(at) = i["originalStart"].as_str().and_then(parse_utc) else { return false };
            if all_day { tz::local(at, zone).date() == tz::local(original, zone).date() } else { at == original }
        });
        Ok(found.and_then(|i| i["id"].as_str().map(str::to_string)))
    }

    /// Deletes one instance of a series. Ok when already gone.
    fn delete_instance(&mut self, master: &str, original: DateTime<Utc>, all_day: bool, zone: Tz) -> Result<()> {
        let Some(id) = self.instance_id(master, original, all_day, zone)? else { return Ok(()) };
        match self.send(Method::Delete, &self.event_url(&id), None) {
            Ok(_) | Err(Error::NotFound) => Ok(()),
            Err(e) => Err(e),
        }
    }
}

fn call(agent: &Agent, method: Method, url: &str, body: Option<&str>, token: &str) -> Result<(u16, String)> {
    let auth = format!("Bearer {token}");
    let res = match method {
        Method::Get | Method::Delete => {
            let req = if method == Method::Get { agent.get(url) } else { agent.delete(url) };
            req.header("Authorization", auth.as_str()).header("Accept", "application/json").header("Prefer", PREFER).call()
        }
        Method::Post | Method::Patch => {
            let req = if method == Method::Post { agent.post(url) } else { agent.patch(url) };
            req.header("Authorization", auth.as_str())
                .header("Accept", "application/json")
                .header("Prefer", PREFER)
                .content_type("application/json")
                .send(body.unwrap_or("{}"))
        }
    };
    let mut resp = res.map_err(http_error)?;
    let status = resp.status().as_u16();
    let text = resp.body_mut().read_to_string().map_err(http_error)?;
    Ok((status, text))
}

fn uid_expand() -> String {
    format!("singleValueExtendedProperties($filter=id eq '{UID_PROP}')")
}

fn id_of(v: &Value) -> Result<String> {
    v["id"].as_str().map(str::to_string).ok_or_else(|| Error::Parse("event without id".into()))
}

impl Provider for Outlook {
    fn my_addresses(&mut self) -> Result<Vec<String>> {
        self.addresses()
    }

    fn calendars(&mut self) -> Result<Vec<RemoteCalendar>> {
        let url = format!("{}/me/calendars?$top=100&$select=id,name,hexColor,canEdit", self.base);
        Ok(self.list(&url)?.iter().filter_map(calendar).collect())
    }

    /// Always the whole calendar (see the module docs).
    fn pull(&mut self, calendar: &str, _token: Option<&str>) -> Result<Pull> {
        let url = format!(
            "{}/me/calendars/{}/events?$top=200&$select={}&$expand={}",
            self.base,
            url_encode(calendar),
            url_encode(FIELDS),
            url_encode(&uid_expand())
        );
        let mut changes = Vec::new();
        for v in self.list(&url)? {
            if v["isCancelled"].as_bool() == Some(true) {
                continue;
            }
            changes.push(Change::Upsert(self.object_of(v)?));
        }
        Ok(Pull { changes, token: None, full: true })
    }

    fn put(
        &mut self,
        calendar: &str,
        href: Option<&str>,
        _etag: &str,
        raw: Option<&str>,
        events: &[Event],
        notify: bool,
    ) -> Result<RemoteObject> {
        let Some(uid) = events.first().map(|e| e.uid.clone()).filter(|u| !u.is_empty()) else {
            return Err(Error::Server(0, "an event without a UID cannot be saved".into()));
        };
        let master = events.iter().find(|e| e.recurrence_id.is_none());
        let overrides: Vec<&Event> = events.iter().filter(|e| e.recurrence_id.is_some()).collect();
        let me = self.addresses()?;
        let mut raw = Raw::parse(raw);

        // The master (or single event): create, or patch what changed.
        let master_id = match href {
            Some(h) => h.to_string(),
            None => {
                let Some(m) = master else {
                    return Err(Error::Server(0, "a changed instance cannot be saved without its series".into()));
                };
                let mut body = fields(m, &Value::Null, true, true)?;
                body.insert("singleValueExtendedProperties".into(), json!([{ "id": UID_PROP, "value": uid }]));
                let url = format!("{}/me/calendars/{}/events", self.base, url_encode(calendar));
                let v: Value =
                    serde_json::from_str(&self.send(Method::Post, &url, Some(&Value::Object(body).to_string()))?).map_err(parse_error)?;
                let id = id_of(&v)?;
                raw = Raw { master: self.read_event(&id)?, exceptions: vec![] };
                id
            }
        };
        if !raw.master.is_object() {
            raw.master = self.read_event(&master_id)?;
        }
        let organizer = raw.master["isOrganizer"].as_bool().unwrap_or(true);
        // The server's copy, and its changed instances in the same order.
        let full = raw.master_with_exceptions();
        let server = object(&full, &me).events;
        let changed: Vec<&Value> = changed_instances(&full).collect();
        let base = server.first().cloned();

        if let (Some(m), Some(b)) = (master, &base) {
            let body = patch_body(m, b, &raw.master, organizer, true)?;
            if !body.is_empty() {
                self.send(Method::Patch, &self.event_url(&master_id), Some(&Value::Object(body).to_string()))?;
            }
            if !organizer {
                // An answer sent to the organizer goes out even when Outlook
                // already has it: Outlook keeps "accepted" when the organizer
                // moves a meeting, while the organizer's calendar resets it.
                let was = if notify { None } else { b.my_status() };
                self.answer(&master_id, m.my_status(), was, notify)?;
            }
        }

        // Instances, named by their original start in the series' zone.
        let series = master.or(base.as_ref());
        let zone = series.map_or(Tz::UTC, |s| tz::parse(&s.tz, Tz::UTC));
        let all_day = series.is_some_and(|s| s.all_day);
        let at = |t: NaiveDateTime| tz::resolve(t, zone);
        let old_ex: Vec<NaiveDateTime> = base.as_ref().map(|b| b.exdates.clone()).unwrap_or_default();
        let mut gone: Vec<NaiveDateTime> = master.map(|m| m.exdates.clone()).unwrap_or_default();
        gone.extend(overrides.iter().filter(|o| o.status == Status::Cancelled).filter_map(|o| o.recurrence_id));
        gone.retain(|t| !old_ex.contains(t));
        gone.sort();
        gone.dedup();
        for t in gone {
            self.delete_instance(&master_id, at(t), all_day, zone)?;
        }
        for o in overrides.iter().filter(|o| o.status != Status::Cancelled) {
            let original = o.recurrence_id.expect("filtered");
            let found = server.iter().skip(1).zip(changed.iter()).find(|(e, _)| e.recurrence_id == Some(original));
            let (base_o, raw_o) = match (found, series) {
                (Some((e, x)), _) => (e.clone(), (*x).clone()),
                (None, Some(s)) => (instance_of(s, original), raw.master.clone()),
                (None, None) => continue,
            };
            let body = patch_body(o, &base_o, &raw_o, organizer, false)?;
            if body.is_empty() && organizer {
                continue;
            }
            let id = match raw_o["id"].as_str().filter(|_| found.is_some()) {
                Some(id) => Some(id.to_string()),
                None => self.instance_id(&master_id, at(original), all_day, zone)?,
            };
            let Some(id) = id else {
                return Err(Error::Server(404, format!("the instance on {} is not part of the series in Outlook", o.start.date())));
            };
            if !body.is_empty() {
                self.send(Method::Patch, &self.event_url(&id), Some(&Value::Object(body).to_string()))?;
            }
            if !organizer {
                let was = if notify { None } else { base_o.my_status() };
                self.answer(&id, o.my_status(), was, notify)?;
            }
        }
        let v = self.read_event(&master_id)?;
        let mut obj = object(&v, &me);
        // Made here before the UID property existed on it: keep the UID we know.
        for e in &mut obj.events {
            e.uid.clone_from(&uid);
        }
        Ok(obj)
    }

    fn delete(&mut self, _calendar: &str, href: &str, _etag: &str, _notify: bool) -> Result<()> {
        match self.send(Method::Delete, &self.event_url(href), None) {
            Ok(_) | Err(Error::NotFound) => Ok(()),
            Err(e) => Err(e),
        }
    }
}

impl Outlook {
    /// Sends the user's answer to an invite when it changed.
    fn answer(&mut self, id: &str, mine: Option<Partstat>, was: Option<Partstat>, notify: bool) -> Result<()> {
        let action = match mine {
            Some(p) if mine != was => match p {
                Partstat::Accepted => "accept",
                Partstat::Tentative => "tentativelyAccept",
                Partstat::Declined => "decline",
                Partstat::NeedsAction => return Ok(()),
            },
            _ => return Ok(()),
        };
        let body = json!({ "sendResponse": notify }).to_string();
        self.send(Method::Post, &format!("{}/{action}", self.event_url(id)), Some(&body)).map(|_| ())
    }
}

/// The raw copy of an object (see the module docs).
#[derive(Debug, Default)]
struct Raw {
    master: Value,
    exceptions: Vec<Value>,
}

impl Raw {
    fn parse(raw: Option<&str>) -> Raw {
        let Some(v) = raw.and_then(|r| serde_json::from_str::<Value>(r).ok()) else { return Raw::default() };
        Raw { master: v["master"].clone(), exceptions: v["exceptions"].as_array().cloned().unwrap_or_default() }
    }

    /// The master as Graph sends it with `$expand=exceptionOccurrences`.
    fn master_with_exceptions(&self) -> Value {
        let mut m = self.master.clone();
        if m.is_object() && m.get("exceptionOccurrences").is_none() {
            m["exceptionOccurrences"] = Value::Array(self.exceptions.clone());
        }
        m
    }
}

// ---------------------------------------------------------------- reading

fn calendar(v: &Value) -> Option<RemoteCalendar> {
    let color = v["hexColor"].as_str().filter(|c| c.len() == 7 && c.starts_with('#')).map(str::to_lowercase);
    Some(RemoteCalendar {
        remote_id: v["id"].as_str()?.to_string(),
        name: v["name"].as_str().unwrap_or("Calendar").to_string(),
        color,
        read_only: v["canEdit"].as_bool() == Some(false),
    })
}

/// A master's changed instances that still take place.
fn changed_instances(v: &Value) -> impl Iterator<Item = &Value> {
    v["exceptionOccurrences"].as_array().into_iter().flatten().filter(|x| x["isCancelled"].as_bool() != Some(true))
}

/// An event (a series master with its `exceptionOccurrences` and
/// `cancelledOccurrences`, or a single event) as one object.
fn object(v: &Value, me: &[String]) -> RemoteObject {
    let uid = v["singleValueExtendedProperties"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|p| p["id"].as_str().is_some_and(|id| id.eq_ignore_ascii_case(UID_PROP)))
        .and_then(|p| p["value"].as_str())
        .or(v["iCalUId"].as_str())
        .unwrap_or_default()
        .to_string();
    let mut main = event_from_json(v, me, None);
    main.uid.clone_from(&uid);
    let zone = tz::parse(&main.tz, Tz::UTC);
    let exceptions: Vec<Value> = changed_instances(v).cloned().collect();
    if v["type"].as_str() == Some("seriesMaster") {
        main.rrule = rrule_from(&v["recurrence"], zone, main.all_day);
        let time = if main.all_day { NaiveTime::MIN } else { main.start.time() };
        main.exdates = v["cancelledOccurrences"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|c| c.as_str()?.rsplit('.').next())
            .filter_map(|d| NaiveDate::parse_from_str(d, "%Y-%m-%d").ok())
            .map(|d| d.and_time(time))
            .collect();
        main.exdates.sort();
    }
    let mut events = vec![main.clone()];
    let mut tags = vec![v["changeKey"].as_str().unwrap_or_default().to_string()];
    for x in &exceptions {
        let mut e = event_from_json(x, me, Some(zone));
        e.uid.clone_from(&uid);
        events.push(e);
        tags.push(x["changeKey"].as_str().unwrap_or_default().to_string());
    }
    let mut master = v.clone();
    if let Value::Object(m) = &mut master {
        m.remove("exceptionOccurrences");
    }
    RemoteObject {
        href: v["id"].as_str().unwrap_or_default().to_string(),
        // "2:": what Calinator reads changed (a guest's own answer), so copies
        // stored by 0.2.0 are read again once.
        etag: format!("2:{}", tags.join(",")),
        events,
        raw: json!({ "master": master, "exceptions": exceptions }).to_string(),
    }
}

/// A Graph event as ours. `series`: the master's zone, for an instance's original start.
fn event_from_json(v: &Value, me: &[String], series: Option<Tz>) -> Event {
    let zone = v["originalStartTimeZone"].as_str().and_then(zone_of).or(series).unwrap_or_else(tz::system);
    let all_day = v["isAllDay"].as_bool() == Some(true);
    let start = graph_time(&v["start"]);
    let end = graph_time(&v["end"]);
    let me_has = |a: &str| me.iter().any(|m| m.eq_ignore_ascii_case(a));
    let mut e = Event {
        uid: v["iCalUId"].as_str().unwrap_or_default().to_string(),
        title: text(&v["subject"]),
        location: text(&v["location"]["displayName"]),
        description: text(&v["body"]["content"]).replace("\r\n", "\n").trim_end().to_string(),
        tz: zone.name().to_string(),
        all_day,
        organizer: v["organizer"]["emailAddress"]["address"].as_str().map(str::to_string),
        attendees: v["attendees"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|a| a["type"].as_str() != Some("resource"))
            .filter_map(|a| {
                let email = a["emailAddress"]["address"].as_str()?.to_string();
                Some(Attendee {
                    name: text(&a["emailAddress"]["name"]),
                    status: partstat(a["status"]["response"].as_str().unwrap_or_default()),
                    me: me_has(&email),
                    email,
                })
            })
            .collect(),
        reminders: match (v["isReminderOn"].as_bool(), v["reminderMinutesBeforeStart"].as_i64()) {
            (Some(true), Some(m)) => vec![m],
            _ => vec![],
        },
        status: if v["isCancelled"].as_bool() == Some(true) { Status::Cancelled } else { Status::Confirmed },
        video: v["onlineMeeting"]["joinUrl"].as_str().filter(|u| u.starts_with("https://")).map(str::to_string),
        updated: v["lastModifiedDateTime"].as_str().and_then(parse_utc).unwrap_or_default(),
        ..Event::default()
    };
    // A guest's own answer is in `responseStatus`; the guest list keeps what
    // the organizer sent ("none").
    if v["isOrganizer"].as_bool() == Some(false)
        && let Some(r) = v["responseStatus"]["response"].as_str()
    {
        for a in e.attendees.iter_mut().filter(|a| a.me) {
            a.status = partstat(r);
        }
    }
    let series_zone = series.unwrap_or(zone);
    e.recurrence_id = v["originalStart"].as_str().and_then(parse_utc).map(|t| {
        let local = tz::local(t, series_zone);
        if all_day { midnight(local.date()) } else { local }
    });
    if let Some(s) = start {
        if all_day {
            // All-day events are midnight in their own zone; UTC moves them.
            let day = |t: DateTime<Utc>| if t.time() == NaiveTime::MIN { t.date_naive() } else { tz::local(t, zone).date() };
            e.start = midnight(day(s));
            e.end = match end.map(day) {
                Some(d) if d > e.start.date() => midnight(d),
                _ => e.start + chrono::Duration::days(1),
            };
        } else {
            e.start = tz::local(s, zone);
            e.end = end.filter(|t| *t >= s).map_or(e.start, |t| tz::local(t, zone));
        }
    }
    e
}

/// A `dateTimeTimeZone` read with `Prefer: outlook.timezone="UTC"`.
fn graph_time(v: &Value) -> Option<DateTime<Utc>> {
    let s = v["dateTime"].as_str()?;
    let t = NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S%.f").ok()?;
    let zone = v["timeZone"].as_str().and_then(zone_of).unwrap_or(Tz::UTC);
    Some(tz::resolve(t, zone))
}

fn text(v: &Value) -> String {
    v.as_str().unwrap_or_default().to_string()
}

fn midnight(d: NaiveDate) -> NaiveDateTime {
    d.and_time(NaiveTime::MIN)
}

fn parse_utc(s: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(s).ok().map(|d| d.with_timezone(&Utc))
}

fn partstat(s: &str) -> Partstat {
    match s {
        "accepted" | "organizer" => Partstat::Accepted,
        "tentativelyAccepted" => Partstat::Tentative,
        "declined" => Partstat::Declined,
        _ => Partstat::NeedsAction,
    }
}

// ---------------------------------------------------------------- zones

/// A zone as Graph names it: Windows names, IANA names, or UTC.
pub fn zone_of(name: &str) -> Option<Tz> {
    if let Ok(i) = WINDOWS_ZONES.binary_search_by(|(w, _)| (*w).cmp(name)) {
        return WINDOWS_ZONES[i].1.parse().ok();
    }
    match name {
        "tzone://Microsoft/Utc" | "Coordinated Universal Time" => Some(Tz::UTC),
        _ => name.parse().ok(),
    }
}

/// The Windows name of an IANA zone, when Windows has one.
pub fn windows_name(zone: Tz) -> Option<&'static str> {
    let name = zone.name();
    if matches!(name, "UTC" | "Etc/UTC" | "Etc/GMT" | "GMT") {
        return Some("UTC");
    }
    WINDOWS_ZONES.iter().find(|(_, iana)| *iana == name).map(|(w, _)| *w)
}

// ---------------------------------------------------------------- repeats

const DAYS: [(&str, &str, Weekday); 7] = [
    ("MO", "monday", Weekday::Mon),
    ("TU", "tuesday", Weekday::Tue),
    ("WE", "wednesday", Weekday::Wed),
    ("TH", "thursday", Weekday::Thu),
    ("FR", "friday", Weekday::Fri),
    ("SA", "saturday", Weekday::Sat),
    ("SU", "sunday", Weekday::Sun),
];
const INDEXES: [(i32, &str); 5] = [(1, "first"), (2, "second"), (3, "third"), (4, "fourth"), (-1, "last")];

fn ical_day(graph: &str) -> Option<&'static str> {
    DAYS.iter().find(|d| d.1 == graph).map(|d| d.0)
}

fn graph_day(ical: &str) -> Option<&'static str> {
    DAYS.iter().find(|d| d.0 == ical).map(|d| d.1)
}

fn weekday_name(w: Weekday) -> &'static str {
    DAYS.iter().find(|d| d.2 == w).map_or("monday", |d| d.1)
}

/// An Outlook `recurrence` as an RRULE value.
fn rrule_from(rec: &Value, zone: Tz, all_day: bool) -> Option<String> {
    let p = &rec["pattern"];
    let r = &rec["range"];
    let interval = p["interval"].as_u64().unwrap_or(1).max(1);
    let days: Vec<&str> = p["daysOfWeek"].as_array().into_iter().flatten().filter_map(|d| ical_day(d.as_str()?)).collect();
    let pos = INDEXES.iter().find(|i| p["index"].as_str() == Some(i.1)).map_or(1, |i| i.0);
    let mut parts = Vec::new();
    match p["type"].as_str()? {
        "daily" => parts.push("FREQ=DAILY".to_string()),
        "weekly" => {
            parts.push("FREQ=WEEKLY".into());
            if !days.is_empty() {
                parts.push(format!("BYDAY={}", days.join(",")));
            }
            let wkst = p["firstDayOfWeek"].as_str().and_then(ical_day).unwrap_or("SU");
            if interval > 1 && wkst != "MO" {
                parts.push(format!("WKST={wkst}"));
            }
        }
        "absoluteMonthly" => parts.extend(["FREQ=MONTHLY".into(), format!("BYMONTHDAY={}", p["dayOfMonth"].as_u64()?)]),
        "relativeMonthly" => parts.extend(["FREQ=MONTHLY".into(), format!("BYDAY={}", days.join(",")), format!("BYSETPOS={pos}")]),
        "absoluteYearly" => parts.extend([
            "FREQ=YEARLY".into(),
            format!("BYMONTH={}", p["month"].as_u64()?),
            format!("BYMONTHDAY={}", p["dayOfMonth"].as_u64()?),
        ]),
        "relativeYearly" => parts.extend([
            "FREQ=YEARLY".into(),
            format!("BYMONTH={}", p["month"].as_u64()?),
            format!("BYDAY={}", days.join(",")),
            format!("BYSETPOS={pos}"),
        ]),
        _ => return None,
    }
    if interval > 1 {
        parts.insert(1, format!("INTERVAL={interval}"));
    }
    match r["type"].as_str() {
        Some("endDate") => {
            let end = NaiveDate::parse_from_str(r["endDate"].as_str()?, "%Y-%m-%d").ok()?;
            let until = if all_day {
                end.format("%Y%m%d").to_string()
            } else {
                tz::resolve(end.and_hms_opt(23, 59, 59)?, zone).format("%Y%m%dT%H%M%SZ").to_string()
            };
            parts.push(format!("UNTIL={until}"));
        }
        Some("numbered") => parts.push(format!("COUNT={}", r["numberOfOccurrences"].as_u64()?)),
        _ => {}
    }
    Some(parts.join(";"))
}

/// A series' repeat as an Outlook `recurrence`, or why Outlook can't hold it.
fn recurrence_json(ev: &Event) -> std::result::Result<Value, String> {
    let Some(rule) = ev.rrule.as_deref() else { return Ok(Value::Null) };
    let refuse = || format!("Outlook can't store the repeat “{}”", crate::recur::describe(rule));
    if !ev.rdates.is_empty() {
        return Err("Outlook can't store extra dates in a repeat".into());
    }
    let mut kv: Vec<(String, String)> = Vec::new();
    for part in rule.split(';').filter(|p| !p.is_empty()) {
        let (k, v) = part.split_once('=').ok_or_else(refuse)?;
        kv.push((k.to_ascii_uppercase(), v.to_ascii_uppercase()));
    }
    let get = |k: &str| kv.iter().find(|(key, _)| key == k).map(|(_, v)| v.as_str());
    if kv.iter().any(|(k, _)| {
        !matches!(k.as_str(), "FREQ" | "INTERVAL" | "BYDAY" | "BYMONTHDAY" | "BYMONTH" | "BYSETPOS" | "COUNT" | "UNTIL" | "WKST")
    }) {
        return Err(refuse());
    }
    let interval: u32 = get("INTERVAL").map_or(Ok(1), str::parse).map_err(|_| refuse())?;
    let start = ev.start.date();
    // BYDAY entries: an optional ordinal and a day.
    let mut ordinals = Vec::new();
    let mut days = Vec::new();
    for d in get("BYDAY").map(|s| s.split(',').collect::<Vec<_>>()).unwrap_or_default() {
        let (n, day) = d.split_at(d.len().saturating_sub(2));
        days.push(graph_day(day).ok_or_else(refuse)?);
        if !n.is_empty() {
            ordinals.push(n.parse::<i32>().map_err(|_| refuse())?);
        }
    }
    ordinals.dedup();
    let setpos = match (get("BYSETPOS"), ordinals.as_slice()) {
        (Some(p), []) => Some(p.parse::<i32>().map_err(|_| refuse())?),
        (None, [n]) => Some(*n),
        (None, []) => None,
        _ => return Err(refuse()),
    };
    let index = |n: i32| INDEXES.iter().find(|i| i.0 == n).map(|i| i.1).ok_or_else(refuse);
    let month_day = match get("BYMONTHDAY") {
        Some(d) => d.parse::<u32>().ok().filter(|d| (1..=31).contains(d)).ok_or_else(refuse)?,
        None => start.day(),
    };
    let month = match get("BYMONTH") {
        Some(m) => m.parse::<u32>().ok().filter(|m| (1..=12).contains(m)).ok_or_else(refuse)?,
        None => start.month(),
    };
    let mut pattern = json!({ "interval": interval });
    match get("FREQ").ok_or_else(refuse)? {
        "DAILY" if days.is_empty() => pattern["type"] = "daily".into(),
        "DAILY" | "WEEKLY" if setpos.is_none() => {
            if get("FREQ") == Some("DAILY") && interval > 1 {
                return Err(refuse());
            }
            pattern["type"] = "weekly".into();
            pattern["daysOfWeek"] = if days.is_empty() { json!([weekday_name(start.weekday())]) } else { json!(days) };
            let wkst = get("WKST").map_or(Ok("monday"), |w| graph_day(w).ok_or_else(refuse))?;
            pattern["firstDayOfWeek"] = wkst.into();
        }
        "MONTHLY" if !days.is_empty() => {
            pattern["type"] = "relativeMonthly".into();
            pattern["daysOfWeek"] = json!(days);
            pattern["index"] = index(setpos.unwrap_or(1))?.into();
        }
        "MONTHLY" => {
            pattern["type"] = "absoluteMonthly".into();
            pattern["dayOfMonth"] = month_day.into();
        }
        "YEARLY" if !days.is_empty() => {
            pattern["type"] = "relativeYearly".into();
            pattern["daysOfWeek"] = json!(days);
            pattern["index"] = index(setpos.unwrap_or(1))?.into();
            pattern["month"] = month.into();
        }
        "YEARLY" => {
            pattern["type"] = "absoluteYearly".into();
            pattern["dayOfMonth"] = month_day.into();
            pattern["month"] = month.into();
        }
        _ => return Err(refuse()),
    }
    let zone = tz::parse(&ev.tz, Tz::UTC);
    let mut range = json!({ "startDate": start.format("%Y-%m-%d").to_string(), "recurrenceTimeZone": windows_name(zone).unwrap_or("UTC") });
    if let Some(n) = get("COUNT") {
        range["type"] = "numbered".into();
        range["numberOfOccurrences"] = n.parse::<u32>().map_err(|_| refuse())?.into();
    } else if let Some(u) = get("UNTIL") {
        let end = if let Some(utc) = u.strip_suffix('Z') {
            let t = NaiveDateTime::parse_from_str(utc, "%Y%m%dT%H%M%S").map_err(|_| refuse())?;
            tz::local(t.and_utc(), zone).date()
        } else {
            NaiveDate::parse_from_str(&u[..u.len().min(8)], "%Y%m%d").map_err(|_| refuse())?
        };
        range["type"] = "endDate".into();
        range["endDate"] = end.format("%Y-%m-%d").to_string().into();
    } else {
        range["type"] = "noEnd".into();
    }
    Ok(json!({ "pattern": pattern, "range": range }))
}

// ---------------------------------------------------------------- writing

/// A series' instance as the server makes it when unchanged.
fn instance_of(m: &Event, original: NaiveDateTime) -> Event {
    let mut e = m.clone();
    e.rrule = None;
    e.rdates.clear();
    e.exdates.clear();
    e.recurrence_id = Some(original);
    e.start = original;
    e.end = original + (m.end - m.start);
    e
}

/// Start and end as Graph `dateTimeTimeZone`s, in the event's Windows zone
/// (UTC when Windows has no name for it).
fn times(ev: &Event) -> (Value, Value) {
    let zone = tz::parse(&ev.tz, Tz::UTC);
    let fmt = |t: NaiveDateTime| t.format("%Y-%m-%dT%H:%M:%S").to_string();
    if ev.all_day {
        let end = if ev.end.date() > ev.start.date() { ev.end } else { ev.start + chrono::Duration::days(1) };
        let name = windows_name(zone).unwrap_or("UTC");
        let at = |t: NaiveDateTime| json!({ "dateTime": fmt(midnight(t.date())), "timeZone": name });
        return (at(ev.start), at(end));
    }
    let end = ev.end.max(ev.start);
    match windows_name(zone) {
        Some(name) => (json!({ "dateTime": fmt(ev.start), "timeZone": name }), json!({ "dateTime": fmt(end), "timeZone": name })),
        None => {
            let utc = |t: NaiveDateTime| json!({ "dateTime": fmt(tz::resolve(t, zone).naive_utc()), "timeZone": "UTC" });
            (utc(ev.start), utc(end))
        }
    }
}

/// The fields Calinator owns, as Graph JSON. `raw`: the server's copy (guest
/// details are kept from it). Guests are only written by the organizer.
fn fields(ev: &Event, raw: &Value, organizer: bool, master: bool) -> Result<Map<String, Value>> {
    let mut f = Map::new();
    f.insert("subject".into(), ev.title.clone().into());
    f.insert("body".into(), json!({ "contentType": "text", "content": ev.description }));
    f.insert("location".into(), json!({ "displayName": ev.location }));
    f.insert("isAllDay".into(), ev.all_day.into());
    let (start, end) = times(ev);
    f.insert("start".into(), start);
    f.insert("end".into(), end);
    let first = ev.reminders.iter().copied().filter(|m| *m >= 0).min();
    f.insert("isReminderOn".into(), first.is_some().into());
    if let Some(m) = first {
        f.insert("reminderMinutesBeforeStart".into(), m.into());
    }
    if master {
        let rec = if ev.is_series() { recurrence_json(ev).map_err(|m| Error::Server(0, m))? } else { Value::Null };
        f.insert("recurrence".into(), rec);
    }
    if organizer {
        let old: Vec<&Value> = raw["attendees"].as_array().into_iter().flatten().collect();
        let same = |o: &Value, email: &str| o["emailAddress"]["address"].as_str().is_some_and(|e| e.eq_ignore_ascii_case(email));
        let mut list: Vec<Value> = ev
            .attendees
            .iter()
            .filter(|a| !(a.me && ev.organizer.as_deref().is_some_and(|o| o.eq_ignore_ascii_case(&a.email))))
            .map(|a| {
                let kind = old.iter().find(|o| same(o, &a.email)).and_then(|o| o["type"].as_str()).unwrap_or("required");
                json!({ "emailAddress": { "address": a.email, "name": a.name }, "type": kind })
            })
            .collect();
        // Rooms and resources are not shown, so they stay as they are.
        list.extend(old.iter().filter(|o| o["type"].as_str() == Some("resource")).map(|o| (*o).clone()));
        f.insert("attendees".into(), Value::Array(list));
    }
    Ok(f)
}

/// The PATCH body: our fields that differ from `base` (the event as the
/// server has it). Start, end and all-day go together.
fn patch_body(ev: &Event, base: &Event, raw: &Value, organizer: bool, master: bool) -> Result<Map<String, Value>> {
    let ours = fields(ev, raw, organizer, master)?;
    let theirs = fields(base, raw, organizer, master).unwrap_or_default();
    let mut body: Map<String, Value> =
        ours.iter().filter(|(k, v)| theirs.get(*k) != Some(*v)).map(|(k, v)| (k.clone(), v.clone())).collect();
    if ["start", "end", "isAllDay", "recurrence"].iter().any(|k| body.contains_key(*k)) {
        for k in ["start", "end", "isAllDay"] {
            body.insert(k.into(), ours[k].clone());
        }
    }
    Ok(body)
}

// ---------------------------------------------------------------- errors

/// Maps an error reply.
fn status_error(status: u16, body: &str) -> Error {
    let v: Value = serde_json::from_str(body).unwrap_or_default();
    let code = v["error"]["code"].as_str().unwrap_or_default();
    let message = v["error"]["message"].as_str().map_or_else(|| body.chars().take(200).collect(), str::to_string);
    match (status, code) {
        (_, "MailboxNotEnabledForRESTAPI" | "MailboxNotSupportedForRESTAPI") => {
            Error::Server(status, "this Microsoft account has no Outlook mailbox, so it has no calendar".into())
        }
        (401, _) => Error::Auth(message),
        (403, "ErrorAccessDenied" | "AccessDenied" | "Authorization_RequestDenied") => Error::Auth(message),
        (404 | 410, _) => Error::NotFound,
        (412, _) => Error::Conflict,
        (429, _) => Error::Server(429, "Microsoft asked Calinator to slow down; the next sync tries again".into()),
        _ => Error::Server(status, message),
    }
}

fn parse_error(e: serde_json::Error) -> Error {
    Error::Parse(e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn json(s: &str) -> Value {
        serde_json::from_str(s).unwrap()
    }

    fn dt(s: &str) -> NaiveDateTime {
        NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M").unwrap()
    }

    const ME: &str = "steve@contoso.com";

    /// A weekly standup in Dubai with one moved and one deleted instance.
    fn series() -> Value {
        json(
            r#"{
            "id": "AAMk-master", "iCalUId": "040000008200E0", "changeKey": "ck1", "type": "seriesMaster",
            "subject": "Standup", "body": {"contentType": "text", "content": "Daily sync\r\n"},
            "location": {"displayName": "Room 4"}, "isAllDay": false, "isCancelled": false, "isOrganizer": true,
            "start": {"dateTime": "2026-12-07T05:00:00.0000000", "timeZone": "UTC"},
            "end": {"dateTime": "2026-12-07T05:30:00.0000000", "timeZone": "UTC"},
            "originalStartTimeZone": "Arabian Standard Time",
            "isReminderOn": true, "reminderMinutesBeforeStart": 15,
            "organizer": {"emailAddress": {"name": "Steve", "address": "steve@contoso.com"}},
            "attendees": [
                {"type": "required", "status": {"response": "accepted"}, "emailAddress": {"name": "Bryan", "address": "bryan@example.com"}},
                {"type": "resource", "status": {"response": "accepted"}, "emailAddress": {"name": "Room 4", "address": "room4@contoso.com"}}
            ],
            "onlineMeeting": {"joinUrl": "https://teams.microsoft.com/l/meetup-join/abc"},
            "recurrence": {
                "pattern": {"type": "weekly", "interval": 1, "daysOfWeek": ["monday", "wednesday"], "firstDayOfWeek": "sunday", "index": "first"},
                "range": {"type": "endDate", "startDate": "2026-12-07", "endDate": "2027-01-31", "recurrenceTimeZone": "Arabian Standard Time"}
            },
            "cancelledOccurrences": ["OID.AAMk-master.2026-12-09"],
            "singleValueExtendedProperties": [{"id": "String {9b4f369f-a0f3-49b0-a1f7-9ef0453ed966} Name CalinatorUID", "value": "01kcalinatoruid"}],
            "exceptionOccurrences": [{
                "id": "AAMk-ex1", "iCalUId": "different-per-instance", "changeKey": "ck2", "type": "exception",
                "subject": "Standup (moved)", "isAllDay": false,
                "start": {"dateTime": "2026-12-14T07:00:00.0000000", "timeZone": "UTC"},
                "end": {"dateTime": "2026-12-14T07:30:00.0000000", "timeZone": "UTC"},
                "originalStart": "2026-12-14T05:00:00Z",
                "originalStartTimeZone": "Arabian Standard Time"
            }]
        }"#,
        )
    }

    #[test]
    fn series_with_changed_and_deleted_instances_is_one_object() {
        let obj = object(&series(), &[ME.into()]);
        assert_eq!((obj.href.as_str(), obj.etag.as_str()), ("AAMk-master", "2:ck1,ck2"));
        let m = &obj.events[0];
        assert_eq!((m.uid.as_str(), m.tz.as_str()), ("01kcalinatoruid", "Asia/Dubai"));
        assert_eq!((m.start, m.end), (dt("2026-12-07 09:00"), dt("2026-12-07 09:30")));
        assert_eq!(m.rrule.as_deref(), Some("FREQ=WEEKLY;BYDAY=MO,WE;UNTIL=20270131T195959Z"));
        assert_eq!(m.exdates, vec![dt("2026-12-09 09:00")]);
        assert_eq!((m.title.as_str(), m.description.as_str(), m.location.as_str()), ("Standup", "Daily sync", "Room 4"));
        assert_eq!(m.reminders, vec![15]);
        assert_eq!(m.video.as_deref(), Some("https://teams.microsoft.com/l/meetup-join/abc"));
        assert_eq!(m.attendees.len(), 1, "rooms are not guests");
        assert_eq!(m.attendees[0].status, Partstat::Accepted);
        let x = &obj.events[1];
        assert_eq!(x.uid, m.uid, "instances share the series' UID");
        assert_eq!(x.recurrence_id, Some(dt("2026-12-14 09:00")));
        assert_eq!(x.start, dt("2026-12-14 11:00"));
        // The instances the app shows: the deleted one is gone, the moved one moved.
        let zone: Tz = "Asia/Dubai".parse().unwrap();
        let shown =
            crate::recur::expand(&obj.events, tz::resolve(dt("2026-12-07 00:00"), zone), tz::resolve(dt("2026-12-16 00:00"), zone), zone);
        let starts: Vec<NaiveDateTime> = shown.iter().map(|o| tz::local(o.start, zone)).collect();
        assert_eq!(starts, vec![dt("2026-12-07 09:00"), dt("2026-12-14 11:00")]);
    }

    #[test]
    fn events_made_in_outlook_use_their_ical_uid() {
        let mut v = series();
        v.as_object_mut().unwrap().remove("singleValueExtendedProperties");
        assert_eq!(object(&v, &[]).events[0].uid, "040000008200E0");
    }

    #[test]
    fn a_guests_own_answer_comes_from_response_status() {
        let v = json(
            r#"{"id": "i1", "isOrganizer": false, "responseStatus": {"response": "accepted"},
                "start": {"dateTime": "2026-12-08T06:00:00.0000000", "timeZone": "UTC"},
                "end": {"dateTime": "2026-12-08T06:30:00.0000000", "timeZone": "UTC"},
                "organizer": {"emailAddress": {"address": "boss@example.com"}},
                "attendees": [
                    {"type": "required", "status": {"response": "none"}, "emailAddress": {"address": "steve@contoso.com"}},
                    {"type": "required", "status": {"response": "none"}, "emailAddress": {"address": "kim@example.com"}}
                ]}"#,
        );
        let e = event_from_json(&v, &[ME.into()], None);
        assert_eq!(e.my_status(), Some(Partstat::Accepted));
        assert_eq!(e.attendees[1].status, Partstat::NeedsAction, "other guests keep what the organizer sent");
    }

    #[test]
    fn all_day_events_keep_their_day() {
        // Midnight in the event's own zone, or shifted to UTC: the same day either way.
        for (s, e) in
            [("2026-12-25T00:00:00.0000000", "2026-12-26T00:00:00.0000000"), ("2026-12-24T20:00:00.0000000", "2026-12-25T20:00:00.0000000")]
        {
            let v = json(&format!(
                r#"{{"id": "a", "isAllDay": true, "originalStartTimeZone": "Arabian Standard Time",
                    "start": {{"dateTime": "{s}", "timeZone": "UTC"}}, "end": {{"dateTime": "{e}", "timeZone": "UTC"}}}}"#
            ));
            let ev = event_from_json(&v, &[], None);
            assert!(ev.all_day);
            assert_eq!((ev.start, ev.end), (dt("2026-12-25 00:00"), dt("2026-12-26 00:00")));
        }
    }

    #[test]
    fn repeats_convert_both_ways() {
        let zone: Tz = "Europe/Berlin".parse().unwrap();
        let ev = |rule: &str, start: &str| Event {
            rrule: Some(rule.into()),
            start: dt(start),
            end: dt(start) + chrono::Duration::hours(1),
            tz: "Europe/Berlin".into(),
            ..Event::default()
        };
        // Rules Calinator's quick add makes, through Outlook and back.
        for (rule, start) in [
            ("FREQ=DAILY", "2026-12-07 09:00"),
            ("FREQ=WEEKLY;INTERVAL=2;BYDAY=TU", "2026-12-08 19:00"),
            ("FREQ=WEEKLY;BYDAY=MO,TU,WE,TH,FR", "2026-12-07 09:00"),
            ("FREQ=MONTHLY;BYMONTHDAY=5;COUNT=10", "2026-12-05 09:00"),
            ("FREQ=MONTHLY;BYDAY=TU;BYSETPOS=2", "2026-12-08 09:00"),
            ("FREQ=MONTHLY;BYDAY=FR;BYSETPOS=-1", "2026-12-25 09:00"),
            ("FREQ=YEARLY;BYMONTH=12;BYMONTHDAY=25", "2026-12-25 09:00"),
        ] {
            let rec = recurrence_json(&ev(rule, start)).unwrap();
            assert_eq!(rrule_from(&rec, zone, false).as_deref(), Some(rule), "{rec}");
        }
        // Shorthand forms get their day from the start.
        let rec = recurrence_json(&ev("FREQ=MONTHLY", "2026-12-05 09:00")).unwrap();
        assert_eq!(rec["pattern"]["dayOfMonth"], 5);
        let rec = recurrence_json(&ev("FREQ=MONTHLY;BYDAY=2TU", "2026-12-08 09:00")).unwrap();
        assert_eq!((rec["pattern"]["type"].as_str(), rec["pattern"]["index"].as_str()), (Some("relativeMonthly"), Some("second")));
        // UNTIL becomes the last day in the event's zone.
        let rec = recurrence_json(&ev("FREQ=DAILY;UNTIL=20261231T225959Z", "2026-12-07 09:00")).unwrap();
        assert_eq!(rec["range"]["endDate"], "2026-12-31");
        assert_eq!(rec["range"]["recurrenceTimeZone"], "W. Europe Standard Time");
        // What Outlook can't hold is refused with a reason.
        for rule in ["FREQ=HOURLY", "FREQ=MONTHLY;BYMONTHDAY=1,15", "FREQ=MONTHLY;BYMONTHDAY=-1", "FREQ=WEEKLY;BYHOUR=9"] {
            assert!(recurrence_json(&ev(rule, "2026-12-07 09:00")).unwrap_err().contains("Outlook can't"), "{rule}");
        }
        let mut extra = ev("FREQ=DAILY", "2026-12-07 09:00");
        extra.rdates.push(dt("2026-12-20 09:00"));
        assert!(recurrence_json(&extra).is_err());
    }

    #[test]
    fn writing_uses_windows_zones_and_sends_only_changes() {
        let obj = object(&series(), &[ME.into()]);
        let raw: Value = serde_json::from_str::<Value>(&obj.raw).unwrap()["master"].clone();
        let base = obj.events[0].clone();
        assert!(patch_body(&base, &base, &raw, true, true).unwrap().is_empty(), "nothing changed, nothing sent");
        let mut moved = base.clone();
        moved.title = "Standup!".into();
        moved.start = dt("2026-12-07 10:00");
        moved.end = dt("2026-12-07 10:30");
        let body = patch_body(&moved, &base, &raw, true, true).unwrap();
        let mut keys: Vec<&str> = body.keys().map(String::as_str).collect();
        keys.sort();
        assert_eq!(keys, ["end", "isAllDay", "start", "subject"]);
        assert_eq!(body["start"], json!({ "dateTime": "2026-12-07T10:00:00", "timeZone": "Arabian Standard Time" }));
        // A guest added by the organizer; rooms stay.
        let mut guests = base.clone();
        guests.attendees.push(Attendee { email: "kim@example.com".into(), name: "Kim".into(), status: Partstat::NeedsAction, me: false });
        let body = patch_body(&guests, &base, &raw, true, true).unwrap();
        let list = body["attendees"].as_array().unwrap();
        assert_eq!(list.len(), 3);
        assert!(list.iter().any(|a| a["type"] == "resource"));
        // A guest's own copy never rewrites the guest list.
        assert!(!patch_body(&guests, &base, &raw, false, true).unwrap().contains_key("attendees"));
    }

    #[test]
    fn zones_map_both_ways() {
        assert_eq!(zone_of("W. Europe Standard Time").map(|z| z.name()), Some("Europe/Berlin"));
        assert_eq!(zone_of("America/New_York").map(|z| z.name()), Some("America/New_York"));
        assert_eq!(zone_of("tzone://Microsoft/Utc"), Some(Tz::UTC));
        assert_eq!(zone_of("Customized Time Zone"), None);
        assert_eq!(windows_name("Asia/Dubai".parse().unwrap()), Some("Arabian Standard Time"));
        assert_eq!(windows_name(Tz::UTC), Some("UTC"));
        // The table is sorted (binary search) and every IANA name is known.
        assert!(WINDOWS_ZONES.windows(2).all(|w| w[0].0 < w[1].0));
        for (w, iana) in WINDOWS_ZONES {
            assert!(iana.parse::<Tz>().is_ok(), "{w} → {iana}");
        }
    }

    #[test]
    fn errors_map_to_sync_errors() {
        assert!(matches!(status_error(401, "{}"), Error::Auth(_)));
        assert!(matches!(status_error(403, r#"{"error":{"code":"ErrorAccessDenied","message":"no"}}"#), Error::Auth(_)));
        assert_eq!(status_error(404, "{}"), Error::NotFound);
        let no_mailbox = status_error(
            404,
            r#"{"error":{"code":"MailboxNotEnabledForRESTAPI","message":"REST API is not yet supported for this mailbox."}}"#,
        );
        assert!(no_mailbox.to_string().contains("no Outlook mailbox"));
        assert!(matches!(status_error(429, "{}"), Error::Server(429, _)));
    }
}
