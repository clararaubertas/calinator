//! User settings. They live in `~/.config/calinator/config.toml` (so they can
//! go in a dotfiles repo) and, as a copy, in the store. The app, CLI and
//! daemon all read them the same way.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::store::Store;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Theme id (`match-omarchy` follows the desktop live).
    pub theme: String,
    /// Round pane corners (else square).
    pub round_corners: bool,
    /// Leave the theme's background out, so the terminal's own background
    /// (and its transparency or blur) shows through. Dialogs stay solid.
    pub transparent: bool,
    /// Soft shadow under dialogs.
    pub shadow: bool,
    /// View on start: last (the one open when Calinator closed), day, week,
    /// month, agenda. It always opens on today.
    pub start_view: String,
    /// Week starts on Monday (else Sunday).
    pub week_starts_monday: bool,
    /// 24-hour clock (else am/pm).
    pub clock_24h: bool,
    /// Rows per hour in day and week views (1, 2 or 4).
    pub rows_per_hour: u16,
    /// First hour shown when the day/week view opens.
    pub day_start_hour: u32,
    /// Zone to show times in; empty = the computer's zone.
    pub timezone: String,
    /// A second zone column in day and week views; empty = off.
    pub second_timezone: String,
    /// Length of new events, in minutes.
    pub default_duration: i64,
    /// Reminder for new events, in minutes before (none when negative).
    pub default_reminder: i64,
    /// Show weekends in the week view.
    pub show_weekends: bool,
    /// Show the side panes (calendars on the left, details on wide screens).
    pub show_panes: bool,
    /// Days shown in the agenda view.
    pub agenda_days: i64,
    /// Show desktop notifications for reminders.
    pub notifications: bool,
    /// Show the next event in the Omarchy bar (`calinator --bar`).
    pub show_in_bar: bool,
    /// Calendars (by name) left out of "next": the status line and `--bar`.
    /// They still show in the views. E.g. ["Weather", "Holidays"].
    pub next_skip_calendars: Vec<String>,
    /// Ask before the app closes.
    pub confirm_quit: bool,
    /// Look for a new version on GitHub once a day (asked at the first start).
    pub update_check: bool,
    /// The first-start question about update checks was answered.
    pub update_asked: bool,
    /// Repeating events to hide, by calendar name → exact titles, e.g. chores
    /// on a shared calendar. One-off events with the same title still show.
    pub hide_repeating: std::collections::HashMap<String, Vec<String>>,
    /// Remapped keys: action id → keys. Missing actions use the defaults.
    pub keys: std::collections::HashMap<String, Vec<String>>,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            theme: if musinator_themes::omarchy::theme_dir().is_some() {
                musinator_themes::omarchy::ID.into()
            } else {
                musinator_themes::DEFAULT_ID.into()
            },
            round_corners: true,
            transparent: false,
            shadow: true,
            start_view: "last".into(),
            week_starts_monday: true,
            clock_24h: false,
            rows_per_hour: 2,
            day_start_hour: 8,
            timezone: String::new(),
            second_timezone: String::new(),
            default_duration: 60,
            default_reminder: 10,
            show_weekends: true,
            show_panes: true,
            agenda_days: 14,
            notifications: true,
            show_in_bar: true,
            next_skip_calendars: Vec::new(),
            confirm_quit: false,
            update_check: false,
            update_asked: false,
            hide_repeating: Default::default(),
            keys: Default::default(),
        }
    }
}

const KEY: &str = "settings";

const HEADER: &str = "\
# Calinator settings. Calinator writes this file when you change a setting in
# the app (S), and reads it at start. Keep it in your dotfiles if you like.
#
# Keys: list only the actions you change, under [keys], e.g.
#   [keys]
#   right = [\"l\", \"right\", \"f9\"]
# Actions and their default keys:
";

/// `$XDG_CONFIG_HOME/calinator/config.toml`; `CALINATOR_CONFIG` overrides it.
pub fn config_path() -> PathBuf {
    if let Some(p) = std::env::var_os("CALINATOR_CONFIG") {
        return PathBuf::from(p);
    }
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".config"));
    base.join("calinator/config.toml")
}

impl Settings {
    /// Ids of the calendars whose events count for "next" (status line and
    /// `--bar`): the shown ones, less `next_skip_calendars`.
    pub fn next_calendars<'a>(&self, calendars: &'a [crate::model::Calendar]) -> Vec<&'a str> {
        calendars
            .iter()
            .filter(|c| c.enabled && !self.next_skip_calendars.iter().any(|n| n.eq_ignore_ascii_case(&c.name)))
            .map(|c| c.id.as_str())
            .collect()
    }

    /// Leaves out the repeating events listed in `hide_repeating` (a series,
    /// its overrides and RDATE events, matched by calendar name and exact title).
    pub fn without_hidden(&self, events: Vec<crate::model::Event>, calendars: &[crate::model::Calendar]) -> Vec<crate::model::Event> {
        if self.hide_repeating.is_empty() {
            return events;
        }
        let hidden: Vec<(&str, &Vec<String>)> =
            calendars.iter().filter_map(|c| self.hide_repeating.get(&c.name).map(|titles| (c.id.as_str(), titles))).collect();
        events
            .into_iter()
            .filter(|e| {
                let repeats = e.rrule.is_some() || e.recurrence_id.is_some() || !e.rdates.is_empty();
                !(repeats && hidden.iter().any(|(id, titles)| *id == e.calendar && titles.contains(&e.title)))
            })
            .collect()
    }

    /// The config file when there is one and it reads; else the copy in the
    /// store; defaults for anything missing.
    pub fn load(store: &Store) -> Self {
        match Self::from_file() {
            Some(Ok(s)) => s,
            _ => store.meta(KEY).ok().flatten().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default(),
        }
    }

    /// `None` when there is no config file.
    pub fn from_file() -> Option<Result<Self, String>> {
        let path = config_path();
        let text = std::fs::read_to_string(&path).ok()?;
        Some(Self::from_toml(&text).map_err(|e| format!("{}: {e}", path.display())))
    }

    pub fn from_toml(text: &str) -> Result<Self, String> {
        toml::from_str(text).map_err(|e| {
            let line = e.span().map(|s| text[..s.start.min(text.len())].lines().count().max(1));
            match line {
                Some(n) => format!("line {n}: {}", e.message()),
                None => e.message().to_string(),
            }
        })
    }

    pub fn to_toml(&self) -> String {
        let mut out = HEADER.to_string();
        for a in crate::keys::ACTIONS {
            let keys: Vec<String> = a.keys.iter().map(|k| format!("\"{k}\"")).collect();
            out.push_str(&format!("#   {:<16} [{}]  {}\n", a.id, keys.join(", "), a.label));
        }
        out.push('\n');
        out.push_str(&toml::to_string(self).unwrap_or_default());
        out
    }

    /// Saves to the store and the config file. A config file that can't be
    /// read is left alone, so a typo never costs the user their file.
    pub fn save(&self, store: &Store) -> Result<(), String> {
        store.set_meta(KEY, &serde_json::to_string(self).unwrap_or_default()).map_err(|e| e.to_string())?;
        if let Some(Err(e)) = Self::from_file() {
            return Err(format!("config file not saved, fix it first: {e}"));
        }
        let path = config_path();
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        }
        let tmp = path.with_extension("toml.tmp");
        std::fs::write(&tmp, self.to_toml()).and_then(|()| std::fs::rename(&tmp, &path)).map_err(|e| format!("{}: {e}", path.display()))
    }

    /// The zone times are shown in.
    pub fn zone(&self) -> chrono_tz::Tz {
        if self.timezone.is_empty() { crate::tz::system() } else { crate::tz::parse(&self.timezone, crate::tz::system()) }
    }

    pub fn second_zone(&self) -> Option<chrono_tz::Tz> {
        self.second_timezone.parse().ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_file_round_trip_and_hand_edits() {
        let mut s = Settings { clock_24h: true, theme: "nord".into(), ..Default::default() };
        s.keys.insert("right".into(), vec!["l".into(), "right".into(), "f9".into()]);
        let text = s.to_toml();
        assert!(text.starts_with("# Calinator settings"));
        assert_eq!(Settings::from_toml(&text).unwrap(), s);
        // A short hand-written file: everything else stays default.
        let mine = Settings::from_toml("clock_24h = true\n[keys]\nquit = [\"Q\"]\n").unwrap();
        assert!(mine.clock_24h);
        assert_eq!(mine.keys["quit"], ["Q"]);
        assert_eq!(mine.rows_per_hour, Settings::default().rows_per_hour);
        // Typos are reported, not silently dropped.
        assert!(Settings::from_toml("clock_24h = maybe").is_err());
    }

    #[test]
    fn next_skips_hidden_and_listed_calendars() {
        let cal = |id: &str, name: &str, enabled: bool| crate::model::Calendar {
            id: id.into(),
            name: name.into(),
            color: "#89b4fa".into(),
            enabled,
            default: false,
            account: "local".into(),
            read_only: false,
            remote: None,
        };
        let cals = [cal("w", "Work", true), cal("x", "Weather", true), cal("h", "Hidden", false)];
        let s = Settings::from_toml("next_skip_calendars = [\"weather\"]\n").unwrap();
        assert_eq!(s.next_calendars(&cals), ["w"]);
        assert_eq!(Settings::default().next_calendars(&cals), ["w", "x"]);
    }

    #[test]
    fn hide_repeating_hides_only_listed_series_on_that_calendar() {
        use crate::model::{Calendar, Event};
        let cal = |id: &str, name: &str| Calendar {
            id: id.into(),
            name: name.into(),
            color: "#89b4fa".into(),
            enabled: true,
            default: false,
            account: "local".into(),
            read_only: false,
            remote: None,
        };
        let ev = |id: &str, cal: &str, title: &str, rrule: Option<&str>| Event {
            id: id.into(),
            calendar: cal.into(),
            title: title.into(),
            rrule: rrule.map(Into::into),
            ..Default::default()
        };
        let cals = [cal("s", "Shared"), cal("m", "Mine")];
        let moved = Event { recurrence_id: Some(Default::default()), ..ev("moved", "s", "Water plants", None) };
        let events = vec![
            ev("series", "s", "Water plants", Some("FREQ=WEEKLY")),
            moved,
            ev("once", "s", "Water plants", None),
            ev("other", "s", "Teach", Some("FREQ=WEEKLY")),
            ev("mine", "m", "Water plants", Some("FREQ=WEEKLY")),
        ];
        let s = Settings::from_toml("[hide_repeating]\nShared = [\"Water plants\"]\n").unwrap();
        let ids: Vec<String> = s.without_hidden(events.clone(), &cals).into_iter().map(|e| e.id).collect();
        assert_eq!(ids, ["once", "other", "mine"]);
        assert_eq!(Settings::default().without_hidden(events, &cals).len(), 5);
    }
}
