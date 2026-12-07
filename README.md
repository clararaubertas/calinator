# Calinator

A modern calendar for the terminal. Made for [Omarchy](https://omarchy.org), works on any Linux desktop.

![Calinator: quick add, views and live themes](docs/demo/calinator-demo.gif)
![Week view, Catppuccin Mocha](docs/screenshots/week-catppuccin.png)
![Month view, Match Omarchy](docs/screenshots/month-omarchy.png)

- **Day, week, month and agenda views.** Overlapping events sit side by side; a red line shows the time now.
- **Quick add in plain words:** `lunch with Sarah tomorrow 1pm`, `gym every mon and wed 7am for 45m`, `trip dec 24 all day`.
- **Repeating events done right:** change or delete *this event*, *this and following* or *all events*.
- **Time zones:** events keep their own zone and show in yours. A second zone column if you want one. Correct across DST.
- **Reminders** as desktop notifications, also when the app is closed.
- **Invites:** answer yes / maybe / no. Before guests get an email, Calinator asks you.
- **Looks like your desktop:** many themes plus *Match Omarchy*, which follows your Omarchy theme live. Every theme passes a contrast test.
- **Keyboard first,** mouse works too. Every key can be changed. Every setting is in the app.
- **For scripts and the Omarchy bar:** a CLI with JSON output and `calinator --bar`.
- **.ics files and webcal links:** import a file, or subscribe to a link (refreshed every hour).

- **Two-way sync** with Google, Outlook / Microsoft 365, iCloud and any CalDAV server (Fastmail, Nextcloud, Radicale). Works offline; nothing is lost when both sides change.
- **Or a local folder kept by vdirsyncer** (the vdir format khal uses): Calinator reads and writes the `.ics` files, vdirsyncer syncs them.

## Install

**Install script** (no sudo; puts `calinator` in `~/.local/bin` and adds a desktop entry):

```bash
curl -fsSL https://raw.githubusercontent.com/smanookian/calinator/main/install.sh | sh
```

**From source:**

```bash
git clone https://github.com/smanookian/calinator && cd calinator && ./install.sh
```

**Arch (AUR):** planned.

**Nix with flakes** on x86_64 or aarch64 Linux. Run directly from GitHub:

```bash
nix run github:smanookian/calinator
```

To install Calinator into your Nix profile:

```bash
nix profile install github:smanookian/calinator
```

Then run `calinator`. Check your setup with `calinator doctor`.

**Reminders with the app closed:** `calinator daemon --install` (a systemd user service).

**Updates:** at the first start Calinator asks whether it may look for a new version once a day. When one is out, press `U`: it shows what's new, installs it (checksum-checked) and restarts. Or run `calinator update`. What changed in each version: [CHANGELOG.md](CHANGELOG.md).

## Keys

Press `?` in the app for all keys. Change any key in Settings (`S`) → Keys: `enter` replaces a key, `a` adds another one.

**Settings file:** all settings and keys are also in `~/.config/calinator/config.toml`, so you can keep them in your dotfiles. Calinator writes it when you change a setting in the app and reads it at start. The top of the file lists every action name with its default keys; under `[keys]`, list only the ones you change:

```toml
[keys]
right = ["l", "right", "f9"]
help = ["?", "f1"]
```

If the file has a mistake, Calinator keeps using the last good settings and tells you the line (also in `calinator doctor`).

**Leave calendars out of "next":** the next event in the status line and in `calinator --bar` comes from every shown calendar. To skip some (weather, a partner's calendar) while still seeing them in the views, list them by name: `next_skip_calendars = ["Weather", "Holidays"]`.

**Hide repeating chores:** to keep a calendar but not its routine entries (say, "Water plants" every week on a shared calendar), list repeating event titles per calendar. One-off events with the same title still show:

```toml
[hide_repeating]
"Family" = ["Water plants", "Take out recycling"]
```

**Transparent background:** Settings → Transparent background (or `transparent = true` in the file) leaves the theme's background out, so your terminal's own background, transparency or blur shows through. Dialogs stay solid.

| Key | Action |
|-----|--------|
| `h` `l` | previous / next day |
| `j` `k` | later / earlier (week, day), next / previous week (month) |
| `}` `{` | next / previous event |
| `d` `w` `m` `g` | day / week / month / agenda view |
| `t` | today |
| `[` `]` | previous / next week or month |
| `G` | go to a date |
| `a` | quick add · `A` full form |
| `enter` | open event · `e` edit · `x` delete |
| `ctrl+o` | in the event form: edit the title and notes in your `$EDITOR` |
| `J` | join the video call |
| `i` | invites: `y` yes, `m` maybe, `n` no |
| `/` | search events |
| `tab` | next pane; in the left pane `space` shows / hides a calendar |
| `b` | show / hide the side panes |
| `T` · `S` · `?` | themes · settings · help |
| `U` | update Calinator |
| `@` | accounts · `s` sync now · `!` sync conflicts |
| `q` | quit |

![Quick add](docs/screenshots/quickadd-catppuccin.png)
![Changing a repeating event](docs/screenshots/scope-omarchy.png)
![Agenda, Catppuccin Latte](docs/screenshots/agenda-latte.png)

## Command line

Every command takes `--json` for scripts.

```bash
calinator agenda --days 3
calinator events list --from today --to fri --json
calinator events create "dentist fri 3pm-4pm"
calinator events delete ID --start 2026-11-02T09:30:00+04:00 --scope following
calinator events edit ID --title "Dentist" --location "Main St 4" --when "fri 3pm-4pm"
calinator events edit ID --start 2026-11-02T09:30:00+04:00 --scope this --when "10am"   # one instance of a series
calinator events edit ID --calendar Work                                               # move (with its series)
calinator search dentist
calinator calendars
calinator import invite.ics                    # add events to your default calendar
calinator import invite.ics --calendar Work    # or to another one
calinator import webcal://example.com/team.ics # subscribe (read-only)
calinator accounts --json                      # last sync, changes waiting to sync, conflicts
calinator doctor
```

### Sync status for scripts and bars

`calinator accounts --json` reads the calendar file only, so it is cheap to call from a status bar: no sync, no network. Per account: `last_sync` (last successful sync), `error`, `pending` (changes made here that have not reached the server yet) and `conflicts` (versions Calinator kept for you to look at; see `!` in the app). The two counts are separate on purpose: pending changes drain to 0 at the next good sync, conflicts stay until you deal with them.

An offline laptop after two edits, with one older conflict (`error` starts with `offline:` and says what failed; it is `null` after a good sync):

```json
[
  {
    "id": "01m95bk5hxmhvj69ajqeyvsty9",
    "kind": "Google",
    "name": "you@gmail.com",
    "url": "",
    "user": "you@gmail.com",
    "last_sync": "2026-12-06T08:15:02Z",
    "error": "offline: …",
    "pending": 2,
    "conflicts": 1
  }
]
```

For example, a bar module that shows `⟳ 2` while changes wait and `! 1` while a conflict waits:

```bash
calinator accounts --json | jq -r 'map(.pending) | add as $p | (if $p > 0 then "⟳ \($p)" else "" end)'
calinator accounts --json | jq -r 'map(.conflicts) | add as $c | (if $c > 0 then "! \($c)" else "" end)'
```

## Accounts and sync

Press `@` to add an account. Changes sync both ways about every 30 seconds while the app is open, and right after you change something. With the reminder service on (`calinator daemon --install`) they also sync when the app is closed.

- **iCloud:** make an app-specific password at [account.apple.com](https://account.apple.com) (Sign-In and Security → App-Specific Passwords), then enter your Apple ID and that password.
- **CalDAV** (Fastmail, Nextcloud, mailbox.org, Radicale…): the server address, your user name and password.
- **Google:** sign in once in the browser.
- **Outlook / Microsoft 365** (work, school, or a personal outlook.com / hotmail account): sign in once in the browser. If your organization only allows apps an admin approved, the sign-in page says so and an admin has to allow Calinator once. Outlook keeps one reminder per event (the earliest), can't hold every kind of repeat (Calinator tells you when one won't fit), and emails a meeting's guests itself when its organizer changes it.

Passwords and sign-ins live in the system keyring, never in Calinator's files. Calendar data goes only between your computer and your calendar service.

**Offline?** Changes wait and go up later. **Changed in two places?** The server's version wins, and yours is kept: press `!` to see it and bring it back.

**Answered an invite, but the organizer still sees "awaiting"?** Your answer goes to the organizer as an email ("Accepted: …"), sent by your calendar service. Spam filters sometimes catch these, and a calendar ignores answers that landed in spam. This happens most between different services, e.g. an Outlook / hotmail answer to a Gmail invite. The organizer can mark the answer as "Not spam" (in Gmail, also add a filter "Never send it to Spam" for your address), and you can answer again with `i`. Calinator always sends the answer again when you do.

```bash
calinator accounts                                   # list accounts and their state
echo "$PASSWORD" | calinator accounts add caldav https://caldav.fastmail.com you@fastmail.com
calinator sync                                       # sync now
```

## vdirsyncer (khal users)

If vdirsyncer already syncs your calendars into a folder, Calinator can use that folder instead of signing in itself. Press `@` → `a` → **Local folder**, and enter the `path` from vdirsyncer's config (e.g. `~/.calendars`). Or:

```bash
calinator accounts add vdir ~/.calendars
```

Each subfolder with `.ics` files (or vdirsyncer's `displayname` / `color` files) is a calendar; folders holding something else are skipped, and one level deeper is searched too (`~/.calendars/fastmail/work`). Calinator writes changes back as `.ics` files; run `vdirsyncer sync` (or its timer) to send them to the server. A file vdirsyncer changed meanwhile is never overwritten: Calinator keeps your version in the conflicts list (`!`).

## Omarchy bar / Waybar

Add a module to `~/.config/waybar/config.jsonc`:

```jsonc
"custom/calinator": {
  "exec": "calinator --bar",
  "return-type": "json",
  "interval": 60,
  "on-click": "xdg-terminal-exec calinator"
}
```

It shows the next event with a countdown; the tooltip lists today. Classes: `now`, `soon` (15 minutes or less), `later`, `none`. Turn it off in Settings → Show in Omarchy bar.

## Files

- Calendar data: `~/.local/share/calinator/calinator.db` (use another with `--db FILE`).
- Settings and keys live in the same file, so the app, the CLI and the reminder service agree.

## Build and test

```bash
cargo test                       # repeating events, time zones and DST, quick add, keys, contrast for every theme
XDG_DATA_HOME=/tmp/cal-demo cargo run --example demo   # sample events for trying the app
XDG_DATA_HOME=/tmp/cal-demo cargo run
```

## License

MIT. All libraries are MIT, Apache-2.0 or similar; none are GPL.
