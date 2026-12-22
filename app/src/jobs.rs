//! What Sidekick does on its own, on one background thread:
//! - reminders go off (a chime and a spoken message) and repeating ones move to their next time;
//! - a heads-up a few minutes before each calendar event;
//! - work items keep themselves: Claude Code work on a ticket makes a task for it (or marks the task that
//!   names it in progress), and folders whose name matches a project are linked to it;
//! - the day's report is written at the time set in the settings;
//! - once a week, a new claude.ai export is requested (when turned on).

use std::{
    collections::HashSet,
    time::{Duration, Instant},
};

use chrono::{Datelike, Days, Local, Months, NaiveDateTime, Weekday};
use tauri::{AppHandle, Emitter, Manager};

use crate::{agent, calendar, chats, db::iso, today, work, App};

const TICK: Duration = Duration::from_secs(20);
/// How often the work items are brought up to date: reading the sessions takes a moment.
const WORK_EVERY: Duration = Duration::from_secs(10 * 60);
/// The heads-up comes this many minutes before an event.
const HEADS_UP: i64 = 5;
const FMT: &str = "%Y-%m-%d %H:%M";

pub fn start(handle: AppHandle) {
    std::thread::spawn(move || {
        let mut announced: HashSet<String> = HashSet::new();
        // The first work pass waits a little: the start screen comes first.
        let mut last_work = Instant::now() - WORK_EVERY + Duration::from_secs(60);
        loop {
            std::thread::sleep(TICK);
            let app = handle.state::<App>();
            crate::protocols::tick(&handle);
            // In focus, reminders wait for the block to end.
            if !crate::protocols::reminders_wait(&app) {
                reminders(&handle, &app);
            }
            heads_up(&handle, &app, &mut announced);
            if last_work.elapsed() >= WORK_EVERY {
                last_work = Instant::now();
                if let Err(e) = work_items(&app) {
                    eprintln!("work items: {e}");
                }
                // Projects come and go: Whisper should expect their names.
                crate::voice::refresh_vocab(&handle);
                let _ = handle.emit("changed", ());
            }
            scheduled_report(&handle, &app);
            scheduled_briefing(&handle, &app);
            scheduled_shutdown(&handle, &app);
            weekly_export(&app);
        }
    });
}

fn chime() {
    crate::cues::play(crate::cues::Cue::Alert);
}

/// The next time of a repeating reminder after `now`; None when it does not repeat.
pub fn next_due(due: NaiveDateTime, repeat: &str, now: NaiveDateTime) -> Option<NaiveDateTime> {
    let step = |t: NaiveDateTime| -> Option<NaiveDateTime> {
        match repeat {
            "daily" => Some(t + Days::new(1)),
            "weekdays" => {
                let mut n = t + Days::new(1);
                while matches!(n.weekday(), Weekday::Sat | Weekday::Sun) {
                    n = n + Days::new(1);
                }
                Some(n)
            }
            "weekly" => Some(t + Days::new(7)),
            "monthly" => t.checked_add_months(Months::new(1)),
            _ => None,
        }
    };
    let mut next = step(due)?;
    while next <= now {
        next = step(next)?;
    }
    Some(next)
}

fn reminders(handle: &AppHandle, app: &App) {
    let now = Local::now().naive_local();
    let due: Vec<_> = app.db().reminders().unwrap_or_default().into_iter().filter(|r| {
        NaiveDateTime::parse_from_str(&r.due, FMT).is_ok_and(|t| t <= now)
    }).collect();
    for r in due {
        chime();
        agent::announce(handle, &format!("Reminder: {}", r.text));
        let next = NaiveDateTime::parse_from_str(&r.due, FMT).ok().and_then(|t| next_due(t, &r.repeat, now));
        let next = next.map(|t| t.format(FMT).to_string());
        if let Err(e) = app.db().reminder_fired(r.id, next.as_deref()) {
            eprintln!("reminder {}: {e}", r.id);
        }
    }
}

fn heads_up(handle: &AppHandle, app: &App, announced: &mut HashSet<String>) {
    if calendar::urls(app).is_empty() {
        return;
    }
    for e in calendar::starting_soon(app, HEADS_UP) {
        let key = format!("{} {}", e.start, e.title);
        if announced.insert(key) {
            let minutes = (e.start - Local::now().naive_local()).num_minutes().max(1);
            chime();
            agent::announce(handle, &format!("In {minutes} minutes: {}.", e.title));
        }
    }
}

/// Normalised for comparing folder and project names: "acme-bakery.com" -> "acmebakerycom".
fn squash(s: &str) -> String {
    s.to_lowercase().chars().filter(|c| c.is_alphanumeric()).collect()
}

/// Brings today's tasks and folder links up to date with today's Claude Code work.
pub fn work_items(app: &App) -> Result<(), String> {
    let err = |e: rusqlite::Error| e.to_string();
    let today_iso = iso(today());
    let (folders, projects) = {
        let db = app.db();
        (db.folders().map_err(err)?, db.projects().map_err(err)?)
    };
    let repos: Vec<String> = folders.iter().filter(|(_, p)| p.is_some()).map(|(f, _)| f.clone()).collect();
    let work = work::day(today(), &repos);
    for folder in &work {
        let link = folders.iter().find(|(f, _)| work::key(f) == work::key(&folder.path));
        let project = match link {
            Some((_, p)) => *p,
            None => {
                // A folder named like exactly one project is linked to it.
                let name = squash(std::path::Path::new(&folder.path).file_name().map(|n| n.to_string_lossy()).unwrap_or_default().as_ref());
                let matches: Vec<i64> = projects
                    .iter()
                    .filter(|p| {
                        let (pn, pc) = (squash(&p.name), squash(&p.client));
                        name.len() >= 3 && ((!pn.is_empty() && (name.contains(&pn) || pn.contains(&name))) || name == pc)
                    })
                    .map(|p| p.id)
                    .collect();
                if let [only] = matches[..] {
                    app.db().set_folder(&folder.path, Some(only)).map_err(err)?;
                    Some(only)
                } else {
                    None
                }
            }
        };
        for ticket in &folder.tickets {
            let db = app.db();
            // Any task, on any day, that names the ticket.
            let named = db.tasks_naming(&ticket.key).map_err(err)?;
            if let Some(task) = named.iter().find(|t| !t.done) {
                if !task.started {
                    db.set_started(task.id, true, &today_iso).map_err(err)?;
                }
                continue;
            }
            if !named.is_empty() {
                continue; // done already: new work on it is not a new task
            }
            let first: String = ticket.requests.first().map(|r| r.chars().take(70).collect()).unwrap_or_default();
            let title = if first.is_empty() { ticket.key.clone() } else { format!("{}: {first}", ticket.key) };
            let id = db.add_task(&title, "Added by Sidekick from Claude Code work on this ticket.", project, Some(&today_iso)).map_err(err)?;
            db.set_started(id, true, &today_iso).map_err(err)?;
        }
    }
    Ok(())
}

fn scheduled_report(handle: &AppHandle, app: &App) {
    let at = app.db().setting("report_time").ok().flatten().unwrap_or_default();
    let Ok(at) = chrono::NaiveTime::parse_from_str(at.trim(), "%H:%M") else { return };
    let now = Local::now().naive_local();
    let day = iso(now.date());
    let last = app.db().setting("report_auto_last").ok().flatten().unwrap_or_default();
    if now.time() < at || last == day {
        return;
    }
    let _ = app.db().set_setting("report_auto_last", &day);
    match crate::generate(app, &day) {
        Ok(_) => {
            chime();
            agent::announce(handle, "Your daily report is ready. Say “debrief” to hear it, or open Debrief in the Deck.");
        }
        // Nothing done today is not worth a word.
        Err(e) => eprintln!("scheduled report: {e}"),
    }
}

/// The morning briefing at its time on work days (Monday to Friday), once a day. A PC that wakes
/// up later in the morning still gets it, until noon.
fn scheduled_briefing(handle: &AppHandle, app: &App) {
    let at = app.db().setting("briefing_time").ok().flatten().unwrap_or_default();
    let Ok(at) = chrono::NaiveTime::parse_from_str(at.trim(), "%H:%M") else { return };
    let now = Local::now().naive_local();
    let day = iso(now.date());
    let last = app.db().setting("briefing_last").ok().flatten().unwrap_or_default();
    if !briefing_due(now, at, &last) {
        return;
    }
    let _ = app.db().set_setting("briefing_last", &day);
    if let Err(e) = crate::protocols::start(handle, "morning_briefing") {
        eprintln!("scheduled briefing: {e}");
    }
}

fn briefing_due(now: NaiveDateTime, at: chrono::NaiveTime, last: &str) -> bool {
    workday_due(now, at, chrono::NaiveTime::from_hms_opt(12, 0, 0), last)
}

/// On a work day, from `at` until `until` (None: the end of the day), unless done today already.
fn workday_due(now: NaiveDateTime, at: chrono::NaiveTime, until: Option<chrono::NaiveTime>, last: &str) -> bool {
    let before_end = until.is_none_or(|u| now.time() < u.max(at));
    !matches!(now.weekday(), Weekday::Sat | Weekday::Sun) && now.time() >= at && before_end && last != iso(now.date())
}

/// At the shutdown time on work days, once a day: Sidekick asks, and on "yes" runs the Shutdown
/// protocol (it closes the work apps, so never without asking). No answer is no.
fn scheduled_shutdown(handle: &AppHandle, app: &App) {
    let at = app.db().setting("shutdown_time").ok().flatten().unwrap_or_default();
    let Ok(at) = chrono::NaiveTime::parse_from_str(at.trim(), "%H:%M") else { return };
    let now = Local::now().naive_local();
    let last = app.db().setting("shutdown_last").ok().flatten().unwrap_or_default();
    if !workday_due(now, at, None, &last) {
        return;
    }
    let _ = app.db().set_setting("shutdown_last", &iso(now.date()));
    if crate::protocols::mode(app).mode == "off" {
        return;
    }
    let handle = handle.clone();
    std::thread::spawn(move || {
        agent::wait_idle(&handle, std::time::Duration::from_secs(300));
        if agent::confirm(&handle, "shut down for the day: close the work apps and go off duty") {
            if let Err(e) = crate::protocols::start(&handle, "shutdown") {
                agent::announce(&handle, &e);
            }
        }
    });
}

fn weekly_export(app: &App) {
    if app.db().setting("chats_export_weekly").ok().flatten().as_deref() != Some("1") {
        return;
    }
    let now = Local::now().naive_local();
    let last = app.db().setting("chats_export_last").ok().flatten().unwrap_or_default();
    let due = NaiveDateTime::parse_from_str(&last, FMT).map_or(true, |t| now - t >= chrono::Duration::days(7));
    if !due || now.time() < chrono::NaiveTime::from_hms_opt(9, 0, 0).unwrap_or_default() {
        return;
    }
    let _ = app.db().set_setting("chats_export_last", &now.format(FMT).to_string());
    if let Err(e) = chats::request_export(app) {
        eprintln!("claude.ai export: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_briefing_runs_once_on_work_day_mornings() {
        let t = |s: &str| NaiveDateTime::parse_from_str(s, FMT).unwrap();
        let nine = chrono::NaiveTime::from_hms_opt(9, 0, 0).unwrap();
        // 2026-12-22 is a Tuesday.
        assert!(!briefing_due(t("2026-12-22 08:59"), nine, ""));
        assert!(briefing_due(t("2026-12-22 09:00"), nine, ""));
        assert!(briefing_due(t("2026-12-22 11:30"), nine, "2026-12-21"));
        assert!(!briefing_due(t("2026-12-22 11:30"), nine, "2026-12-22"));
        assert!(!briefing_due(t("2026-12-22 12:00"), nine, ""));
        assert!(!briefing_due(t("2026-12-26 09:30"), nine, ""));
        // The shutdown asks any time after its hour, once.
        let six = chrono::NaiveTime::from_hms_opt(18, 0, 0).unwrap();
        assert!(workday_due(t("2026-12-22 23:10"), six, None, "2026-12-21"));
        assert!(!workday_due(t("2026-12-22 17:59"), six, None, ""));
    }

    fn t(s: &str) -> NaiveDateTime {
        NaiveDateTime::parse_from_str(s, FMT).unwrap()
    }

    #[test]
    fn repeating_reminders_move_past_now() {
        let now = t("2026-12-22 16:00");
        assert_eq!(next_due(t("2026-12-20 09:00"), "daily", now), Some(t("2026-12-23 09:00")));
        // From Friday the 18th: Monday and Tuesday 09:00 are already past at 16:00 on Tuesday.
        assert_eq!(next_due(t("2026-12-18 09:00"), "weekdays", now), Some(t("2026-12-23 09:00")));
        assert_eq!(next_due(t("2026-12-19 09:00"), "weekdays", t("2026-12-19 10:00")), Some(t("2026-12-21 09:00")));
        assert_eq!(next_due(t("2026-12-22 15:00"), "weekly", now), Some(t("2026-12-29 15:00")));
        assert_eq!(next_due(t("2026-11-30 10:00"), "monthly", now), Some(t("2026-12-30 10:00")));
        assert_eq!(next_due(t("2026-12-22 15:00"), "", now), None);
    }

    #[test]
    fn folder_names_are_compared_without_punctuation() {
        assert_eq!(squash("acme-bakery.com"), "acmebakerycom");
    }
}
