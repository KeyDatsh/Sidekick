//! The user's calendars, from their private iCal links (Google Calendar: Settings → the calendar →
//! "Secret address in iCal format"; Outlook: Settings → Calendar → Shared calendars → Publish → ICS).
//! The links are kept in the `calendar_urls` setting, one per line. Each is fetched at most every
//! [`FRESH`]; repeating events (RRULE with FREQ daily/weekly/monthly/yearly, INTERVAL, BYDAY, COUNT,
//! UNTIL, EXDATE) are expanded here. Times with an IANA TZID are converted; other zones count as local.

use std::{
    collections::HashMap,
    sync::Mutex,
    time::{Duration, Instant},
};

use chrono::{Datelike, Days, Local, Months, NaiveDate, NaiveDateTime, NaiveTime, TimeZone, Utc, Weekday};
use serde::Serialize;

use crate::App;

/// How long a fetched calendar is reused.
const FRESH: Duration = Duration::from_secs(10 * 60);
/// Occurrences looked at per repeating event: enough for years of a weekly meeting.
const MAX_OCCURRENCES: usize = 2000;

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Event {
    /// Local start; for all-day events, midnight.
    pub start: NaiveDateTime,
    pub end: NaiveDateTime,
    pub all_day: bool,
    pub title: String,
    pub location: String,
    /// The video call to join (Google Meet, Zoom, Teams), when the event has one.
    pub link: String,
    /// The calendar's name, as its feed gives it.
    pub calendar: String,
}

/// One day of the week view.
#[derive(Serialize)]
pub struct Day {
    pub day: NaiveDate,
    pub events: Vec<Event>,
}

#[derive(Clone, Debug, Default)]
struct Raw {
    start: Option<NaiveDateTime>,
    end: Option<NaiveDateTime>,
    all_day: bool,
    title: String,
    location: String,
    description: String,
    conference: String,
    calendar: String,
    rrule: String,
    exdates: Vec<NaiveDateTime>,
    /// Set on an occurrence moved or cancelled: the original start it replaces.
    recurrence_id: Option<NaiveDateTime>,
    uid: String,
    cancelled: bool,
}

static CACHE: Mutex<Option<HashMap<String, (Instant, Vec<Raw>)>>> = Mutex::new(None);

/// Lines with the folded continuations joined back.
fn unfold(text: &str) -> Vec<String> {
    let mut lines: Vec<String> = vec![];
    for line in text.lines() {
        match (line.strip_prefix(' ').or_else(|| line.strip_prefix('\t')), lines.last_mut()) {
            (Some(rest), Some(last)) => last.push_str(rest),
            _ => lines.push(line.to_owned()),
        }
    }
    lines
}

fn unescape(v: &str) -> String {
    v.replace("\\n", "\n").replace("\\N", "\n").replace("\\,", ",").replace("\\;", ";").replace("\\\\", "\\")
}

/// A DTSTART-like value with its parameters: local time, and whether it is a whole day.
fn time(params: &str, value: &str) -> Option<(NaiveDateTime, bool)> {
    let value = value.trim();
    if params.contains("VALUE=DATE") && !params.contains("VALUE=DATE-TIME") || value.len() == 8 {
        let d = NaiveDate::parse_from_str(value, "%Y%m%d").ok()?;
        return Some((d.and_time(NaiveTime::MIN), true));
    }
    let naive = NaiveDateTime::parse_from_str(value.trim_end_matches('Z'), "%Y%m%dT%H%M%S").ok()?;
    if value.ends_with('Z') {
        return Some((Utc.from_utc_datetime(&naive).with_timezone(&Local).naive_local(), false));
    }
    let tzid = params.split(';').find_map(|p| p.strip_prefix("TZID=")).map(|t| t.trim_matches('"'));
    if let Some(tz) = tzid.and_then(|t| t.parse::<chrono_tz::Tz>().ok()) {
        if let Some(t) = tz.from_local_datetime(&naive).earliest() {
            return Some((t.with_timezone(&Local).naive_local(), false));
        }
    }
    Some((naive, false))
}

/// The first video-call address in `text`: Google Meet, Zoom, Teams or Webex.
fn meeting_link(text: &str) -> Option<String> {
    const HOSTS: [&str; 5] = ["meet.google.com/", "zoom.us/", "teams.microsoft.com/", "teams.live.com/", "webex.com/"];
    text.split(|c: char| c.is_whitespace() || matches!(c, '<' | '>' | '"' | '\'' | '(' | ')' | ','))
        .map(|w| w.trim_end_matches(['.', ';']))
        .find(|w| w.starts_with("https://") && HOSTS.iter().any(|h| w.contains(h)))
        .map(str::to_owned)
}

fn parse(text: &str) -> Vec<Raw> {
    let mut events = vec![];
    let mut current: Option<Raw> = None;
    let mut calendar = String::new();
    for line in unfold(text) {
        match line.trim_end() {
            "BEGIN:VEVENT" => current = Some(Raw::default()),
            "END:VEVENT" => events.extend(current.take()),
            _ => {}
        }
        let Some(ev) = current.as_mut() else {
            if let Some(name) = line.strip_prefix("X-WR-CALNAME:") {
                calendar = unescape(name.trim());
            }
            continue;
        };
        let Some((key, value)) = line.split_once(':') else { continue };
        let (name, params) = key.split_once(';').unwrap_or((key, ""));
        match name {
            "DTSTART" => {
                if let Some((t, day)) = time(params, value) {
                    ev.start = Some(t);
                    ev.all_day = day;
                }
            }
            "DTEND" => ev.end = time(params, value).map(|(t, _)| t),
            "SUMMARY" => ev.title = unescape(value),
            "LOCATION" => ev.location = unescape(value),
            "DESCRIPTION" => ev.description = unescape(value),
            "X-GOOGLE-CONFERENCE" | "X-MICROSOFT-SKYPETEAMSMEETINGURL" => ev.conference = value.trim().to_owned(),
            "RRULE" => ev.rrule = value.to_owned(),
            "UID" => ev.uid = value.to_owned(),
            "STATUS" => ev.cancelled = value.trim() == "CANCELLED",
            "RECURRENCE-ID" => ev.recurrence_id = time(params, value).map(|(t, _)| t),
            "EXDATE" => ev.exdates.extend(value.split(',').filter_map(|v| time(params, v).map(|(t, _)| t))),
            _ => {}
        }
    }
    for e in &mut events {
        e.calendar.clone_from(&calendar);
    }
    events
}

fn weekday(code: &str) -> Option<Weekday> {
    // BYDAY may carry a position ("1MO", "-1FR"): only the day is used.
    match code.trim_start_matches(|c: char| c == '-' || c == '+' || c.is_ascii_digit()) {
        "MO" => Some(Weekday::Mon),
        "TU" => Some(Weekday::Tue),
        "WE" => Some(Weekday::Wed),
        "TH" => Some(Weekday::Thu),
        "FR" => Some(Weekday::Fri),
        "SA" => Some(Weekday::Sat),
        "SU" => Some(Weekday::Sun),
        _ => None,
    }
}

/// The starts of a repeating event up to `until` (inclusive).
fn occurrences(start: NaiveDateTime, rrule: &str, until: NaiveDate) -> Vec<NaiveDateTime> {
    let rule: HashMap<&str, &str> = rrule.split(';').filter_map(|p| p.split_once('=')).collect();
    let interval: u32 = rule.get("INTERVAL").and_then(|i| i.parse().ok()).unwrap_or(1).max(1);
    let count: Option<usize> = rule.get("COUNT").and_then(|c| c.parse().ok());
    let last = rule.get("UNTIL").and_then(|u| time("", u)).map(|(t, _)| t);
    let days: Vec<Weekday> = rule.get("BYDAY").map(|d| d.split(',').filter_map(weekday).collect()).unwrap_or_default();
    let mut out = vec![];
    let push = |t: NaiveDateTime, out: &mut Vec<NaiveDateTime>| -> bool {
        if t < start {
            return true;
        }
        if last.is_some_and(|l| t > l) || t.date() > until || count.is_some_and(|c| out.len() >= c) {
            return false;
        }
        out.push(t);
        out.len() < MAX_OCCURRENCES
    };
    match rule.get("FREQ").copied() {
        Some("DAILY") => {
            let mut t = start;
            while push(t, &mut out) {
                t += chrono::Duration::days(interval as i64);
            }
        }
        Some("WEEKLY") => {
            let days = if days.is_empty() { vec![start.weekday()] } else { days };
            // Week by week from the Monday of the first one.
            let mut monday = start.date() - Days::new(start.weekday().num_days_from_monday() as u64);
            'weeks: loop {
                let mut week: Vec<NaiveDateTime> =
                    days.iter().map(|d| (monday + Days::new(d.num_days_from_monday() as u64)).and_time(start.time())).collect();
                week.sort();
                for t in week {
                    if !push(t, &mut out) {
                        break 'weeks;
                    }
                }
                monday = monday + Days::new(7 * interval as u64);
            }
        }
        Some("MONTHLY") => {
            let mut n = 0;
            while let Some(t) = start.checked_add_months(Months::new(n * interval)) {
                if !push(t, &mut out) {
                    break;
                }
                n += 1;
            }
        }
        Some("YEARLY") => {
            let mut n = 0;
            while let Some(t) = start.checked_add_months(Months::new(12 * n * interval)) {
                if !push(t, &mut out) {
                    break;
                }
                n += 1;
            }
        }
        _ => {
            push(start, &mut out);
        }
    }
    out
}

/// The events of `raw` that start on `day`.
fn on_day(raw: &[Raw], day: NaiveDate) -> Vec<Event> {
    // Occurrences moved or cancelled one by one replace the series' own.
    let replaced: Vec<(&str, NaiveDateTime)> =
        raw.iter().filter_map(|e| Some((e.uid.as_str(), e.recurrence_id?))).collect();
    let mut events = vec![];
    for e in raw {
        let Some(start) = e.start else { continue };
        let length = e.end.map_or(chrono::Duration::hours(1), |end| end - start);
        let starts = if e.rrule.is_empty() || e.recurrence_id.is_some() { vec![start] } else { occurrences(start, &e.rrule, day) };
        for s in starts {
            let overridden = e.recurrence_id.is_none() && replaced.contains(&(e.uid.as_str(), s));
            if s.date() != day || e.cancelled || e.exdates.contains(&s) || overridden {
                continue;
            }
            let link = Some(e.conference.clone())
                .filter(|c| c.starts_with("https://"))
                .or_else(|| meeting_link(&e.location))
                .or_else(|| meeting_link(&e.description))
                .unwrap_or_default();
            events.push(Event {
                start: s,
                end: s + length,
                all_day: e.all_day,
                title: e.title.clone(),
                location: e.location.clone(),
                link,
                calendar: e.calendar.clone(),
            });
        }
    }
    events.sort_by_key(|e| (!e.all_day, e.start));
    events
}

fn fetch(url: &str) -> Result<Vec<Raw>, String> {
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let cache = cache.get_or_insert_with(HashMap::new);
    if let Some((at, raw)) = cache.get(url) {
        if at.elapsed() < FRESH {
            return Ok(raw.clone());
        }
    }
    // webcal:// is https:// for downloading.
    let https = url.replacen("webcal://", "https://", 1);
    let text = ureq::get(&https)
        .config()
        .timeout_global(Some(Duration::from_secs(20)))
        .build()
        .call()
        .map_err(|e| format!("Calendar: {e}"))?
        .body_mut()
        .with_config()
        .limit(20 * 1024 * 1024)
        .read_to_string()
        .map_err(|e| format!("Calendar: {e}"))?;
    let raw = parse(&text);
    cache.insert(url.to_owned(), (Instant::now(), raw.clone()));
    Ok(raw)
}

pub fn urls(app: &App) -> Vec<String> {
    let saved = app.db().setting("calendar_urls").ok().flatten().unwrap_or_default();
    saved.lines().map(str::trim).filter(|l| !l.is_empty()).map(str::to_owned).collect()
}

/// The events of every calendar on `day`. An error only when no calendar could be read.
pub fn events(app: &App, day: NaiveDate) -> Result<Vec<Event>, String> {
    let urls = urls(app);
    if urls.is_empty() {
        return Err("No calendars yet: add their iCal links in the settings.".into());
    }
    let (mut all, mut errors) = (vec![], vec![]);
    for url in &urls {
        match fetch(url) {
            Ok(raw) => all.extend(on_day(&raw, day)),
            Err(e) => errors.push(e),
        }
    }
    if all.is_empty() && errors.len() == urls.len() {
        return Err(errors.join("; "));
    }
    all.sort_by_key(|e| (!e.all_day, e.start));
    all.dedup();
    Ok(all)
}

/// `days` days of every calendar from `from`. An error only when no calendar could be read.
pub fn days(app: &App, from: NaiveDate, days: u64) -> Result<Vec<Day>, String> {
    (0..days)
        .map(|i| {
            let day = from + Days::new(i);
            events(app, day).map(|events| Day { day, events })
        })
        .collect()
}

/// Timed events starting within the next `minutes`, for the heads-up before a meeting.
pub fn starting_soon(app: &App, minutes: i64) -> Vec<Event> {
    let now = Local::now().naive_local();
    let today = now.date();
    let mut soon: Vec<Event> = events(app, today).unwrap_or_default();
    if (now + chrono::Duration::minutes(minutes)).date() != today {
        soon.extend(events(app, today + Days::new(1)).unwrap_or_default());
    }
    soon.retain(|e| !e.all_day && e.start > now && e.start <= now + chrono::Duration::minutes(minutes));
    soon
}

#[cfg(test)]
mod tests {
    use super::*;

    const ICS: &str = "BEGIN:VCALENDAR\r\n\
BEGIN:VEVENT\r\nUID:a\r\nDTSTART;TZID=Europe/Kyiv:20261201T100000\r\nDTEND;TZID=Europe/Kyiv:20261201T101500\r\n\
RRULE:FREQ=WEEKLY;BYDAY=TU,TH\r\nEXDATE;TZID=Europe/Kyiv:20261222T100000\r\nSUMMARY:Stand-up\\, team\r\nEND:VEVENT\r\n\
BEGIN:VEVENT\r\nUID:b\r\nDTSTART;VALUE=DATE:20261224\r\nDTEND;VALUE=DATE:20261225\r\nSUMMARY:Christmas Eve\r\nEND:VEVENT\r\n\
BEGIN:VEVENT\r\nUID:a\r\nRECURRENCE-ID;TZID=Europe/Kyiv:20261224T100000\r\nDTSTART;TZID=Europe/Kyiv:20261224T120000\r\n\
DTEND;TZID=Europe/Kyiv:20261224T121500\r\nSUMMARY:Stand-up (moved)\r\nEND:VEVENT\r\n\
BEGIN:VEVENT\r\nUID:c\r\nDTSTART:20261223T130000Z\r\nDTEND:20261223T140000Z\r\nSUMMARY:Call with\r\n  Frank\r\nEND:VEVENT\r\n\
END:VCALENDAR\r\n";

    fn kyiv(d: &str, t: &str) -> NaiveDateTime {
        let naive = NaiveDateTime::parse_from_str(&format!("{d} {t}"), "%Y-%m-%d %H:%M").unwrap();
        chrono_tz::Europe::Kyiv.from_local_datetime(&naive).unwrap().with_timezone(&Local).naive_local()
    }

    #[test]
    fn weekly_meetings_repeat_skip_exceptions_and_move() {
        let raw = parse(ICS);
        let day = |d: &str| on_day(&raw, d.parse().unwrap());
        assert_eq!(day("2026-12-17")[0].start, kyiv("2026-12-17", "10:00"));
        assert_eq!(day("2026-12-17")[0].title, "Stand-up, team");
        assert!(day("2026-12-22").is_empty(), "EXDATE");
        assert!(day("2026-12-21").is_empty(), "Monday");
        let eve = day("2026-12-24");
        assert_eq!(eve.len(), 2);
        assert!(eve[0].all_day && eve[0].title == "Christmas Eve");
        assert_eq!((eve[1].title.as_str(), eve[1].start), ("Stand-up (moved)", kyiv("2026-12-24", "12:00")));
        let call = day("2026-12-23");
        assert_eq!(call[0].title, "Call with Frank");
        assert_eq!(call[0].end - call[0].start, chrono::Duration::hours(1));
    }

    #[test]
    fn the_video_call_and_the_calendar_name_are_found() {
        let ics = "BEGIN:VCALENDAR\r\nX-WR-CALNAME:Work\r\nBEGIN:VEVENT\r\nUID:m\r\nDTSTART:20261223T130000Z\r\n\
SUMMARY:Sync\r\nDESCRIPTION:Agenda\\nJoin: https://us02web.zoom.us/j/123?pwd=x.\\nThanks\r\nEND:VEVENT\r\n\
BEGIN:VEVENT\r\nUID:g\r\nDTSTART:20261223T150000Z\r\nSUMMARY:Review\r\nX-GOOGLE-CONFERENCE:https://meet.google.com/abc-defg-hij\r\n\
DESCRIPTION:-::~:~::-\\nJoin with Google Meet: https://meet.google.com/abc-defg-hij\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        let day = on_day(&parse(ics), "2026-12-23".parse().unwrap());
        assert_eq!(day[0].link, "https://us02web.zoom.us/j/123?pwd=x");
        assert_eq!(day[1].link, "https://meet.google.com/abc-defg-hij");
        assert_eq!(day[0].calendar, "Work");
        assert_eq!(meeting_link("see https://example.com"), None);
    }

    #[test]
    fn counts_and_intervals_end_a_series() {
        let start = NaiveDateTime::parse_from_str("2026-01-05 09:00", "%Y-%m-%d %H:%M").unwrap();
        let until: NaiveDate = "2026-12-31".parse().unwrap();
        assert_eq!(occurrences(start, "FREQ=DAILY;COUNT=3", until).len(), 3);
        let biweekly = occurrences(start, "FREQ=WEEKLY;INTERVAL=2;BYDAY=MO", until);
        assert_eq!(biweekly[1].date(), "2026-01-19".parse::<NaiveDate>().unwrap());
        assert_eq!(occurrences(start, "FREQ=MONTHLY;UNTIL=20260401T000000Z", until).len(), 3);
    }
}

#[cfg(test)]
mod live {
    use super::*;

    #[test]
    #[ignore = "downloads Google's public calendar of Ukrainian holidays"]
    fn a_real_google_calendar_is_read() {
        let raw = fetch("https://calendar.google.com/calendar/ical/en.ukrainian%23holiday%40group.v.calendar.google.com/public/basic.ics").unwrap();
        println!("{} events", raw.len());
        let christmas = on_day(&raw, "2026-12-25".parse().unwrap());
        println!("{christmas:?}");
        assert!(christmas.iter().any(|e| e.all_day && e.title.contains("Christmas")));
    }
}
