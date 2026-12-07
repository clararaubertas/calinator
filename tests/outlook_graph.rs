//! The Outlook provider against a small fake Microsoft Graph server: what it
//! reads, and which calls it makes when it writes.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use calinator::model::{Event, Partstat};
use calinator::oauth::{self, OAuthTokens};
use calinator::sync::Provider;
use calinator::sync::outlook::Outlook;
use chrono::NaiveDateTime;
use serde_json::{Value, json};

/// One request as the server saw it.
#[derive(Debug, Clone)]
struct Seen {
    method: String,
    path: String,
    query: String,
    body: String,
}

type Route = Box<dyn Fn(&Seen) -> (u16, Value) + Send>;

/// Serves `route` on a free port; returns the Graph base address and the requests seen.
fn serve(route: Route) -> (String, Arc<Mutex<Vec<Seen>>>) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://127.0.0.1:{}/v1.0", l.local_addr().unwrap().port());
    let seen: Arc<Mutex<Vec<Seen>>> = Arc::default();
    let log = seen.clone();
    std::thread::spawn(move || {
        for s in l.incoming() {
            let Ok(mut s) = s else { break };
            let Some(req) = read(&mut s) else { continue };
            log.lock().unwrap().push(req.clone());
            let (status, body) = route(&req);
            let body = body.to_string();
            let _ = write!(
                s,
                "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    (base, seen)
}

fn read(s: &mut TcpStream) -> Option<Seen> {
    s.set_read_timeout(Some(Duration::from_secs(2))).ok()?;
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    let head_end = loop {
        let n = s.read(&mut chunk).ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break i + 4;
        }
    };
    let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
    let len: usize = head
        .lines()
        .find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse().unwrap_or(0)))
        .unwrap_or(0);
    while buf.len() < head_end + len {
        let n = s.read(&mut chunk).ok()?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    let mut line = head.lines().next()?.split(' ');
    let method = line.next()?.to_string();
    let target = line.next()?.to_string();
    let (path, query) = target.split_once('?').map_or((target.clone(), String::new()), |(p, q)| (p.to_string(), q.to_string()));
    Some(Seen { method, path, query, body: String::from_utf8_lossy(&buf[head_end..]).to_string() })
}

fn outlook(base: &str) -> Outlook {
    let tokens = OAuthTokens::new(oauth::microsoft_app(), "acc".into(), Some(("token".into(), Instant::now() + Duration::from_secs(3600))));
    Outlook::with_base(tokens, "steve@contoso.com".into(), base)
}

fn dt(s: &str) -> NaiveDateTime {
    NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M").unwrap()
}

const UID_PROP: &str = "String {9b4f369f-a0f3-49b0-a1f7-9ef0453ed966} Name CalinatorUID";

/// A weekly series in Dubai, Mondays 09:00, as Graph returns it.
fn series(id: &str, uid_prop: Option<&str>, organizer: bool) -> Value {
    let mut v = json!({
        "id": id, "iCalUId": "040000008200E0", "changeKey": "ck1", "type": "seriesMaster",
        "subject": "Standup", "body": {"contentType": "text", "content": ""}, "location": {"displayName": ""},
        "isAllDay": false, "isCancelled": false, "isOrganizer": organizer,
        "start": {"dateTime": "2026-12-07T05:00:00.0000000", "timeZone": "UTC"},
        "end": {"dateTime": "2026-12-07T05:30:00.0000000", "timeZone": "UTC"},
        "originalStartTimeZone": "Arabian Standard Time",
        "isReminderOn": false, "reminderMinutesBeforeStart": 15,
        "organizer": {"emailAddress": {"address": if organizer { "steve@contoso.com" } else { "boss@contoso.com" }}},
        "attendees": if organizer { json!([]) } else {
            json!([{"type": "required", "status": {"response": "none"}, "emailAddress": {"name": "Steve", "address": "steve@contoso.com"}}])
        },
        "recurrence": {
            "pattern": {"type": "weekly", "interval": 1, "daysOfWeek": ["monday"], "firstDayOfWeek": "monday"},
            "range": {"type": "noEnd", "startDate": "2026-12-07", "recurrenceTimeZone": "Arabian Standard Time"}
        },
        "cancelledOccurrences": [],
        "exceptionOccurrences": []
    });
    if let Some(uid) = uid_prop {
        v["singleValueExtendedProperties"] = json!([{ "id": UID_PROP, "value": uid }]);
    }
    v
}

fn me() -> (u16, Value) {
    (200, json!({ "mail": "Steve@contoso.com", "userPrincipalName": "steve@contoso.com" }))
}

#[test]
fn pull_reads_single_events_and_whole_series() {
    let (base, seen) = serve(Box::new(|r| match (r.method.as_str(), r.path.as_str()) {
        ("GET", "/v1.0/me") => me(),
        ("GET", "/v1.0/me/calendars/CAL1/events") => (
            200,
            json!({ "value": [
                { "id": "S1", "iCalUId": "single-uid", "changeKey": "k", "type": "singleInstance", "subject": "Dentist",
                  "isAllDay": false, "start": {"dateTime": "2026-12-08T10:00:00.0000000", "timeZone": "UTC"},
                  "end": {"dateTime": "2026-12-08T11:00:00.0000000", "timeZone": "UTC"}, "originalStartTimeZone": "UTC" },
                { "id": "M1", "type": "seriesMaster", "subject": "Standup" },
                { "id": "C1", "type": "singleInstance", "isCancelled": true }
            ]}),
        ),
        ("GET", "/v1.0/me/events/M1") => (200, series("M1", None, true)),
        _ => (404, json!({ "error": { "code": "NotFound", "message": "no" } })),
    }));
    let pulled = outlook(&base).pull("CAL1", None).unwrap();
    assert!(pulled.full && pulled.token.is_none(), "every pull is a full listing");
    assert_eq!(pulled.changes.len(), 2, "cancelled events are skipped");
    let objs: Vec<_> = pulled
        .changes
        .into_iter()
        .map(|c| match c {
            calinator::sync::Change::Upsert(o) => o,
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(objs[0].events[0].title, "Dentist");
    let s = &objs[1];
    assert_eq!((s.href.as_str(), s.events[0].uid.as_str()), ("M1", "040000008200E0"));
    assert_eq!(s.events[0].rrule.as_deref(), Some("FREQ=WEEKLY;BYDAY=MO"));
    assert_eq!(s.events[0].start, dt("2026-12-07 09:00"));
    // The master was read again with its instances and our UID property.
    let reqs = seen.lock().unwrap();
    let master = reqs.iter().find(|r| r.path == "/v1.0/me/events/M1").unwrap();
    assert!(master.query.contains("exceptionOccurrences") && master.query.contains("cancelledOccurrences"));
    assert!(master.query.contains("CalinatorUID"));
}

#[test]
fn creating_a_series_keeps_our_uid_and_deletes_a_removed_instance() {
    let (base, seen) = serve(Box::new(|r| match (r.method.as_str(), r.path.as_str()) {
        ("GET", "/v1.0/me") => me(),
        ("POST", "/v1.0/me/calendars/CAL1/events") => (201, json!({ "id": "NEW" })),
        ("GET", "/v1.0/me/events/NEW") => (200, series("NEW", Some("01kmine"), true)),
        ("GET", "/v1.0/me/events/NEW/instances") => (
            200,
            json!({ "value": [
                { "id": "I0", "originalStart": "2026-12-07T05:00:00Z" },
                { "id": "I1", "originalStart": "2026-12-14T05:00:00Z" }
            ]}),
        ),
        ("DELETE", "/v1.0/me/events/I1") => (204, Value::Null),
        _ => (404, json!({})),
    }));
    let ev = Event {
        uid: "01kmine".into(),
        title: "Standup".into(),
        start: dt("2026-12-07 09:00"),
        end: dt("2026-12-07 09:30"),
        tz: "Asia/Dubai".into(),
        rrule: Some("FREQ=WEEKLY;BYDAY=MO".into()),
        exdates: vec![dt("2026-12-14 09:00")],
        ..Event::default()
    };
    let obj = outlook(&base).put("CAL1", None, "", None, &[ev], false).unwrap();
    assert_eq!((obj.href.as_str(), obj.events[0].uid.as_str()), ("NEW", "01kmine"));
    let reqs = seen.lock().unwrap();
    let post = reqs.iter().find(|r| r.method == "POST").unwrap();
    let body: Value = serde_json::from_str(&post.body).unwrap();
    assert_eq!(body["singleValueExtendedProperties"][0]["value"], "01kmine");
    assert_eq!(body["start"], json!({ "dateTime": "2026-12-07T09:00:00", "timeZone": "Arabian Standard Time" }));
    assert_eq!(body["recurrence"]["pattern"]["daysOfWeek"], json!(["monday"]));
    assert!(reqs.iter().any(|r| r.method == "DELETE" && r.path == "/v1.0/me/events/I1"), "the removed Monday is deleted");
    assert!(!reqs.iter().any(|r| r.method == "DELETE" && r.path == "/v1.0/me/events/I0"));
    assert!(!reqs.iter().any(|r| r.method == "PATCH"), "nothing else changed: {reqs:?}");
}

#[test]
fn a_guest_answers_instead_of_editing_the_guest_list() {
    let (base, seen) = serve(Box::new(|r| match (r.method.as_str(), r.path.as_str()) {
        ("GET", "/v1.0/me") => me(),
        ("GET", "/v1.0/me/calendars/CAL1/events") => (200, json!({ "value": [{ "id": "M2", "type": "seriesMaster" }] })),
        ("GET", "/v1.0/me/events/M2") => (200, series("M2", None, false)),
        ("POST", "/v1.0/me/events/M2/accept") => (202, Value::Null),
        _ => (404, json!({})),
    }));
    let mut g = outlook(&base);
    let Some(calinator::sync::Change::Upsert(obj)) = g.pull("CAL1", None).unwrap().changes.pop() else { panic!("no series") };
    let mut mine = obj.events[0].clone();
    assert_eq!(mine.my_status(), Some(Partstat::NeedsAction));
    mine.attendees[0].status = Partstat::Accepted;
    g.put("CAL1", Some("M2"), &obj.etag, Some(&obj.raw), &[mine], true).unwrap();
    let reqs = seen.lock().unwrap();
    let accept = reqs.iter().find(|r| r.path == "/v1.0/me/events/M2/accept").expect("answer sent");
    assert_eq!(serde_json::from_str::<Value>(&accept.body).unwrap(), json!({ "sendResponse": true }));
    assert!(!reqs.iter().any(|r| r.method == "PATCH"), "a guest's answer is not a guest-list edit: {reqs:?}");
}

#[test]
fn answering_again_resends_when_the_organizer_should_hear_it() {
    // Outlook kept "accepted" after the organizer moved the meeting; the organizer's
    // calendar reset it. Answering again (notify) must reach the organizer.
    let accepted = || {
        let mut v = series("M3", None, false);
        v["responseStatus"] = json!({ "response": "accepted" });
        v
    };
    let (base, seen) = serve(Box::new(move |r| match (r.method.as_str(), r.path.as_str()) {
        ("GET", "/v1.0/me") => me(),
        ("GET", "/v1.0/me/calendars/CAL1/events") => (200, json!({ "value": [{ "id": "M3", "type": "seriesMaster" }] })),
        ("GET", "/v1.0/me/events/M3") => (200, accepted()),
        ("POST", "/v1.0/me/events/M3/accept") => (202, Value::Null),
        _ => (404, json!({})),
    }));
    let mut g = outlook(&base);
    let Some(calinator::sync::Change::Upsert(obj)) = g.pull("CAL1", None).unwrap().changes.pop() else { panic!("no series") };
    let mine = obj.events[0].clone();
    assert_eq!(mine.my_status(), Some(Partstat::Accepted));
    let accepts = |seen: &Arc<Mutex<Vec<Seen>>>| seen.lock().unwrap().iter().filter(|r| r.path.ends_with("/accept")).count();
    g.put("CAL1", Some("M3"), &obj.etag, Some(&obj.raw), std::slice::from_ref(&mine), false).unwrap();
    assert_eq!(accepts(&seen), 0, "a quiet save sends no answer");
    g.put("CAL1", Some("M3"), &obj.etag, Some(&obj.raw), &[mine], true).unwrap();
    assert_eq!(accepts(&seen), 1, "answering sends it again");
}
