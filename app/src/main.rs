#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod agent;
mod ant;
mod apps;
mod cues;
mod calendar;
mod chats;
mod db;
mod deck;
mod gate;
mod icon;
mod guard;
mod alerts;
mod inbox;
mod limits;
mod jobs;
mod library;
mod llm;
mod meeting;
mod pc;
mod protocols;
mod tts;
mod voice;
mod window;
mod work;

use std::{
    collections::HashMap,
    path::PathBuf,
    str::FromStr,
    sync::{
        atomic::{AtomicU64, Ordering::Relaxed},
        Mutex, MutexGuard,
    },
};

use chrono::{Local, NaiveDate};
use db::{draft_from_text, iso, DayTab, Db, Line, Project, ReportRow, Task};
use serde::{Deserialize, Serialize};
use tauri::{
    menu::{Menu, MenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    AppHandle, Emitter, Manager, State,
};
use tauri_plugin_global_shortcut::{GlobalShortcutExt, Shortcut, ShortcutState};

/// Error text shown to the user.
type Cmd<T> = Result<T, String>;

pub struct App {
    db: Mutex<Db>,
    hotkeys: Mutex<Option<Hotkeys>>,
    pub window: window::WindowState,
    pub meeting: meeting::MeetingState,
    gate: gate::Gate,
    data_dir: PathBuf,
    /// A Claude login waiting for the code from the browser.
    ant_login: Mutex<Option<ant::Login>>,
    assistant: agent::Assistant,
    voice: voice::VoiceState,
}

impl App {
    pub fn db(&self) -> MutexGuard<'_, Db> {
        // A panic while holding the lock cannot leave SQLite half-written.
        self.db.lock().unwrap_or_else(|e| e.into_inner())
    }
}

#[derive(Clone, Copy, PartialEq)]
struct Hotkeys {
    toggle: Shortcut,
    quick: Shortcut,
    /// Held down: the assistant listens; in a meeting, the call hears silence and the assistant translates
    /// what you say instead.
    voice: Shortcut,
}

impl Hotkeys {
    fn all(&self) -> [Shortcut; 3] {
        [self.toggle, self.quick, self.voice]
    }
}

/// What the held voice key started, so that its release ends the same: 0 nothing, 1 voice, 2 the pause.
static HELD_AS: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

#[derive(Serialize, Deserialize, Clone)]
struct Settings {
    toggle_hotkey: String,
    quick_hotkey: String,
    /// Background opacity of the HUD's pods and the subtitles, percent.
    opacity: u8,
    /// Where the HUD's pods dock: top-right, top-left, bottom-right, bottom-left.
    hud_corner: String,
    /// The monitor the HUD is on, by name; empty: the main one.
    hud_monitor: String,
    /// Folder with the speech models; empty means the default, see `models_dir`.
    models_dir: String,
    /// Part of the microphone's name; empty: the Windows default.
    mic_device: String,
    /// Part of the virtual cable's playback device name.
    cable_device: String,
    /// Screen sharing shows the window. Off by default: the window stays private.
    show_in_capture: bool,
    /// Opened by «Start work», closed by «Finish work».
    work_apps: Vec<apps::WorkApp>,
    /// Opened by the Chill and Mix protocols; before the user picks: Steam and Discord.
    evening_apps: Vec<apps::WorkApp>,
    /// Open in every mode: opened with the work and evening apps, never closed with them. Telegram.
    always_apps: Vec<apps::WorkApp>,
    /// Starts with Windows. Lives in the registry, not the database.
    autostart: bool,
    /// Voice commands: the speech model stays loaded while this is on.
    voice: bool,
    voice_hotkey: String,
    /// Listen for "Jarvis, …" all the time, not only while the voice key is held.
    wake_word: bool,
    /// When the day's report writes itself, HH:MM; empty: never.
    report_time: String,
    /// Private iCal links, one per line.
    calendar_urls: String,
    /// Jira Cloud: the site (acme.atlassian.net) and the user's Atlassian email; the token is a secret.
    jira_site: String,
    jira_email: String,
    /// Gmail address (its app password is a secret).
    gmail_address: String,
    /// Outlook address, and the client id of the app the user registered in Azure for the sign-in.
    outlook_address: String,
    outlook_client_id: String,
    /// New mail is read by Claude for tasks to suggest.
    mail_tasks: bool,
    /// Where the claude.ai export lands; empty: Downloads.
    chats_dir: String,
    /// Ask for a new claude.ai export every week.
    chats_export_weekly: bool,
    /// The assistant's voice: a Piper voice from `tts::VOICES`, or "windows".
    tts_voice: String,
    /// How much the Piper voice sounds like a machine, 0 to 100.
    voice_effect: u8,
    /// Short sounds when listening starts and ends, a question waits, a protocol ends.
    sound_cues: bool,
    /// The language voice commands are spoken in: "uk", "en", or "auto" (both, the surer reading wins).
    voice_language: String,
    /// When the morning briefing runs by itself on work days, HH:MM; empty: never.
    briefing_time: String,
    /// When Sidekick offers to shut down for the day on work days, HH:MM; empty: never.
    shutdown_time: String,
}

impl Settings {
    fn load(db: &Db) -> Settings {
        let get = |key, default: &str| db.setting(key).ok().flatten().unwrap_or_else(|| default.into());
        Settings {
            toggle_hotkey: get("toggle_hotkey", "Ctrl+Alt+Space"),
            // Not the mockup's Ctrl+Shift+V: registered globally it would take "paste as plain text" from every app.
            quick_hotkey: get("quick_hotkey", "Ctrl+Alt+KeyV"),
            opacity: get("opacity", "62").parse().unwrap_or(62),
            hud_corner: get("hud_corner", "top-right"),
            hud_monitor: get("hud_monitor", ""),
            models_dir: get("models_dir", ""),
            mic_device: get("mic_device", ""),
            cable_device: get("cable_device", "CABLE Input"),
            show_in_capture: get("show_in_capture", "0") == "1",
            work_apps: serde_json::from_str(&get("work_apps", "[]")).unwrap_or_default(),
            evening_apps: db.setting("evening_apps").ok().flatten()
                .and_then(|j| serde_json::from_str(&j).ok())
                .unwrap_or_else(apps::default_evening_apps),
            always_apps: db.setting("always_apps").ok().flatten()
                .and_then(|j| serde_json::from_str(&j).ok())
                .unwrap_or_else(apps::default_always_apps),
            autostart: apps::autostart(),
            voice: get("voice", "1") == "1",
            voice_hotkey: get("voice_hotkey", "Ctrl+Alt+KeyJ"),
            wake_word: get("wake_word", "0") == "1",
            report_time: get("report_time", ""),
            calendar_urls: get("calendar_urls", ""),
            jira_site: get("jira_site", ""),
            jira_email: get("jira_email", ""),
            gmail_address: get("gmail_address", ""),
            outlook_address: get("outlook_address", ""),
            outlook_client_id: get("outlook_client_id", ""),
            mail_tasks: get("mail_tasks", "1") == "1",
            chats_dir: get("chats_dir", ""),
            chats_export_weekly: get("chats_export_weekly", "0") == "1",
            tts_voice: get("tts_voice", tts::VOICES[0]),
            voice_effect: get("voice_effect", "40").parse().unwrap_or(40),
            sound_cues: get("sound_cues", "1") == "1",
            voice_language: get("voice_language", "uk"),
            briefing_time: get("briefing_time", ""),
            shutdown_time: get("shutdown_time", ""),
        }
    }

    fn hotkeys(&self) -> Cmd<Hotkeys> {
        let parse = |s: &str| Shortcut::from_str(s).map_err(|_| format!("Unrecognized key combination: {s}"));
        let keys = Hotkeys {
            toggle: parse(&self.toggle_hotkey)?,
            quick: parse(&self.quick_hotkey)?,
            voice: parse(&self.voice_hotkey)?,
        };
        let all = keys.all();
        if all.iter().enumerate().any(|(i, k)| all[..i].contains(k)) {
            return Err("Two actions have the same key combination".into());
        }
        Ok(keys)
    }
}

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

fn today() -> NaiveDate {
    Local::now().date_naive()
}

fn valid_day(day: &str) -> Cmd<()> {
    day.parse::<NaiveDate>().map(|_| ()).map_err(|_| format!("Invalid date: {day}"))
}

// State for the page

#[derive(Serialize)]
struct Snapshot {
    today: String,
    tabs: Vec<DayTab>,
    tasks: Vec<Task>,
    /// Today's tasks, for the inactive view and the morning plan.
    today_tasks: Vec<Task>,
    projects: Vec<Project>,
    plan_due: bool,
    active: bool,
    /// The see-through windows can be moved and resized.
    layout: bool,
    hotkeys_ok: bool,
    mode: protocols::ModeState,
    /// The protocol running or last run.
    protocol: Option<protocols::Run>,
    protocols: Vec<ProtocolInfo>,
    /// Monitor names, for the HUD setting.
    monitors: Vec<String>,
    settings: Settings,
    meeting: MeetingView,
    assistant: agent::View,
    voice: voice::Status,
    reminders: Vec<db::Reminder>,
    notes: Vec<db::Note>,
    library: Vec<db::LibraryItem>,
    inbox: inbox::View,
    alerts: alerts::View,
}

#[derive(Serialize)]
struct ProtocolInfo {
    id: &'static str,
    name: &'static str,
    about: &'static str,
}

#[derive(Serialize)]
struct MeetingView {
    status: meeting::Status,
    gate: gate::Status,
    /// Finished lines of the running meeting, for a page that was reloaded mid-meeting.
    lines: Vec<Line>,
    default_models_dir: String,
}

#[tauri::command]
fn snapshot(handle: AppHandle, app: State<App>, day: Option<String>) -> Cmd<Snapshot> {
    // Before the database lock: the worker's reader takes the meeting lock, then the database.
    let (status, meeting_id) = (app.meeting.status(), app.meeting.id());
    let (assistant, voice) = (agent::view(&handle), app.voice.status());
    // Before the database lock: it reads the database itself.
    let mode = protocols::mode(&app);
    let inbox = inbox::view(&app);
    let db = app.db();
    let now = today();
    let today = iso(now);
    db.carry_over(&today).map_err(err)?;
    Ok(Snapshot {
        tabs: db.day_tabs(now).map_err(err)?,
        tasks: db.tasks(day.as_deref()).map_err(err)?,
        today_tasks: db.tasks(Some(&today)).map_err(err)?,
        projects: db.projects().map_err(err)?,
        plan_due: db.setting("plan_seen").map_err(err)?.as_deref() != Some(&today),
        active: app.window.active.load(Relaxed),
        layout: window::layout(&handle),
        hotkeys_ok: app.hotkeys.lock().is_ok_and(|k| k.is_some()),
        mode,
        protocol: protocols::current(),
        protocols: protocols::PROTOCOLS.iter().map(|p| ProtocolInfo { id: p.id, name: p.name, about: p.about }).collect(),
        monitors: window::monitors(&handle),
        settings: Settings::load(&db),
        meeting: MeetingView {
            status,
            gate: app.gate.status(),
            lines: match meeting_id {
                Some(id) => db.lines(id, 50).map_err(err)?,
                None => vec![],
            },
            default_models_dir: app.data_dir.join("models").display().to_string(),
        },
        assistant,
        voice,
        reminders: db.reminders().map_err(err)?,
        notes: db.notes("", 200).map_err(err)?,
        library: db.library().map_err(err)?,
        inbox,
        alerts: alerts::view(),
        today,
    })
}

#[tauri::command]
fn plan_seen(app: State<App>) -> Cmd<()> {
    app.db().set_setting("plan_seen", &iso(today())).map_err(err)
}

// Projects and tasks

#[tauri::command]
fn add_project(app: State<App>, client: String, name: String) -> Cmd<i64> {
    if client.trim().is_empty() {
        return Err("Enter a client".into());
    }
    app.db().add_project(&client, &name).map_err(err)
}

/// Drafts a task from the user's notes with Claude. Nothing is saved: the user checks it first.
/// `(async)`: the network call must not block the window.
#[tauri::command(async)]
fn ai_task(app: State<App>, notes: String) -> Cmd<llm::TaskDraft> {
    let auth = claude_auth().ok_or("AI needs a Claude sign-in or an API key: see Settings.")?;
    let projects = {
        let db = app.db();
        let folders = db.folders().map_err(err)?;
        db.projects()
            .map_err(err)?
            .into_iter()
            .map(|p| {
                let linked = folders.iter().filter(|(_, id)| *id == Some(p.id)).map(|(f, _)| f.clone()).collect();
                (p.id, p.client, p.name, linked)
            })
            .collect::<Vec<_>>()
    };
    llm::task_draft(&auth, &notes, &projects)
}

#[tauri::command]
fn archive_project(app: State<App>, id: i64) -> Cmd<()> {
    app.db().archive_project(id).map_err(err)
}

#[tauri::command]
fn add_task(app: State<App>, title: String, body: String, project: Option<i64>, day: Option<String>) -> Cmd<i64> {
    if title.trim().is_empty() {
        return Err("The task has no title".into());
    }
    if let Some(d) = &day {
        valid_day(d)?;
    }
    app.db().add_task(&title, &body, project, day.as_deref()).map_err(err)
}

#[tauri::command]
fn update_task(app: State<App>, id: i64, title: String, body: String, project: Option<i64>) -> Cmd<()> {
    if title.trim().is_empty() {
        return Err("The task has no title".into());
    }
    app.db().update_task(id, &title, &body, project).map_err(err)
}

#[tauri::command]
fn move_task(app: State<App>, id: i64, day: Option<String>) -> Cmd<()> {
    if let Some(d) = &day {
        valid_day(d)?;
    }
    app.db().move_task(id, day.as_deref()).map_err(err)
}

#[tauri::command]
fn set_done(app: State<App>, id: i64, done: bool) -> Cmd<()> {
    app.db().set_done(id, done, &iso(today())).map_err(err)
}

#[tauri::command]
fn set_started(app: State<App>, id: i64, started: bool) -> Cmd<()> {
    app.db().set_started(id, started, &iso(today())).map_err(err)
}

/// Apps with a window open now, to add to the work apps. `(async)`: it walks every process.
#[tauri::command(async)]
fn open_apps() -> Vec<apps::WorkApp> {
    apps::open_apps()
}

/// Opens the work apps that are not running; returns what it says to the user.
#[tauri::command(async)]
fn start_work(app: State<App>) -> Cmd<String> {
    let s = Settings::load(&app.db());
    let list = apps::with_always(&s.work_apps, &s.always_apps);
    if list.is_empty() {
        return Err("Add work apps in Settings.".into());
    }
    let (opened, errors) = apps::start(&list);
    if !errors.is_empty() {
        return Err(format!("Could not open: {}", errors.join("; ")));
    }
    Ok(match opened.len() {
        0 => "All work apps are already open.".into(),
        _ => format!("Opening: {}", opened.join(", ")),
    })
}

/// Closes the work apps; waits for them, so `(async)`.
#[tauri::command(async)]
fn finish_work(app: State<App>) -> Cmd<String> {
    let s = Settings::load(&app.db());
    let list = apps::without_always(&s.work_apps, &s.always_apps);
    let closed = apps::finish(&list);
    Ok(match closed.len() {
        0 => "Work apps are already closed.".into(),
        _ => format!("Closed: {}", closed.join(", ")),
    })
}

/// `ids`: a day's open tasks in their new order.
#[tauri::command]
fn reorder_tasks(app: State<App>, ids: Vec<i64>) -> Cmd<()> {
    app.db().reorder_tasks(&ids).map_err(err)
}

#[tauri::command]
fn delete_task(app: State<App>, id: i64) -> Cmd<()> {
    app.db().delete_task(id).map_err(err)
}

#[derive(Serialize)]
struct Draft {
    title: String,
    body: String,
}

#[tauri::command]
fn clipboard_draft() -> Draft {
    let text = arboard::Clipboard::new().and_then(|mut c| c.get_text()).unwrap_or_default();
    let (title, body) = draft_from_text(&text);
    Draft { title, body }
}

#[tauri::command]
fn copy_text(text: String) -> Cmd<()> {
    arboard::Clipboard::new().and_then(|mut c| c.set_text(text)).map_err(err)
}

// Report

#[derive(Serialize)]
struct Report {
    rows: Vec<ReportRow>,
    /// Folders with work on that day that are not linked to a project yet.
    unassigned: Vec<work::Folder>,
    /// Task id -> client summary, for the tasks in `rows`.
    task_memos: HashMap<i64, String>,
}

/// Tasks from the database plus Claude Code sessions and commits, grouped by project.
fn build_report(app: &App, day: &str) -> Cmd<Report> {
    let date: NaiveDate = day.parse().map_err(|_| format!("Invalid date: {day}"))?;
    let (mut rows, folders, mut task_memos) = {
        let db = app.db();
        (db.report(day, &iso(today())).map_err(err)?, db.folders().map_err(err)?, db.task_memos(day).map_err(err)?)
    };
    task_memos.retain(|id, _| rows.iter().any(|r| r.tasks.iter().any(|t| t.id == *id)));
    // Linked repositories are checked for commits even on days without a Claude Code session.
    let repos: Vec<String> = folders.iter().filter(|(_, p)| p.is_some()).map(|(f, _)| f.clone()).collect();
    // Reading sessions and running git takes a while: not under the database lock.
    let work = work::day(date, &repos);
    let mut unassigned = vec![];
    for folder in work {
        // Exact match only: work in a repository's subfolders already comes under its root, and a link
        // on a parent folder (say, the home folder) must not swallow every project inside it.
        let link = folders.iter().find(|(f, _)| work::key(f) == work::key(&folder.path));
        match link {
            None => unassigned.push(folder),
            Some((_, None)) => {}
            Some((_, Some(project))) => match rows.iter_mut().find(|r| r.project_id == *project) {
                Some(row) => row.work.push(folder),
                None => {
                    let mut row = app.db().report_row(*project).map_err(err)?;
                    row.work.push(folder);
                    rows.push(row);
                }
            },
        }
    }
    Ok(Report { rows, unassigned, task_memos })
}

/// `(async)`: reading the sessions must not block the window.
#[tauri::command(async)]
fn report(app: State<App>, day: String) -> Cmd<Report> {
    build_report(&app, &day)
}

/// `project`: None leaves the folder out of reports.
#[tauri::command]
fn assign_folder(app: State<App>, path: String, project: Option<i64>) -> Cmd<()> {
    if path.trim().is_empty() {
        return Err("Empty path".into());
    }
    app.db().set_folder(path.trim(), project).map_err(err)
}

#[derive(Serialize)]
struct FolderLink {
    path: String,
    /// None: left out of reports.
    project: Option<i64>,
}

/// Every saved folder link, to change in the settings.
#[tauri::command]
fn folder_links(app: State<App>) -> Cmd<Vec<FolderLink>> {
    let mut links: Vec<FolderLink> =
        app.db().folders().map_err(err)?.into_iter().map(|(path, project)| FolderLink { path, project }).collect();
    links.sort_by_key(|l| l.path.to_lowercase());
    Ok(links)
}

#[tauri::command]
fn forget_folder(app: State<App>, path: String) -> Cmd<()> {
    app.db().forget_folder(&path).map_err(err)
}

#[derive(Serialize)]
struct Generated {
    report: Report,
    /// False: no API key and no `ant` login, the memos are just task titles and commits.
    by_claude: bool,
}

/// `(async)`: the network call must not block the window.
#[tauri::command(async)]
fn generate_report(app: State<App>, day: String) -> Cmd<Generated> {
    generate(&app, &day)
}

/// Writes the client summaries of a day's tasks and saves them.
fn generate(app: &App, day: &str) -> Cmd<Generated> {
    let day = day.to_owned();
    let mut report = build_report(app, &day)?;
    if report.rows.iter().all(|r| r.tasks.is_empty()) {
        return Err("No tasks were started or closed that day".into());
    }
    let auth = claude_auth();
    let task_memos = match &auth {
        Some(auth) => llm::draft(auth, &report.rows)?,
        None => llm::tasks_offline(&report.rows),
    };
    let db = app.db();
    for (id, memo) in task_memos {
        db.save_task_memo(&day, id, &memo).map_err(err)?;
        report.task_memos.insert(id, memo);
    }
    Ok(Generated { report, by_claude: auth.is_some() })
}

// Assistant

/// A request to the assistant. Returns at once: the windows follow the `assistant` event.
#[tauri::command]
fn ask_assistant(handle: AppHandle, text: String) {
    agent::submit(&handle, text);
}

#[tauri::command]
fn new_conversation(handle: AppHandle) {
    agent::clear(&handle);
}

/// The buttons under the assistant's question.
#[tauri::command]
fn answer_assistant(handle: AppHandle, yes: bool) {
    agent::answer(&handle, yes);
}

/// A note typed in the Notes tab: the first line is its title.
#[tauri::command]
fn add_note(app: State<App>, text: String) -> Cmd<()> {
    let text = text.trim();
    let (title, body) = text.split_once('\n').unwrap_or((text, ""));
    if title.trim().is_empty() {
        return Err("The note is empty".into());
    }
    app.db().add_note(title.trim(), body.trim(), None).map(|_| ()).map_err(err)
}

/// The Settings button: a sample of the chosen voice.
#[tauri::command]
fn test_voice() {
    tts::say("Good evening. Your daily report is ready, and you have two meetings tomorrow.");
}

#[tauri::command]
fn delete_note(app: State<App>, id: i64) -> Cmd<()> {
    app.db().delete_note(id).map(|_| ()).map_err(err)
}

#[tauri::command]
fn delete_library_item(app: State<App>, id: i64) -> Cmd<()> {
    app.db().delete_library(id).map(|_| ()).map_err(err)
}

#[tauri::command]
fn cancel_reminder(app: State<App>, id: i64) -> Cmd<()> {
    app.db().cancel_reminder(id).map(|_| ()).map_err(err)
}

/// `(async)`: reading a large export takes a moment.
#[tauri::command(async)]
fn chats_status(app: State<App>) -> String {
    chats::status(&app)
}

#[tauri::command]
fn request_chats_export(app: State<App>) -> Cmd<()> {
    chats::request_export(&app)
}

/// Today's calendar for the windows. `(async)`: the calendars are fetched over the network.
#[tauri::command(async)]
fn calendar_day(app: State<App>, day: String) -> Cmd<Vec<calendar::Event>> {
    let date: NaiveDate = day.parse().map_err(|_| format!("Bad date: {day}"))?;
    calendar::events(&app, date)
}

/// A week of the calendars, for the Calendar module. `(async)`: they are fetched over the network.
#[tauri::command(async)]
fn calendar_week(app: State<App>, from: String) -> Cmd<Vec<calendar::Day>> {
    let date: NaiveDate = from.parse().map_err(|_| format!("Bad date: {from}"))?;
    calendar::days(&app, date, 7)
}

/// Makes Sidekick Claude Code's status line, to read the plan's limits.
#[tauri::command]
fn connect_claude_limits() -> Cmd<()> {
    limits::connect()
}

#[tauri::command]
fn disconnect_claude_limits() -> Cmd<()> {
    limits::disconnect()
}

/// Live readings for the Command Deck. `(async)`: it may wait on nvidia-smi or read the sessions.
#[tauri::command(async)]
fn deck_status() -> deck::Status {
    deck::status()
}

/// Runs the work automation now rather than at its next turn. `(async)`: it reads the sessions.
#[tauri::command(async)]
fn update_work_items(app: State<App>) -> Cmd<()> {
    jobs::work_items(&app)
}

pub(crate) fn clipboard_text() -> Result<String, String> {
    arboard::Clipboard::new().and_then(|mut c| c.get_text()).map_err(err)
}

pub(crate) fn set_clipboard(text: &str) -> Result<(), String> {
    arboard::Clipboard::new().and_then(|mut c| c.set_text(text)).map_err(err)
}

/// Starts or stops the voice worker as the settings say.
fn apply_voice(handle: &AppHandle, settings: &Settings) {
    if settings.voice {
        let models = models_dir(&handle.state::<App>());
        if let Err(e) = voice::start(handle, models, &settings.mic_device, &settings.voice_language, settings.wake_word) {
            eprintln!("voice: {e}");
        }
    } else {
        voice::stop(handle);
    }
}

#[tauri::command]
fn stop_speaking() {
    tts::stop();
}

#[tauri::command]
fn save_task_memo(app: State<App>, day: String, task: i64, memo: String) -> Cmd<()> {
    valid_day(&day)?;
    app.db().save_task_memo(&day, task, &memo).map_err(err)
}

// Meeting

/// Settings, then SIDEKICK_MODELS, then `models` in the data folder.
fn models_dir(app: &App) -> PathBuf {
    let saved = Settings::load(&app.db()).models_dir;
    if !saved.trim().is_empty() {
        return PathBuf::from(saved.trim());
    }
    std::env::var_os("SIDEKICK_MODELS").map(PathBuf::from).unwrap_or_else(|| app.data_dir.join("models"))
}

#[tauri::command]
fn start_meeting(handle: AppHandle, app: State<App>) -> Cmd<()> {
    let mic = Settings::load(&app.db()).mic_device;
    meeting::start(&handle, models_dir(&app), &mic, app.data_dir.join("speech.log"))
}

#[tauri::command]
fn audio_devices() -> gate::Devices {
    gate::devices()
}

/// Counts pause presses, so the safety release below only undoes its own press.
static PRESSES: AtomicU64 = AtomicU64::new(0);

/// The pause key went down or up.
fn pause(handle: &AppHandle, held: bool) {
    let app = handle.state::<App>();
    app.gate.hold(held);
    let meeting = app.meeting.pause(held);
    let _ = handle.emit("pause", serde_json::json!({ "held": held, "meeting": meeting }));
    let press = PRESSES.fetch_add(1, Relaxed) + 1;
    if held {
        // If the key-up is ever lost, the call must not stay muted.
        let handle = handle.clone();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_secs(60));
            if PRESSES.load(Relaxed) == press {
                pause(&handle, false);
            }
        });
    }
}

#[tauri::command]
fn stop_meeting(handle: AppHandle) {
    meeting::stop(&handle);
}

// Modes and protocols

#[tauri::command]
fn set_mode(handle: AppHandle, mode: String) -> Cmd<()> {
    protocols::set_mode(&handle, &mode)
}

/// The Stop button: the request under way, the protocol running and the voice all stop.
#[tauri::command]
fn stop_all(handle: AppHandle) {
    agent::stop_all(&handle);
}

#[tauri::command]
fn run_protocol(handle: AppHandle, id: String) -> Cmd<()> {
    protocols::start(&handle, &id).map(|_| ())
}

// Settings

/// The key lives in Windows Credential Manager, never in the database.
fn key_entry() -> Cmd<keyring::Entry> {
    keyring::Entry::new("Sidekick", "anthropic-api-key").map_err(err)
}

fn api_key() -> Option<String> {
    key_entry()
        .and_then(|e| e.get_password().map_err(err))
        .ok()
        .or_else(|| std::env::var("ANTHROPIC_API_KEY").ok())
        .filter(|k| !k.is_empty())
}

/// A saved API key wins; without one, the `ant auth login` profile.
pub(crate) fn claude_auth() -> Option<llm::Auth> {
    api_key().map(llm::Auth::ApiKey).or_else(|| ant::token().map(llm::Auth::Token))
}

/// "key", "ant", "expired" (ant is there, its login is not) or "none". `(async)`: asking `ant` may start WSL.
#[tauri::command(async)]
fn claude_auth_source() -> &'static str {
    match claude_auth() {
        Some(llm::Auth::ApiKey(_)) => "key",
        Some(llm::Auth::Token(_)) => "ant",
        None if ant::installed() => "expired",
        None => "none",
    }
}

/// Starts `ant auth login` and opens its page in the browser; returns the page's link.
#[tauri::command(async)]
fn start_claude_login(app: State<App>) -> Cmd<String> {
    // A login left waiting is replaced: dropping it stops its process.
    app.ant_login.lock().unwrap_or_else(|e| e.into_inner()).take();
    let (login, url) = ant::start()?;
    *app.ant_login.lock().unwrap_or_else(|e| e.into_inner()) = Some(login);
    Ok(url)
}

/// Passes the code from the login page; returns who is now logged in.
#[tauri::command(async)]
fn finish_claude_login(app: State<App>, code: String) -> Cmd<String> {
    let login = app.ant_login.lock().unwrap_or_else(|e| e.into_inner()).take();
    login.ok_or("Click “Sign in” first.")?.finish(&code)
}

#[tauri::command]
fn cancel_claude_login(app: State<App>) {
    app.ant_login.lock().unwrap_or_else(|e| e.into_inner()).take();
}

// Jira and mail (inbox.rs)

#[tauri::command]
fn set_inbox_secret(handle: AppHandle, name: String, value: String) -> Cmd<()> {
    inbox::set_secret(&name, &value)?;
    inbox::check_soon(&handle);
    Ok(())
}

#[tauri::command]
fn check_inbox(handle: AppHandle) {
    inbox::check_soon(&handle);
}

#[tauri::command(async)]
fn outlook_sign_in(handle: AppHandle) -> Cmd<inbox::DeviceCode> {
    inbox::outlook_sign_in(&handle)
}

#[tauri::command]
fn accept_suggestion(handle: AppHandle, app: State<App>, id: i64) -> Cmd<i64> {
    let task = inbox::accept(&app, id)?;
    let _ = handle.emit("changed", ());
    Ok(task)
}

#[tauri::command]
fn dismiss_suggestion(handle: AppHandle, app: State<App>, id: i64) -> Cmd<()> {
    inbox::dismiss(&app, id)?;
    let _ = handle.emit("changed", ());
    Ok(())
}

#[tauri::command]
fn add_jira_issue(handle: AppHandle, app: State<App>, key: String) -> Cmd<i64> {
    let task = inbox::add_issue(&app, &key)?;
    let _ = handle.emit("changed", ());
    Ok(task)
}

/// Opens a web page in the default browser.
#[tauri::command]
fn open_link(url: String) -> Cmd<()> {
    if !url.starts_with("https://") {
        return Err("Only https links open".into());
    }
    std::process::Command::new("explorer.exe").arg(&url).spawn().map(|_| ()).map_err(err)
}

#[tauri::command]
fn set_api_key(key: String) -> Cmd<()> {
    let entry = key_entry()?;
    match key.trim() {
        "" => match entry.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(err(e)),
        },
        key => entry.set_password(key).map_err(err),
    }
}

#[tauri::command]
fn save_settings(handle: AppHandle, app: State<App>, settings: Settings) -> Cmd<()> {
    set_hotkeys(&handle, settings.hotkeys()?)?;
    for label in window::ALL {
        if let Some(window) = handle.get_webview_window(label) {
            window::set_capture_visible(&window, settings.show_in_capture).map_err(err)?;
        }
    }
    let db = app.db();
    db.set_setting("show_in_capture", if settings.show_in_capture { "1" } else { "0" }).map_err(err)?;
    db.set_setting("work_apps", &serde_json::to_string(&settings.work_apps).map_err(err)?).map_err(err)?;
    db.set_setting("evening_apps", &serde_json::to_string(&settings.evening_apps).map_err(err)?).map_err(err)?;
    db.set_setting("always_apps", &serde_json::to_string(&settings.always_apps).map_err(err)?).map_err(err)?;
    if settings.autostart != apps::autostart() {
        apps::set_autostart(settings.autostart)?;
    }
    db.set_setting("toggle_hotkey", &settings.toggle_hotkey).map_err(err)?;
    db.set_setting("quick_hotkey", &settings.quick_hotkey).map_err(err)?;
    db.set_setting("models_dir", settings.models_dir.trim()).map_err(err)?;
    db.set_setting("voice_hotkey", &settings.voice_hotkey).map_err(err)?;
    let report_time = settings.report_time.trim();
    if !report_time.is_empty() && chrono::NaiveTime::parse_from_str(report_time, "%H:%M").is_err() {
        return Err(format!("Report time must look like 18:30, not “{report_time}”"));
    }
    db.set_setting("report_time", report_time).map_err(err)?;
    let briefing_time = settings.briefing_time.trim();
    if !briefing_time.is_empty() && chrono::NaiveTime::parse_from_str(briefing_time, "%H:%M").is_err() {
        return Err(format!("Briefing time must look like 09:00, not “{briefing_time}”"));
    }
    db.set_setting("briefing_time", briefing_time).map_err(err)?;
    let shutdown_time = settings.shutdown_time.trim();
    if !shutdown_time.is_empty() && chrono::NaiveTime::parse_from_str(shutdown_time, "%H:%M").is_err() {
        return Err(format!("Shutdown time must look like 18:00, not “{shutdown_time}”"));
    }
    db.set_setting("shutdown_time", shutdown_time).map_err(err)?;
    db.set_setting("sound_cues", if settings.sound_cues { "1" } else { "0" }).map_err(err)?;
    cues::set_enabled(settings.sound_cues);
    db.set_setting("calendar_urls", settings.calendar_urls.trim()).map_err(err)?;
    for (key, value) in [
        ("jira_site", &settings.jira_site),
        ("jira_email", &settings.jira_email),
        ("gmail_address", &settings.gmail_address),
        ("outlook_address", &settings.outlook_address),
        ("outlook_client_id", &settings.outlook_client_id),
    ] {
        db.set_setting(key, value.trim()).map_err(err)?;
    }
    db.set_setting("mail_tasks", if settings.mail_tasks { "1" } else { "0" }).map_err(err)?;
    db.set_setting("chats_dir", settings.chats_dir.trim()).map_err(err)?;
    db.set_setting("chats_export_weekly", if settings.chats_export_weekly { "1" } else { "0" }).map_err(err)?;
    db.set_setting("tts_voice", &settings.tts_voice).map_err(err)?;
    db.set_setting("voice_effect", &settings.voice_effect.min(100).to_string()).map_err(err)?;
    let language = if ["uk", "en", "auto"].contains(&settings.voice_language.as_str()) { settings.voice_language.as_str() } else { "uk" };
    let language_changed = Settings::load(&db).voice_language != language;
    db.set_setting("voice_language", language).map_err(err)?;
    let voice_changed = {
        let old = Settings::load(&db);
        language_changed || old.voice != settings.voice || old.wake_word != settings.wake_word || old.mic_device != settings.mic_device.trim()
    };
    db.set_setting("voice", if settings.voice { "1" } else { "0" }).map_err(err)?;
    db.set_setting("wake_word", if settings.wake_word { "1" } else { "0" }).map_err(err)?;
    let old = Settings::load(&db);
    let (mic, cable) = (settings.mic_device.trim(), settings.cable_device.trim());
    db.set_setting("mic_device", mic).map_err(err)?;
    db.set_setting("cable_device", cable).map_err(err)?;
    drop(db);
    if old.mic_device != mic || old.cable_device != cable || !app.gate.status().on {
        app.gate.start(cable, mic);
    }
    tts::configure(models_dir(&app), &settings.tts_voice, settings.voice_effect);
    if voice_changed {
        // A new microphone or language needs a new worker.
        if old.mic_device != mic || language_changed {
            voice::stop(&handle);
        }
        let mut s = settings.clone();
        s.mic_device = mic.to_owned();
        apply_voice(&handle, &s);
    }
    let corner = settings.hud_corner.trim();
    if !["top-right", "top-left", "bottom-right", "bottom-left"].contains(&corner) {
        return Err(format!("No HUD corner named {corner}"));
    }
    {
        let db = app.db();
        db.set_setting("opacity", &settings.opacity.clamp(20, 100).to_string()).map_err(err)?;
        db.set_setting("hud_corner", corner).map_err(err)?;
        db.set_setting("hud_monitor", settings.hud_monitor.trim()).map_err(err)?;
    }
    window::place_hud(&handle);
    Ok(())
}

/// Replaces the registered hotkeys; if a new one is taken, the old ones stay.
fn set_hotkeys(handle: &AppHandle, new: Hotkeys) -> Cmd<()> {
    let state = handle.state::<App>();
    let mut current = state.hotkeys.lock().unwrap_or_else(|e| e.into_inner());
    if *current == Some(new) {
        return Ok(());
    }
    let shortcuts = handle.global_shortcut();
    let _ = shortcuts.unregister_all();
    let register = |k: &Hotkeys| -> Cmd<()> {
        for key in k.all() {
            shortcuts
                .register(key)
                .map_err(|_| format!("Another app already uses {key}"))?;
        }
        Ok(())
    };
    if let Err(e) = register(&new) {
        let _ = shortcuts.unregister_all();
        if let Some(old) = &*current {
            let _ = register(old);
        }
        return Err(e);
    }
    *current = Some(new);
    Ok(())
}

// Window

#[tauri::command]
fn deactivate(handle: AppHandle) {
    window::set_active(&handle, false, None);
}

/// Layout mode: the tasks and meeting windows can be moved and resized.
#[tauri::command]
fn set_layout(handle: AppHandle, on: bool) {
    window::set_layout(&handle, on);
}

/// The meeting page has subtitles or a pause phrase to show, or no longer has.
#[tauri::command]
fn meeting_window(handle: AppHandle, show: bool) {
    window::want_meeting(&handle, show);
}

#[tauri::command]
fn quit(handle: AppHandle) {
    handle.exit(0);
}

fn on_hotkey(handle: &AppHandle, pressed: &Shortcut, state: ShortcutState) {
    let app = handle.state::<App>();
    let keys = *app.hotkeys.lock().unwrap_or_else(|e| e.into_inner());
    // One key: in a meeting (its mode, or subtitles running) it pauses the call and translates; else the
    // assistant listens. The release ends what the press started, even if the mode changed meanwhile.
    if keys.is_some_and(|k| k.voice == *pressed) {
        let down = state == ShortcutState::Pressed;
        let as_pause = if down {
            let meeting = app.meeting.status().running || protocols::mode(&app).mode == "meeting";
            HELD_AS.store(if meeting { 2 } else { 1 }, Relaxed);
            meeting
        } else {
            HELD_AS.swap(0, Relaxed) == 2
        };
        return if as_pause { pause(handle, down) } else { voice::key(handle, down) };
    }
    if state != ShortcutState::Pressed {
        return;
    }
    match keys {
        Some(k) if k.quick == *pressed => window::set_active(handle, true, Some("quick")),
        Some(k) if k.toggle == *pressed => window::toggle(handle),
        _ => {}
    }
}

/// The window has no taskbar button: this is the visible way to open it and to quit.
fn create_tray(handle: &AppHandle) -> tauri::Result<()> {
    let open = MenuItem::with_id(handle, "open", "Open", true, None::<&str>)?;
    let quit = MenuItem::with_id(handle, "quit", "Quit", true, None::<&str>)?;
    let mut tray = TrayIconBuilder::with_id("main")
        .tooltip("Sidekick")
        .menu(&Menu::with_items(handle, &[&open, &quit])?)
        .show_menu_on_left_click(false)
        .on_menu_event(|handle, event| match event.id().as_ref() {
            "open" => window::set_active(handle, true, None),
            "quit" => handle.exit(0),
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = event {
                window::set_active(tray.app_handle(), true, None);
            }
        });
    if let Some(icon) = handle.default_window_icon() {
        tray = tray.icon(icon.clone());
    }
    tray.build(handle)?;
    Ok(())
}

fn data_dir(handle: &AppHandle) -> Result<PathBuf, Box<dyn std::error::Error>> {
    let dir = match std::env::var_os("SIDEKICK_DATA_DIR") {
        Some(dir) => PathBuf::from(dir),
        None => handle.path().app_data_dir()?,
    };
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

fn main() {
    // Claude Code's status line: a short process that only passes the limits on.
    if std::env::args().any(|a| a == limits::FLAG) {
        limits::statusline();
        return;
    }
    if !std::env::args().any(|a| a == guard::APP_FLAG) && guard::run() {
        return;
    }
    guard::log_panics();
    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|handle, _, _| {
            window::set_active(handle, true, None);
        }))
        .plugin(
            tauri_plugin_global_shortcut::Builder::new()
                .with_handler(|handle, shortcut, event| on_hotkey(handle, shortcut, event.state()))
                .build(),
        )
        .invoke_handler(tauri::generate_handler![
            snapshot, plan_seen, add_project, archive_project, add_task, update_task, move_task, set_done,
            set_started, reorder_tasks, delete_task, open_apps, start_work, finish_work, clipboard_draft, copy_text, report, assign_folder, folder_links, forget_folder, generate_report, ai_task, save_task_memo, ask_assistant, new_conversation, stop_speaking, answer_assistant, test_voice, add_note, delete_note, delete_library_item, cancel_reminder, chats_status, request_chats_export, calendar_day, calendar_week, connect_claude_limits, disconnect_claude_limits, update_work_items, deck_status, set_mode, run_protocol, stop_all, set_inbox_secret, check_inbox, outlook_sign_in, accept_suggestion, dismiss_suggestion, add_jira_issue, open_link,
            claude_auth_source, start_claude_login, finish_claude_login, cancel_claude_login, set_api_key, save_settings, start_meeting, stop_meeting, audio_devices, deactivate, set_layout, meeting_window, quit
        ])
        .setup(|app| {
            let handle = app.handle();
            let data_dir = data_dir(handle)?;
            let db = Db::open(&data_dir.join("sidekick.db"))?;
            // Meetings a crash left open.
            db.end_meeting(None, &Local::now().format("%Y-%m-%d %H:%M:%S").to_string())?;
            let settings = Settings::load(&db);
            app.manage(App {
                db: Mutex::new(db),
                hotkeys: Mutex::new(None),
                window: Default::default(),
                meeting: Default::default(),
                gate: Default::default(),
                data_dir,
                ant_login: Mutex::new(None),
                assistant: Default::default(),
                voice: Default::default(),
            });
            // The call's microphone goes through the gate from the start, meeting or not.
            let gate = handle.state::<App>().gate.start(&settings.cable_device, &settings.mic_device);
            eprintln!("gate: {}", gate.note);
            let hotkeys = settings.hotkeys().and_then(|k| set_hotkeys(handle, k));
            if let Err(e) = &hotkeys {
                eprintln!("{e}");
            }
            // Without a hotkey the window could never be activated: it opens, and its page on the settings
            // to pick another one. Otherwise on the start screen, but not after a crash: that may be mid-call.
            let open = hotkeys.is_err() || !std::env::args().any(|a| a == guard::RESTART_FLAG);
            if open {
                window::open_at_launch(handle);
            }
            window::create(handle)?;
            create_tray(handle)?;
            // The tray and the taskbar show the core in the mode's colour.
            icon::apply(handle, &protocols::mode(&handle.state::<App>()).mode);
            // Off the start: schtasks takes a moment.
            std::thread::spawn(apps::move_autostart);
            tts::configure(models_dir(&handle.state::<App>()), &settings.tts_voice, settings.voice_effect);
            // The Core on the deck pulses with the words of a reply.
            let speech = handle.clone();
            tts::on_speech(move |at, beats| {
                let _ = speech.emit("speech", serde_json::json!({ "at": at, "beats": beats }));
            });
            cues::set_enabled(settings.sound_cues);
            jobs::start(handle.clone());
            inbox::start(handle.clone());
            alerts::start(handle.clone());
            // The speech model loads for several seconds: after the window is up.
            let voice_handle = handle.clone();
            std::thread::spawn(move || apply_voice(&voice_handle, &settings));
            if open {
                window::set_active(handle, true, None);
            }
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("run Sidekick");
}
