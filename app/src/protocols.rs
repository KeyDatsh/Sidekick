//! Modes and protocols: the new logic of the Deck.
//!
//! A mode says how much Sidekick shows and interrupts: `work` (everything), `focus` (the HUD dims to
//! the Core and one mission; reminders wait until the focus block ends), `meeting` (subtitles and
//! the Core; set while a meeting runs), `mix` (work and evening together: a calmer HUD with the top
//! missions), `chill` (after work: no missions, the evening's own colour; reminders still come) and
//! `off` (off duty: the clock and what is due now).
//!
//! A protocol is a named routine of steps, started by voice, by the Deck or on time: open the work
//! apps, change the mode, then let the assistant read and say what matters. Each step shows in the
//! Deck and on the HUD as it runs (`protocol` event).

use std::{
    sync::Mutex,
    time::{Duration, Instant},
};

use chrono::{Local, NaiveDateTime};
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager};

use crate::{agent, apps, calendar, db::iso, today, tts, App, Settings};

pub const MODES: [&str; 6] = ["work", "focus", "mix", "chill", "meeting", "off"];
/// How long a focus block lasts unless asked otherwise.
pub const FOCUS_MINUTES: i64 = 50;
const FMT: &str = "%Y-%m-%d %H:%M";

pub struct Protocol {
    pub id: &'static str,
    pub name: &'static str,
    /// What it does, for the Deck and for the assistant's tool.
    pub about: &'static str,
}

pub const PROTOCOLS: [Protocol; 8] = [
    Protocol { id: "morning_briefing", name: "Morning briefing", about: "Today's missions, meetings, reminders and what Claude Code did since yesterday." },
    Protocol { id: "start_work", name: "Start work", about: "Work mode, opens the work apps, then the briefing." },
    Protocol { id: "focus", name: "Focus 50", about: "Focus mode for 50 minutes: the HUD dims and reminders wait." },
    Protocol { id: "meeting_prep", name: "Meeting prep", about: "What to know before the next meeting in the calendar." },
    Protocol { id: "debrief", name: "Debrief", about: "Writes today's report and reads it out, per client, for approval." },
    Protocol { id: "shutdown", name: "Shutdown", about: "After asking: closes every open program and turns the PC off (in a minute; “stop” cancels)." },
    Protocol { id: "chill", name: "Chill", about: "After work: closes the work apps, opens Steam and Discord, chill mode and a word on the day." },
    Protocol { id: "mix", name: "Mix", about: "Work and evening together: opens Steam and Discord, keeps the work apps, mix mode." },
];

#[derive(Serialize, Clone, Default, Debug)]
pub struct Step {
    pub label: String,
    /// pending, running, done, failed
    pub state: String,
    pub note: String,
}

/// The protocol running or last run, for the Deck.
#[derive(Serialize, Clone, Default, Debug)]
pub struct Run {
    pub id: String,
    pub name: String,
    pub steps: Vec<Step>,
    pub running: bool,
    pub failed: bool,
    /// The user said "stop".
    pub stopped: bool,
}

static RUN: Mutex<Option<Run>> = Mutex::new(None);
/// The user said "stop": the protocol ends before its next step.
static CANCEL: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
const CANCELLED: &str = "Protocol stopped.";

/// Stops the protocol running, if one is. False: none was.
pub fn cancel() -> bool {
    let running = current().is_some_and(|r| r.running);
    if running {
        CANCEL.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    // The PC counting down to off: "stop" calls it off.
    let shutdown = SHUTDOWN_PENDING.swap(false, std::sync::atomic::Ordering::Relaxed) && apps::cancel_shutdown();
    if shutdown {
        tts::say("Shutdown cancelled. The PC stays on.");
    }
    running || shutdown
}

/// The Shutdown protocol started the PC's countdown, which "stop" can still call off.
static SHUTDOWN_PENDING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// How long the PC waits before it turns off, for a "stop" to come in time.
const SHUTDOWN_SECONDS: u32 = 60;

/// For tests: `SIDEKICK_DRY_SHUTDOWN` set, the Shutdown protocol only says which apps it would close
/// and does not turn the PC off.
fn dry_shutdown() -> bool {
    std::env::var_os("SIDEKICK_DRY_SHUTDOWN").is_some()
}

/// Opens the evening apps (Steam, Discord…); the step's note.
fn open_evening(app: &App) -> Result<String, String> {
    let settings = Settings::load(&app.db());
    let list = apps::with_always(&settings.evening_apps, &settings.always_apps);
    if list.is_empty() {
        return Ok("No evening apps set up".into());
    }
    let (opened, errors) = apps::start(&list);
    if !errors.is_empty() {
        return Err(format!("Could not open: {}", errors.join("; ")));
    }
    Ok(if opened.is_empty() { "Already open".into() } else { opened.join(", ") })
}

/// Closes the work apps; the step's note.
fn close_work(app: &App) -> String {
    let settings = Settings::load(&app.db());
    let list = apps::without_always(&settings.work_apps, &settings.always_apps);
    let closed = apps::finish(&list);
    if closed.is_empty() { "Nothing to close".into() } else { closed.join(", ") }
}

pub fn current() -> Option<Run> {
    RUN.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

fn update(handle: &AppHandle, f: impl FnOnce(&mut Run)) {
    let run = {
        let mut guard = RUN.lock().unwrap_or_else(|e| e.into_inner());
        let Some(run) = guard.as_mut() else { return };
        f(run);
        run.clone()
    };
    let _ = handle.emit("protocol", run);
}

// Modes

#[derive(Serialize, Clone, Debug)]
pub struct ModeState {
    pub mode: String,
    /// While in focus: when it ends, YYYY-MM-DD HH:MM.
    pub focus_until: Option<String>,
}

pub fn mode(app: &App) -> ModeState {
    let db = app.db();
    let mode = db.setting("mode").ok().flatten().filter(|m| MODES.contains(&m.as_str())).unwrap_or_else(|| "work".into());
    let focus_until = (mode == "focus").then(|| db.setting("focus_until").ok().flatten()).flatten();
    ModeState { mode, focus_until }
}

/// Changes the mode and tells the windows.
pub fn set_mode(handle: &AppHandle, mode: &str) -> Result<(), String> {
    if !MODES.contains(&mode) {
        return Err(format!("No mode named {mode}"));
    }
    let app = handle.state::<App>();
    {
        let db = app.db();
        db.set_setting("mode", mode).map_err(|e| e.to_string())?;
        if mode == "focus" {
            let until = Local::now().naive_local() + chrono::Duration::minutes(FOCUS_MINUTES);
            db.set_setting("focus_until", &until.format(FMT).to_string()).map_err(|e| e.to_string())?;
        }
    }
    let _ = handle.emit("mode", self::mode(&app));
    crate::icon::apply(handle, mode);
    crate::cues::play(crate::cues::Cue::Mode);
    Ok(())
}

pub fn label(mode: &str) -> &'static str {
    match mode {
        "focus" => "Focus",
        "meeting" => "Meeting",
        "off" => "Off duty",
        "mix" => "Mix",
        "chill" => "Chill",
        _ => "Work",
    }
}

/// A meeting started or ended: the mode follows, and goes back to what it was after.
pub fn meeting(handle: &AppHandle, running: bool) {
    let app = handle.state::<App>();
    let now = mode(&app).mode;
    if running && now != "meeting" {
        let _ = app.db().set_setting("mode_before_meeting", &now);
        let _ = set_mode(handle, "meeting");
    } else if !running && now == "meeting" {
        let back = app.db().setting("mode_before_meeting").ok().flatten().unwrap_or_else(|| "work".into());
        let _ = set_mode(handle, &back);
    }
}

/// Called on the background tick: a focus block that is over goes back to work.
pub fn tick(handle: &AppHandle) {
    let app = handle.state::<App>();
    let state = mode(&app);
    let Some(until) = state.focus_until.and_then(|u| NaiveDateTime::parse_from_str(&u, FMT).ok()) else { return };
    if state.mode == "focus" && Local::now().naive_local() >= until {
        let _ = set_mode(handle, "work");
        agent::announce(handle, "Focus block finished. Back to work mode.");
    }
}

/// Reminders wait while the user is in focus.
pub fn reminders_wait(app: &App) -> bool {
    mode(app).mode == "focus"
}

/// The Chill protocol's word on the day, spoken: no Claude call, it should be instant.
pub fn wrap_up(done: usize, total: usize) -> String {
    let day = match (done, total) {
        (_, 0) => "No missions were set today.".to_owned(),
        (d, t) if d == t => format!("All {t} missions done today. Nice work."),
        (0, t) => format!("None of the {t} missions got done today; they will be there tomorrow."),
        (d, t) => format!("{d} of {t} missions done today; the rest carry over to tomorrow."),
    };
    format!("Chill mode. {day} Enjoy your evening.")
}

// Protocols

/// Starts a protocol on its own thread. Errors: no such protocol, or one is running already.
pub fn start(handle: &AppHandle, id: &str) -> Result<&'static str, String> {
    let protocol = PROTOCOLS.iter().find(|p| p.id == id).ok_or_else(|| format!("No protocol named {id}"))?;
    let steps: Vec<&str> = match id {
        "morning_briefing" => vec!["Read the day", "Brief"],
        "start_work" => vec!["Work mode", "Open the work apps", "Read the day", "Brief"],
        "focus" => vec!["Focus mode for 50 minutes"],
        "meeting_prep" => vec!["Find the next meeting", "Look up what is known", "Brief"],
        "debrief" => vec!["Write the report", "Read it out"],
        "shutdown" => vec!["Ask first", "Close every program", "Off duty", "Turn the PC off"],
        "chill" => vec!["Close the work apps", "Open the evening apps", "Chill mode", "Wrap up the day"],
        "mix" => vec!["Open the evening apps", "Mix mode"],
        _ => vec![],
    };
    {
        let mut guard = RUN.lock().unwrap_or_else(|e| e.into_inner());
        if guard.as_ref().is_some_and(|r| r.running) {
            return Err("Another protocol is still running.".into());
        }
        *guard = Some(Run {
            id: id.to_owned(),
            name: protocol.name.to_owned(),
            steps: steps.iter().map(|s| Step { label: (*s).to_owned(), state: "pending".into(), note: String::new() }).collect(),
            running: true,
            failed: false,
            stopped: false,
        });
        CANCEL.store(false, std::sync::atomic::Ordering::Relaxed);
    }
    let handle = handle.clone();
    let id = id.to_owned();
    std::thread::spawn(move || {
        let result = run(&handle, &id);
        update(&handle, |r| {
            r.running = false;
            if result.as_ref().is_err_and(|e| e == CANCELLED) {
                r.stopped = true;
                if let Some(s) = r.steps.iter_mut().find(|s| s.state == "running") {
                    s.state = "stopped".into();
                }
            } else if let Err(e) = &result {
                r.failed = true;
                if let Some(s) = r.steps.iter_mut().find(|s| s.state == "running") {
                    s.state = "failed".into();
                    s.note = e.clone();
                }
            }
        });
        match result {
            Ok(()) => crate::cues::play(crate::cues::Cue::Done),
            Err(e) if e == CANCELLED => agent::announce(&handle, &e),
            Err(e) => {
                crate::cues::play(crate::cues::Cue::Error);
                agent::announce(&handle, &e);
            }
        }
        let _ = handle.emit("changed", ());
    });
    Ok(protocol.name)
}

/// Marks step `i` running, runs `f`, marks it done with its note.
fn step(handle: &AppHandle, i: usize, f: impl FnOnce() -> Result<String, String>) -> Result<(), String> {
    if CANCEL.load(std::sync::atomic::Ordering::Relaxed) {
        return Err(CANCELLED.into());
    }
    update(handle, |r| {
        if let Some(s) = r.steps.get_mut(i) {
            s.state = "running".into();
        }
    });
    let note = f()?;
    if CANCEL.load(std::sync::atomic::Ordering::Relaxed) {
        return Err(CANCELLED.into());
    }
    update(handle, |r| {
        if let Some(s) = r.steps.get_mut(i) {
            s.state = "done".into();
            s.note = note;
        }
    });
    Ok(())
}

/// Hands a request to the assistant and waits for its answer, which it speaks.
fn ask(handle: &AppHandle, request: &str, shown: &str) -> Result<String, String> {
    agent::wait_idle(handle, Duration::from_secs(120));
    agent::submit_with(handle, request.to_owned(), shown);
    let started = Instant::now();
    // The request shows as busy at once; wait until it is answered.
    while agent::view(handle).busy || agent::view(handle).confirm.is_some() {
        if CANCEL.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(CANCELLED.into());
        }
        if started.elapsed() > Duration::from_secs(300) {
            return Err("The assistant took too long.".into());
        }
        std::thread::sleep(Duration::from_millis(300));
    }
    Ok(String::new())
}

const BRIEFING: &str = "Protocol: morning briefing. Using your tools, read today's tasks, today's calendar, the \
reminders still to come and yesterday's day report (what Claude Code did). Then brief me in at most six short \
spoken sentences: the first meeting and when, the missions in progress, what is due today. Do not ask me anything.";

fn run(handle: &AppHandle, id: &str) -> Result<(), String> {
    let app = handle.state::<App>();
    match id {
        "morning_briefing" => {
            step(handle, 0, || Ok(String::new()))?;
            step(handle, 1, || ask(handle, BRIEFING, "Protocol: Morning briefing"))?;
        }
        "start_work" => {
            step(handle, 0, || set_mode(handle, "work").map(|()| String::new()))?;
            step(handle, 1, || {
                let settings = Settings::load(&app.db());
                let list = apps::with_always(&settings.work_apps, &settings.always_apps);
                if list.is_empty() {
                    return Ok("No work apps set up".into());
                }
                let (opened, errors) = apps::start(&list);
                if !errors.is_empty() {
                    return Err(format!("Could not open: {}", errors.join("; ")));
                }
                Ok(if opened.is_empty() { "Already open".into() } else { opened.join(", ") })
            })?;
            let _ = app.db().set_setting("plan_seen", &iso(today()));
            step(handle, 2, || Ok(String::new()))?;
            step(handle, 3, || ask(handle, BRIEFING, "Protocol: Start work"))?;
        }
        "focus" => {
            step(handle, 0, || {
                set_mode(handle, "focus")?;
                tts::say(&format!("Focus mode for {FOCUS_MINUTES} minutes. Reminders will wait."));
                Ok(mode(&app).focus_until.map(|u| format!("until {}", &u[11..])).unwrap_or_default())
            })?;
        }
        "meeting_prep" => {
            let mut next = None;
            step(handle, 0, || {
                let now = Local::now().naive_local();
                let events = calendar::events(&app, today())?;
                let event = events.into_iter().filter(|e| !e.all_day && e.end > now).min_by_key(|e| e.start);
                match event {
                    Some(e) => {
                        let note = format!("{} at {}", e.title, e.start.format("%H:%M"));
                        next = Some(e);
                        Ok(note)
                    }
                    None => Err("No more meetings in the calendar today.".into()),
                }
            })?;
            let e = next.ok_or("No meeting")?;
            step(handle, 1, || Ok(String::new()))?;
            let place = if e.location.trim().is_empty() { String::new() } else { format!(" ({})", e.location.trim()) };
            let request = format!(
                "Protocol: meeting prep for “{}” at {}{place}. Search the notes, tasks and projects for what relates to \
                 it (its words, the client's name). Then tell me in at most five short spoken sentences what I should \
                 know going in. Do not ask me anything.",
                e.title,
                e.start.format("%H:%M"),
            );
            step(handle, 2, || ask(handle, &request, "Protocol: Meeting prep"))?;
        }
        "debrief" => {
            let day = iso(today());
            step(handle, 0, || {
                let generated = crate::generate(&app, &day)?;
                let _ = handle.emit("open_view", "report");
                Ok(if generated.by_claude { "Summaries written".into() } else { "Task titles used (no Claude sign-in)".into() })
            })?;
            let request = format!(
                "Protocol: evening debrief for {day}. Read today's day report. Say, per client, the one-line summary of \
                 what was done (as written in the report), then how many tasks are done and what carries over to \
                 tomorrow. At most seven short sentences. Then ask whether to change any line: when I say \
                 \"change the <client> line to …\", update that task's summary with set_task_summary."
            );
            step(handle, 1, || ask(handle, &request, "Protocol: Debrief"))?;
        }
        "shutdown" => {
            step(handle, 0, || {
                agent::wait_idle(handle, Duration::from_secs(120));
                let what = if dry_shutdown() {
                    "shut down (test run: nothing is closed and the PC stays on)"
                } else {
                    "shut down: close every open program and turn the PC off"
                };
                if agent::confirm(handle, what) {
                    Ok(String::new())
                } else {
                    Err(CANCELLED.into())
                }
            })?;
            step(handle, 1, || {
                let closed = apps::close_all(dry_shutdown());
                let names = if closed.is_empty() { "Nothing was open".into() } else { closed.join(", ") };
                Ok(if dry_shutdown() { format!("Would close: {names}") } else { names })
            })?;
            step(handle, 2, || set_mode(handle, "off").map(|()| String::new()))?;
            step(handle, 3, || {
                if dry_shutdown() {
                    tts::say("Test run: the PC would turn off now.");
                    return Ok("Test run: not turned off".into());
                }
                apps::shutdown_pc(SHUTDOWN_SECONDS)?;
                SHUTDOWN_PENDING.store(true, std::sync::atomic::Ordering::Relaxed);
                tts::say("Good work today. The PC turns off in one minute. Say stop to cancel.");
                Ok(format!("Off in {SHUTDOWN_SECONDS} seconds"))
            })?;
        }
        "mix" => {
            step(handle, 0, || open_evening(&app))?;
            step(handle, 1, || {
                set_mode(handle, "mix")?;
                tts::say("Mix mode. Work stays open; Steam and Discord are on.");
                Ok(String::new())
            })?;
        }
        "chill" => {
            step(handle, 0, || Ok(close_work(&app)))?;
            step(handle, 1, || open_evening(&app))?;
            step(handle, 2, || set_mode(handle, "chill").map(|()| String::new()))?;
            step(handle, 3, || {
                let tasks = app.db().tasks(Some(&iso(today()))).map_err(|e| e.to_string())?;
                let done = tasks.iter().filter(|t| t.done).count();
                let line = wrap_up(done, tasks.len());
                tts::say(&line);
                Ok(format!("{done} of {} missions done", tasks.len()))
            })?;
        }
        _ => return Err(format!("No protocol named {id}")),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_evening_wrap_up_counts_the_day() {
        assert_eq!(wrap_up(3, 3), "Chill mode. All 3 missions done today. Nice work. Enjoy your evening.");
        assert!(wrap_up(1, 4).contains("1 of 4 missions done"));
        assert!(wrap_up(0, 2).contains("None of the 2"));
        assert!(wrap_up(0, 0).contains("No missions"));
    }

    #[test]
    fn every_mode_has_a_label() {
        for m in MODES {
            assert!(m == "work" || label(m) != "Work", "{m}");
        }
    }
}
