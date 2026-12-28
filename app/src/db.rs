//! Local storage: projects, tasks by day, report rows, settings. Days are `YYYY-MM-DD`, local time.

use std::path::Path;

use chrono::{Datelike, Days, NaiveDate, Weekday};
use rusqlite::{params, Connection, OptionalExtension, Row};
use serde::Serialize;

pub type Res<T> = rusqlite::Result<T>;

const SCHEMA: &str = "
PRAGMA journal_mode = WAL;
PRAGMA synchronous = NORMAL;
PRAGMA foreign_keys = ON;
CREATE TABLE IF NOT EXISTS projects (
    id INTEGER PRIMARY KEY,
    client TEXT NOT NULL,
    name TEXT NOT NULL DEFAULT '',
    archived INTEGER NOT NULL DEFAULT 0,
    last_used INTEGER NOT NULL DEFAULT 0,
    UNIQUE (client, name)
);
CREATE TABLE IF NOT EXISTS tasks (
    id INTEGER PRIMARY KEY,
    title TEXT NOT NULL,
    body TEXT NOT NULL DEFAULT '',
    project_id INTEGER REFERENCES projects (id),
    day TEXT,                -- NULL: later, no day yet
    carried_from TEXT,       -- first day it was planned for, once carried over
    started_on TEXT,
    done_on TEXT,
    position INTEGER         -- order within the day; NULL (older rows): the id stands in
);
CREATE INDEX IF NOT EXISTS tasks_day ON tasks (day);
CREATE TABLE IF NOT EXISTS report_rows (
    day TEXT NOT NULL,
    project_id INTEGER NOT NULL,   -- 0: tasks without a project
    minutes INTEGER NOT NULL DEFAULT 0,
    memo TEXT NOT NULL DEFAULT '',
    PRIMARY KEY (day, project_id)
);
CREATE TABLE IF NOT EXISTS settings (key TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS assistant_log (
    id INTEGER PRIMARY KEY,
    at TEXT NOT NULL,              -- local time, YYYY-MM-DD HH:MM:SS
    kind TEXT NOT NULL,            -- request, tool, reply
    text TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS notes (
    id INTEGER PRIMARY KEY,
    created TEXT NOT NULL,         -- local time, YYYY-MM-DD HH:MM
    title TEXT NOT NULL,
    body TEXT NOT NULL DEFAULT '',
    project_id INTEGER REFERENCES projects(id)
);
CREATE TABLE IF NOT EXISTS reminders (
    id INTEGER PRIMARY KEY,
    due TEXT NOT NULL,             -- local time, YYYY-MM-DD HH:MM
    text TEXT NOT NULL,
    repeat TEXT NOT NULL DEFAULT '', -- '', daily, weekdays, weekly, monthly
    done INTEGER NOT NULL DEFAULT 0
);
DROP TABLE IF EXISTS ticket_memos;
CREATE TABLE IF NOT EXISTS task_memos (
    day TEXT NOT NULL,
    task_id INTEGER NOT NULL,
    memo TEXT NOT NULL DEFAULT '',     -- what was done on the task that day, for the client
    PRIMARY KEY (day, task_id)
);
CREATE TABLE IF NOT EXISTS meetings (
    id INTEGER PRIMARY KEY,
    started_at TEXT NOT NULL,      -- local time, YYYY-MM-DD HH:MM:SS
    ended_at TEXT                  -- NULL while it runs (or if the app crashed)
);
CREATE TABLE IF NOT EXISTS meeting_lines (
    id INTEGER PRIMARY KEY,
    meeting_id INTEGER NOT NULL REFERENCES meetings (id),
    at_ms INTEGER NOT NULL,        -- since the meeting started
    speaker TEXT NOT NULL,         -- 'them' (call audio) or 'me' (pause mode); no names
    original TEXT NOT NULL,
    translation TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS meeting_lines_meeting ON meeting_lines (meeting_id, at_ms);
CREATE TABLE IF NOT EXISTS folders (
    path TEXT PRIMARY KEY,         -- work in it and its subfolders goes to the project
    project_id INTEGER             -- NULL: not client work, left out of the report
);
CREATE TABLE IF NOT EXISTS mail (  -- unread mail from Gmail and Outlook (inbox.rs)
    id INTEGER PRIMARY KEY,
    account TEXT NOT NULL,         -- gmail, outlook
    message_id TEXT NOT NULL,
    sender TEXT NOT NULL DEFAULT '',
    subject TEXT NOT NULL DEFAULT '',
    snippet TEXT NOT NULL DEFAULT '',
    at TEXT NOT NULL,              -- when it was sent, RFC 3339
    state TEXT NOT NULL DEFAULT 'new', -- new (Claude has not read it), mail (not a task), suggested, added, dismissed
    task_title TEXT NOT NULL DEFAULT '',
    task_body TEXT NOT NULL DEFAULT '',
    project_id INTEGER,
    UNIQUE (account, message_id)
);
CREATE TABLE IF NOT EXISTS library (  -- useful things the user keeps: repos, articles, videos, tools (library.rs)
    id INTEGER PRIMARY KEY,
    url TEXT NOT NULL UNIQUE,
    title TEXT NOT NULL,
    summary TEXT NOT NULL DEFAULT '',  -- what it is and what it is good for
    kind TEXT NOT NULL DEFAULT 'other', -- repo, tool, article, video, post, other
    category TEXT NOT NULL DEFAULT '',
    tags TEXT NOT NULL DEFAULT '',     -- lowercase, comma separated
    source TEXT NOT NULL DEFAULT '',   -- where it was found: a channel, an article
    meta TEXT NOT NULL DEFAULT '',     -- such as stars and language of a repo
    added TEXT NOT NULL                -- YYYY-MM-DD HH:MM
);
";

#[derive(Serialize, Debug, Clone, PartialEq)]
pub struct Project {
    pub id: i64,
    pub client: String,
    pub name: String,
}

impl Project {
    pub fn label(&self) -> String {
        if self.name.is_empty() {
            self.client.clone()
        } else {
            format!("{} · {}", self.client, self.name)
        }
    }
}

#[derive(Serialize, Debug, Clone)]
pub struct Task {
    pub id: i64,
    pub title: String,
    pub body: String,
    pub project_id: Option<i64>,
    pub day: Option<String>,
    pub carried_from: Option<String>,
    pub started: bool,
    pub done: bool,
}

/// A message from the mail, and the task Claude suggested from it.
#[derive(Serialize, Debug, Clone)]
pub struct Mail {
    pub id: i64,
    pub account: String,
    pub message_id: String,
    pub sender: String,
    pub subject: String,
    pub snippet: String,
    pub at: String,
    pub state: String,
    pub task_title: String,
    pub task_body: String,
    pub project_id: Option<i64>,
    /// Where to open it: the message in Gmail, the inbox in Outlook.
    pub url: String,
}

const MAIL_COLUMNS: &str = "id, account, message_id, sender, subject, snippet, at, state, task_title, task_body, project_id";

fn mail_row(r: &rusqlite::Row) -> rusqlite::Result<Mail> {
    let account: String = r.get(1)?;
    let message_id: String = r.get(2)?;
    let url = match account.as_str() {
        "gmail" => format!("https://mail.google.com/mail/u/0/#search/rfc822msgid%3A{}", urlish(&message_id)),
        _ => "https://outlook.live.com/mail/0/inbox".to_owned(),
    };
    Ok(Mail {
        id: r.get(0)?, account, message_id, sender: r.get(3)?, subject: r.get(4)?, snippet: r.get(5)?, at: r.get(6)?,
        state: r.get(7)?, task_title: r.get(8)?, task_body: r.get(9)?, project_id: r.get(10)?, url,
    })
}

/// Percent-encodes what a URL fragment cannot hold.
fn urlish(text: &str) -> String {
    text.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// An entry of the library (library.rs).
#[derive(Serialize, Debug, Clone, Default, PartialEq)]
pub struct LibraryItem {
    pub id: i64,
    pub url: String,
    pub title: String,
    pub summary: String,
    pub kind: String,
    pub category: String,
    pub tags: Vec<String>,
    pub source: String,
    pub meta: String,
    pub added: String,
}

#[derive(Serialize, Debug, Clone)]
pub struct Note {
    pub id: i64,
    pub created: String,
    pub title: String,
    pub body: String,
    pub project_id: Option<i64>,
}

#[derive(Serialize, Debug, Clone)]
pub struct Reminder {
    pub id: i64,
    /// Local time, YYYY-MM-DD HH:MM.
    pub due: String,
    pub text: String,
    /// '', daily, weekdays, weekly, monthly.
    pub repeat: String,
}

#[derive(Serialize, Debug)]
pub struct DayTab {
    /// None: the "later" tab.
    pub day: Option<String>,
    pub open: i64,
}

#[derive(Serialize, Debug, Clone, PartialEq)]
pub struct Line {
    pub at_ms: i64,
    pub speaker: String,
    pub original: String,
    pub translation: String,
}

#[derive(Serialize, Debug, Clone)]
pub struct ReportRow {
    pub project_id: i64,
    pub label: String,
    pub tasks: Vec<Task>,
    /// Claude Code requests and commits in the project's folders.
    pub work: Vec<crate::work::Folder>,
}

pub fn iso(day: NaiveDate) -> String {
    day.format("%Y-%m-%d").to_string()
}

/// Today and the next three working days.
pub fn day_strip(today: NaiveDate) -> Vec<NaiveDate> {
    let mut days = vec![today];
    let mut d = today;
    while days.len() < 4 {
        d = d + Days::new(1);
        if !matches!(d.weekday(), Weekday::Sat | Weekday::Sun) {
            days.push(d);
        }
    }
    days
}

/// First non-empty line becomes the title, the rest the text.
pub fn draft_from_text(text: &str) -> (String, String) {
    let text = text.trim().replace("\r\n", "\n");
    match text.split_once('\n') {
        Some((title, body)) => (title.trim().to_owned(), body.trim().to_owned()),
        None => (text, String::new()),
    }
}

pub struct Db(Connection);

impl Db {
    pub fn open(path: &Path) -> Res<Db> {
        Db::init(Connection::open(path)?)
    }

    fn init(c: Connection) -> Res<Db> {
        c.execute_batch(SCHEMA)?;
        // Databases from before task ordering.
        if !c.prepare("SELECT 1 FROM pragma_table_info('tasks') WHERE name = 'position'")?.exists([])? {
            c.execute("ALTER TABLE tasks ADD COLUMN position INTEGER", [])?;
        }
        Ok(Db(c))
    }

    // Projects

    /// Most recently used first.
    pub fn projects(&self) -> Res<Vec<Project>> {
        let mut q = self.0.prepare(
            "SELECT id, client, name FROM projects WHERE archived = 0 ORDER BY last_used DESC, client, name",
        )?;
        let rows = q.query_map([], project)?.collect();
        rows
    }

    /// Returns the existing project (un-archived) when it is already there.
    pub fn add_project(&self, client: &str, name: &str) -> Res<i64> {
        self.0.query_row(
            "INSERT INTO projects (client, name) VALUES (?1, ?2)
             ON CONFLICT (client, name) DO UPDATE SET archived = 0 RETURNING id",
            params![client.trim(), name.trim()],
            |r| r.get(0),
        )
    }

    pub fn archive_project(&self, id: i64) -> Res<()> {
        self.0.execute("UPDATE projects SET archived = 1 WHERE id = ?1", [id])?;
        Ok(())
    }

    fn touch_project(&self, id: Option<i64>) -> Res<()> {
        self.0.execute(
            "UPDATE projects SET last_used = (SELECT MAX(last_used) + 1 FROM projects) WHERE id = ?1",
            [id],
        )?;
        Ok(())
    }

    // Tasks

    pub fn add_task(&self, title: &str, body: &str, project: Option<i64>, day: Option<&str>) -> Res<i64> {
        self.0.execute(
            // Last in the day's list.
            "INSERT INTO tasks (title, body, project_id, day, position)
             VALUES (?1, ?2, ?3, ?4, (SELECT COALESCE(MAX(COALESCE(position, id)), 0) + 1 FROM tasks WHERE day IS ?4))",
            params![title.trim(), body.trim(), project, day],
        )?;
        let id = self.0.last_insert_rowid();
        self.touch_project(project)?;
        Ok(id)
    }

    pub fn update_task(&self, id: i64, title: &str, body: &str, project: Option<i64>) -> Res<()> {
        self.0.execute(
            "UPDATE tasks SET title = ?2, body = ?3, project_id = ?4 WHERE id = ?1",
            params![id, title.trim(), body.trim(), project],
        )?;
        Ok(())
    }

    /// Moving by hand is a new plan, so the "carried over" note goes away.
    pub fn move_task(&self, id: i64, day: Option<&str>) -> Res<()> {
        self.0.execute(
            // Last in the new day's list.
            "UPDATE tasks SET day = ?2, carried_from = NULL,
                 position = (SELECT COALESCE(MAX(COALESCE(position, id)), 0) + 1 FROM tasks WHERE day IS ?2)
             WHERE id = ?1",
            params![id, day],
        )?;
        Ok(())
    }

    /// Closing a task also files it under today: that is the day it counts for.
    pub fn set_done(&self, id: i64, done: bool, today: &str) -> Res<()> {
        self.0.execute(
            "UPDATE tasks SET done_on = CASE WHEN ?2 THEN ?3 END, day = CASE WHEN ?2 THEN ?3 ELSE day END
             WHERE id = ?1",
            params![id, done, today],
        )?;
        Ok(())
    }

    pub fn set_started(&self, id: i64, started: bool, today: &str) -> Res<()> {
        self.0.execute(
            "UPDATE tasks SET started_on = CASE WHEN ?2 THEN ?3 END WHERE id = ?1",
            params![id, started, today],
        )?;
        Ok(())
    }

    /// A task's title, or None when there is no such task.
    pub fn task_title(&self, id: i64) -> Res<Option<String>> {
        use rusqlite::OptionalExtension;
        self.0.query_row("SELECT title FROM tasks WHERE id = ?1", [id], |r| r.get(0)).optional()
    }

    pub fn delete_task(&self, id: i64) -> Res<()> {
        self.0.execute("DELETE FROM tasks WHERE id = ?1", [id])?;
        Ok(())
    }

    /// Unfinished tasks from past days move to today. Returns how many moved.
    pub fn carry_over(&self, today: &str) -> Res<usize> {
        self.0.execute(
            "UPDATE tasks SET carried_from = COALESCE(carried_from, day), day = ?1
             WHERE day < ?1 AND done_on IS NULL",
            [today],
        )
    }

    /// None: tasks for later.
    /// Tasks on any day whose title or text contains `text` (a ticket key), case and all.
    pub fn tasks_naming(&self, text: &str) -> Res<Vec<Task>> {
        let mut q = self.0.prepare(
            "SELECT id, title, body, project_id, day, carried_from, started_on IS NOT NULL, done_on IS NOT NULL
             FROM tasks WHERE instr(title, ?1) > 0 OR instr(body, ?1) > 0 ORDER BY id",
        )?;
        let rows = q.query_map([text], task)?.collect();
        rows
    }

    pub fn tasks(&self, day: Option<&str>) -> Res<Vec<Task>> {
        let mut q = self.0.prepare(
            "SELECT id, title, body, project_id, day, carried_from, started_on IS NOT NULL, done_on IS NOT NULL
             FROM tasks WHERE day IS ?1 ORDER BY done_on IS NOT NULL, COALESCE(position, id), id",
        )?;
        let rows = q.query_map([day], task)?.collect();
        rows
    }

    /// The day's tasks in the order the user dragged them into.
    pub fn reorder_tasks(&mut self, ids: &[i64]) -> Res<()> {
        let tx = self.0.transaction()?;
        for (position, id) in ids.iter().enumerate() {
            tx.execute("UPDATE tasks SET position = ?2 WHERE id = ?1", params![id, position as i64])?;
        }
        tx.commit()
    }

    pub fn day_tabs(&self, today: NaiveDate) -> Res<Vec<DayTab>> {
        let mut days: Vec<Option<String>> = day_strip(today).into_iter().map(|d| Some(iso(d))).collect();
        days.push(None);
        days.into_iter()
            .map(|day| {
                let open = self.0.query_row(
                    "SELECT COUNT(*) FROM tasks WHERE day IS ?1 AND done_on IS NULL",
                    [&day],
                    |r| r.get(0),
                )?;
                Ok(DayTab { day, open })
            })
            .collect()
    }

    // Report

    /// One row per project with tasks closed or worked on that day.
    pub fn report(&self, day: &str, today: &str) -> Res<Vec<ReportRow>> {
        let mut q = self.0.prepare(
            "SELECT id, title, body, project_id, day, carried_from, started_on IS NOT NULL, done_on IS NOT NULL
             FROM tasks
             WHERE done_on = ?1 OR started_on = ?1
                OR (?1 = ?2 AND started_on IS NOT NULL AND done_on IS NULL)
             ORDER BY project_id, done_on IS NULL, id",
        )?;
        let tasks: Vec<Task> = q.query_map([day, today], task)?.collect::<Res<_>>()?;
        let mut rows: Vec<ReportRow> = vec![];
        for t in tasks {
            let project_id = t.project_id.unwrap_or(0);
            if rows.last().map(|r| r.project_id) != Some(project_id) {
                rows.push(self.report_row(project_id)?);
            }
            rows.last_mut().unwrap().tasks.push(t);
        }
        Ok(rows)
    }

    /// Folder -> project, None for folders left out of the report.
    pub fn folders(&self) -> Res<Vec<(String, Option<i64>)>> {
        let mut q = self.0.prepare("SELECT path, project_id FROM folders")?;
        let rows = q.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect();
        rows
    }

    pub fn set_folder(&self, path: &str, project_id: Option<i64>) -> Res<()> {
        self.0.execute(
            "INSERT INTO folders (path, project_id) VALUES (?1, ?2)
             ON CONFLICT (path) DO UPDATE SET project_id = excluded.project_id",
            params![path, project_id],
        )?;
        Ok(())
    }

    /// Drops the link: the report asks about the folder again.
    pub fn forget_folder(&self, path: &str) -> Res<()> {
        self.0.execute("DELETE FROM folders WHERE path = ?1", [path])?;
        Ok(())
    }

    /// The report row of a project, without its tasks or work.
    pub fn report_row(&self, project_id: i64) -> Res<ReportRow> {
        let label = self
            .0
            .query_row("SELECT id, client, name FROM projects WHERE id = ?1", [project_id], project)
            .optional()?
            .map_or("No project".to_owned(), |p| p.label());
        Ok(ReportRow { project_id, label, tasks: vec![], work: vec![] })
    }

    /// Task id -> the client summary saved for it on `day`.
    pub fn task_memos(&self, day: &str) -> Res<std::collections::HashMap<i64, String>> {
        let mut q = self.0.prepare("SELECT task_id, memo FROM task_memos WHERE day = ?1")?;
        let rows = q.query_map([day], |r| Ok((r.get(0)?, r.get(1)?)))?.collect();
        rows
    }

    pub fn save_task_memo(&self, day: &str, task_id: i64, memo: &str) -> Res<()> {
        self.0.execute(
            "INSERT INTO task_memos (day, task_id, memo) VALUES (?1, ?2, ?3)
             ON CONFLICT (day, task_id) DO UPDATE SET memo = excluded.memo",
            params![day, task_id, memo],
        )?;
        Ok(())
    }

    // Settings

    pub fn add_note(&self, title: &str, body: &str, project: Option<i64>) -> Res<i64> {
        let created = chrono::Local::now().format("%Y-%m-%d %H:%M").to_string();
        self.0.execute(
            "INSERT INTO notes (created, title, body, project_id) VALUES (?1, ?2, ?3, ?4)",
            params![created, title, body, project],
        )?;
        Ok(self.0.last_insert_rowid())
    }

    /// Newest first. `query`: words that must all appear in the title or the text; empty for all.
    pub fn notes(&self, query: &str, limit: i64) -> Res<Vec<Note>> {
        let words: Vec<String> = query.split_whitespace().map(|w| format!("%{}%", w.to_lowercase())).collect();
        let mut sql = "SELECT id, created, title, body, project_id FROM notes WHERE 1".to_owned();
        for i in 0..words.len() {
            sql += &format!(" AND lower(title || ' ' || body) LIKE ?{}", i + 1);
        }
        sql += &format!(" ORDER BY id DESC LIMIT {limit}");
        let mut st = self.0.prepare(&sql)?;
        let rows = st.query_map(rusqlite::params_from_iter(words.iter()), |r| {
            Ok(Note { id: r.get(0)?, created: r.get(1)?, title: r.get(2)?, body: r.get(3)?, project_id: r.get(4)? })
        })?;
        rows.collect()
    }

    // Mail

    /// Keeps a message unless it is there already; true when it was new.
    pub fn add_mail(&self, account: &str, m: &crate::inbox::Fetched) -> Res<bool> {
        Ok(self.0.execute(
            "INSERT OR IGNORE INTO mail (account, message_id, sender, subject, snippet, at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![account, m.message_id, m.sender, m.subject, m.text, m.at],
        )? > 0)
    }

    fn mail_where(&self, filter: &str, limit: i64) -> Res<Vec<Mail>> {
        let mut st = self.0.prepare(&format!("SELECT {MAIL_COLUMNS} FROM mail WHERE {filter} ORDER BY at DESC LIMIT {limit}"))?;
        let rows = st.query_map([], mail_row)?;
        rows.collect()
    }

    /// Mail Claude has not read yet, oldest first.
    pub fn unclassified_mail(&self, limit: i64) -> Res<Vec<Mail>> {
        let mut st = self.0.prepare(&format!("SELECT {MAIL_COLUMNS} FROM mail WHERE state = 'new' ORDER BY at LIMIT {limit}"))?;
        let rows = st.query_map([], mail_row)?;
        rows.collect()
    }

    pub fn suggestions(&self) -> Res<Vec<Mail>> {
        self.mail_where("state = 'suggested'", 50)
    }

    pub fn recent_mail(&self, limit: i64) -> Res<Vec<Mail>> {
        self.mail_where("1", limit)
    }

    pub fn mail(&self, id: i64) -> Res<Option<Mail>> {
        let mut st = self.0.prepare(&format!("SELECT {MAIL_COLUMNS} FROM mail WHERE id = ?1"))?;
        let mut rows = st.query_map([id], mail_row)?;
        rows.next().transpose()
    }

    pub fn set_mail_verdict(&self, id: i64, state: &str, title: &str, body: &str, project: Option<i64>) -> Res<()> {
        self.0.execute(
            "UPDATE mail SET state = ?2, task_title = ?3, task_body = ?4, project_id = ?5 WHERE id = ?1",
            params![id, state, title, body, project],
        )?;
        Ok(())
    }

    pub fn set_mail_state(&self, id: i64, state: &str) -> Res<()> {
        self.0.execute("UPDATE mail SET state = ?2 WHERE id = ?1", params![id, state])?;
        Ok(())
    }

    /// Mail older than a month is forgotten: the mailbox keeps it.
    pub fn prune_mail(&self) -> Res<()> {
        let cutoff = (chrono::Local::now() - chrono::Duration::days(30)).to_rfc3339();
        self.0.execute("DELETE FROM mail WHERE at < ?1 AND state != 'suggested'", [cutoff])?;
        Ok(())
    }

    // Library

    /// Keeps an entry; one already kept under the same link is updated instead. The id, and whether it was new.
    pub fn save_library(&self, it: &LibraryItem) -> Res<(i64, bool)> {
        let existing: Option<i64> = self.0.query_row("SELECT id FROM library WHERE url = ?1", [&it.url], |r| r.get(0)).optional()?;
        let added = chrono::Local::now().format("%Y-%m-%d %H:%M").to_string();
        self.0.execute(
            "INSERT INTO library (url, title, summary, kind, category, tags, source, meta, added)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
             ON CONFLICT (url) DO UPDATE SET title = excluded.title, summary = excluded.summary, kind = excluded.kind,
               category = excluded.category, tags = excluded.tags,
               source = CASE excluded.source WHEN '' THEN source ELSE excluded.source END,
               meta = CASE excluded.meta WHEN '' THEN meta ELSE excluded.meta END",
            params![it.url, it.title, it.summary, it.kind, it.category, it.tags.join(","), it.source, it.meta, added],
        )?;
        let id = self.0.query_row("SELECT id FROM library WHERE url = ?1", [&it.url], |r| r.get(0))?;
        Ok((id, existing.is_none()))
    }

    /// Newest first.
    pub fn library(&self) -> Res<Vec<LibraryItem>> {
        let mut st = self.0.prepare(
            "SELECT id, url, title, summary, kind, category, tags, source, meta, added FROM library ORDER BY id DESC")?;
        let rows = st.query_map([], |r| {
            let tags: String = r.get(6)?;
            Ok(LibraryItem {
                id: r.get(0)?, url: r.get(1)?, title: r.get(2)?, summary: r.get(3)?, kind: r.get(4)?, category: r.get(5)?,
                tags: tags.split(',').filter(|t| !t.is_empty()).map(str::to_owned).collect(),
                source: r.get(7)?, meta: r.get(8)?, added: r.get(9)?,
            })
        })?;
        rows.collect()
    }

    pub fn library_item(&self, id: i64) -> Res<Option<LibraryItem>> {
        Ok(self.library()?.into_iter().find(|i| i.id == id))
    }

    pub fn update_library(&self, it: &LibraryItem) -> Res<bool> {
        Ok(self.0.execute(
            "UPDATE library SET title = ?2, summary = ?3, kind = ?4, category = ?5, tags = ?6 WHERE id = ?1",
            params![it.id, it.title, it.summary, it.kind, it.category, it.tags.join(",")],
        )? > 0)
    }

    pub fn delete_library(&self, id: i64) -> Res<bool> {
        Ok(self.0.execute("DELETE FROM library WHERE id = ?1", [id])? > 0)
    }

    pub fn delete_note(&self, id: i64) -> Res<bool> {
        Ok(self.0.execute("DELETE FROM notes WHERE id = ?1", [id])? > 0)
    }

    pub fn add_reminder(&self, due: &str, text: &str, repeat: &str) -> Res<i64> {
        self.0.execute("INSERT INTO reminders (due, text, repeat) VALUES (?1, ?2, ?3)", params![due, text, repeat])?;
        Ok(self.0.last_insert_rowid())
    }

    /// Reminders still to come, soonest first.
    pub fn reminders(&self) -> Res<Vec<Reminder>> {
        let mut st = self.0.prepare("SELECT id, due, text, repeat FROM reminders WHERE done = 0 ORDER BY due, id")?;
        let rows = st.query_map([], |r| Ok(Reminder { id: r.get(0)?, due: r.get(1)?, text: r.get(2)?, repeat: r.get(3)? }))?;
        rows.collect()
    }

    pub fn cancel_reminder(&self, id: i64) -> Res<bool> {
        Ok(self.0.execute("UPDATE reminders SET done = 1 WHERE id = ?1 AND done = 0", [id])? > 0)
    }

    /// After a reminder went off: the next time for a repeating one, else done.
    pub fn reminder_fired(&self, id: i64, next: Option<&str>) -> Res<()> {
        match next {
            Some(due) => self.0.execute("UPDATE reminders SET due = ?2 WHERE id = ?1", params![id, due])?,
            None => self.0.execute("UPDATE reminders SET done = 1 WHERE id = ?1", [id])?,
        };
        Ok(())
    }

    /// What the assistant was asked, which tools it ran and what it answered.
    pub fn log_assistant(&self, kind: &str, text: &str) -> Res<()> {
        let at = chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string();
        self.0.execute("INSERT INTO assistant_log (at, kind, text) VALUES (?1, ?2, ?3)", params![at, kind, text])?;
        Ok(())
    }

    pub fn setting(&self, key: &str) -> Res<Option<String>> {
        self.0
            .query_row("SELECT value FROM settings WHERE key = ?1", [key], |r| r.get(0))
            .optional()
    }

    pub fn set_setting(&self, key: &str, value: &str) -> Res<()> {
        self.0.execute(
            "INSERT INTO settings VALUES (?1, ?2) ON CONFLICT (key) DO UPDATE SET value = excluded.value",
            [key, value],
        )?;
        Ok(())
    }

    // Meetings

    pub fn start_meeting(&self, now: &str) -> Res<i64> {
        self.0.execute("INSERT INTO meetings (started_at) VALUES (?1)", [now])?;
        Ok(self.0.last_insert_rowid())
    }

    /// With `id` None, closes every meeting left open, e.g. by a crash.
    pub fn end_meeting(&self, id: Option<i64>, now: &str) -> Res<()> {
        self.0.execute(
            "UPDATE meetings SET ended_at = ?2 WHERE ended_at IS NULL AND (?1 IS NULL OR id = ?1)",
            params![id, now],
        )?;
        Ok(())
    }

    pub fn add_line(&self, meeting: i64, line: &Line) -> Res<()> {
        self.0.execute(
            "INSERT INTO meeting_lines (meeting_id, at_ms, speaker, original, translation) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![meeting, line.at_ms, line.speaker, line.original, line.translation],
        )?;
        Ok(())
    }

    /// The last `limit` lines, oldest first.
    pub fn lines(&self, meeting: i64, limit: i64) -> Res<Vec<Line>> {
        let mut q = self.0.prepare(
            "SELECT at_ms, speaker, original, translation FROM
               (SELECT * FROM meeting_lines WHERE meeting_id = ?1 ORDER BY at_ms DESC, id DESC LIMIT ?2)
             ORDER BY at_ms, id",
        )?;
        let rows = q
            .query_map(params![meeting, limit], |r| {
                Ok(Line { at_ms: r.get(0)?, speaker: r.get(1)?, original: r.get(2)?, translation: r.get(3)? })
            })?
            .collect();
        rows
    }
}

fn project(r: &Row) -> Res<Project> {
    Ok(Project { id: r.get(0)?, client: r.get(1)?, name: r.get(2)? })
}

fn task(r: &Row) -> Res<Task> {
    Ok(Task {
        id: r.get(0)?,
        title: r.get(1)?,
        body: r.get(2)?,
        project_id: r.get(3)?,
        day: r.get(4)?,
        carried_from: r.get(5)?,
        started: r.get(6)?,
        done: r.get(7)?,
    })
}

#[cfg(test)]
mod note_tests {
    use super::*;

    #[test]
    fn notes_are_found_by_every_word_and_reminders_repeat() {
        let db = Db::open(Path::new(":memory:")).unwrap();
        db.add_note("Toyber payments", "Stripe keys are in 1Password", None).unwrap();
        db.add_note("Groceries", "milk", None).unwrap();
        assert_eq!(db.notes("stripe toyber", 10).unwrap().len(), 1);
        assert_eq!(db.notes("", 10).unwrap()[0].title, "Groceries");
        let id = db.add_reminder("2026-12-22 15:00", "Call Frank", "daily").unwrap();
        db.reminder_fired(id, Some("2026-12-23 15:00")).unwrap();
        assert_eq!(db.reminders().unwrap()[0].due, "2026-12-23 15:00");
        assert!(db.cancel_reminder(id).unwrap());
        assert!(db.reminders().unwrap().is_empty());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MON: &str = "2026-11-23";
    const TUE: &str = "2026-11-24";
    const WED: &str = "2026-11-25";

    fn db() -> Db {
        Db::init(Connection::open_in_memory().unwrap()).unwrap()
    }

    fn titles(tasks: &[Task]) -> Vec<&str> {
        tasks.iter().map(|t| t.title.as_str()).collect()
    }

    #[test]
    fn unfinished_tasks_carry_over_and_keep_the_first_day() {
        let db = db();
        db.add_task("open", "", None, Some(MON)).unwrap();
        let done = db.add_task("done", "", None, Some(MON)).unwrap();
        db.add_task("later", "", None, None).unwrap();
        db.add_task("future", "", None, Some(WED)).unwrap();
        db.set_done(done, true, MON).unwrap();

        assert_eq!(db.carry_over(TUE).unwrap(), 1);
        assert_eq!(db.carry_over(WED).unwrap(), 1);
        assert_eq!(db.carry_over(WED).unwrap(), 0);
        let wed = db.tasks(Some(WED)).unwrap();
        assert_eq!(titles(&wed), ["open", "future"]);
        assert_eq!(wed[0].carried_from.as_deref(), Some(MON));
        assert_eq!(titles(&db.tasks(Some(MON)).unwrap()), ["done"]);
        assert_eq!(titles(&db.tasks(None).unwrap()), ["later"]);
    }

    #[test]
    fn moving_by_hand_clears_the_carried_note() {
        let db = db();
        let id = db.add_task("t", "", None, Some(MON)).unwrap();
        db.carry_over(TUE).unwrap();
        db.move_task(id, Some(WED)).unwrap();
        assert_eq!(db.tasks(Some(WED)).unwrap()[0].carried_from, None);
        db.move_task(id, None).unwrap();
        assert_eq!(titles(&db.tasks(None).unwrap()), ["t"]);
    }

    #[test]
    fn a_task_closed_early_is_filed_under_the_day_it_was_closed() {
        let db = db();
        let id = db.add_task("t", "", None, Some(WED)).unwrap();
        db.set_done(id, true, MON).unwrap();
        assert_eq!(titles(&db.tasks(Some(MON)).unwrap()), ["t"]);
        db.set_done(id, false, MON).unwrap();
        assert!(!db.tasks(Some(MON)).unwrap()[0].done);
    }

    #[test]
    fn report_groups_closed_and_started_tasks_by_project() {
        let db = db();
        let a = db.add_project("A", "Mobile").unwrap();
        let b = db.add_project("B", "").unwrap();
        let done = db.add_task("done", "", Some(a), Some(TUE)).unwrap();
        let started = db.add_task("started", "", Some(a), Some(TUE)).unwrap();
        let long = db.add_task("running since monday", "", Some(b), Some(MON)).unwrap();
        db.add_task("untouched", "", Some(b), Some(TUE)).unwrap();
        let loose = db.add_task("no project", "", None, Some(TUE)).unwrap();
        db.set_done(done, true, TUE).unwrap();
        db.set_started(started, true, TUE).unwrap();
        db.set_started(long, true, MON).unwrap();
        db.set_done(loose, true, TUE).unwrap();

        let rows = db.report(TUE, TUE).unwrap();
        let got: Vec<_> = rows.iter().map(|r| (r.label.as_str(), titles(&r.tasks))).collect();
        assert_eq!(
            got,
            [
                ("No project", vec!["no project"]),
                ("A · Mobile", vec!["done", "started"]),
                ("B", vec!["running since monday"]),
            ]
        );
        // Looking back, a task that is still running only counts for the day it was started.
        assert_eq!(db.report(TUE, WED).unwrap().len(), 2);
        assert_eq!(titles(&db.report(MON, WED).unwrap()[0].tasks), ["running since monday"]);
    }

    #[test]
    fn last_used_project_comes_first_and_archiving_hides_it() {
        let db = db();
        let a = db.add_project("A", "").unwrap();
        let b = db.add_project("B", "x").unwrap();
        assert_eq!(db.add_project(" A ", "").unwrap(), a);
        db.add_task("t", "", Some(b), None).unwrap();
        assert_eq!(db.projects().unwrap()[0].id, b);
        db.add_task("t", "", Some(a), None).unwrap();
        assert_eq!(db.projects().unwrap()[0].id, a);
        db.archive_project(a).unwrap();
        assert_eq!(db.projects().unwrap().len(), 1);
        assert_eq!(db.add_project("A", "").unwrap(), a);
        assert_eq!(db.projects().unwrap().len(), 2);
    }

    #[test]
    fn databases_without_task_order_get_it() {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(
            "CREATE TABLE tasks (id INTEGER PRIMARY KEY, title TEXT NOT NULL, body TEXT NOT NULL DEFAULT '',
             project_id INTEGER, day TEXT, carried_from TEXT, started_on TEXT, done_on TEXT);
             INSERT INTO tasks (title, day) VALUES ('old', '2026-11-25');",
        )
        .unwrap();
        let db = Db::init(c).unwrap();
        db.add_task("new", "", None, Some(WED)).unwrap();
        let titles: Vec<String> = db.tasks(Some(WED)).unwrap().into_iter().map(|t| t.title).collect();
        assert_eq!(titles, ["old", "new"]);
    }

    #[test]
    fn a_task_is_found_by_its_id_and_deleted() {
        let db = db();
        let id = db.add_task("Merged leftover", "", None, None).unwrap();
        assert_eq!(db.task_title(id).unwrap().as_deref(), Some("Merged leftover"));
        db.delete_task(id).unwrap();
        assert_eq!(db.task_title(id).unwrap(), None);
    }

    #[test]
    fn tasks_keep_the_dragged_order_and_new_ones_go_last() {
        let mut db = db();
        let ids: Vec<i64> = ["a", "b", "c"].iter().map(|t| db.add_task(t, "", None, Some(WED)).unwrap()).collect();
        db.reorder_tasks(&[ids[2], ids[0], ids[1]]).unwrap();
        db.add_task("d", "", None, Some(WED)).unwrap();
        let titles = |db: &Db| db.tasks(Some(WED)).unwrap().into_iter().map(|t| t.title).collect::<Vec<_>>();
        assert_eq!(titles(&db), ["c", "a", "b", "d"]);
        // Moved to another day, a task goes to the end there.
        db.move_task(ids[2], Some(TUE)).unwrap();
        db.move_task(ids[2], Some(WED)).unwrap();
        assert_eq!(titles(&db), ["a", "b", "d", "c"]);
    }

    #[test]
    fn day_strip_skips_weekends_but_keeps_today() {
        let day = |s: &str| s.parse::<NaiveDate>().unwrap();
        let strip = |s: &str| day_strip(day(s)).into_iter().map(iso).collect::<Vec<_>>();
        assert_eq!(strip(WED), [WED, "2026-11-26", "2026-11-27", "2026-11-30"]);
        assert_eq!(strip("2026-11-28"), ["2026-11-28", "2026-11-30", "2026-12-01", "2026-12-02"]);
    }

    #[test]
    fn meeting_keeps_the_last_lines_in_order_and_closes() {
        let db = db();
        let id = db.start_meeting("2026-11-26 10:00:00").unwrap();
        for i in 0..5 {
            let line = Line { at_ms: i * 1000, speaker: "them".into(), original: format!("en {i}"), translation: format!("uk {i}") };
            db.add_line(id, &line).unwrap();
        }
        let last: Vec<String> = db.lines(id, 2).unwrap().into_iter().map(|l| l.original).collect();
        assert_eq!(last, ["en 3", "en 4"]);
        db.start_meeting("2026-11-26 11:00:00").unwrap();
        db.end_meeting(Some(id), "2026-11-26 10:30:00").unwrap();
        db.end_meeting(None, "2026-11-26 12:00:00").unwrap();
        let ends: Vec<String> =
            db.0.prepare("SELECT ended_at FROM meetings ORDER BY id").unwrap().query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect();
        assert_eq!(ends, ["2026-11-26 10:30:00", "2026-11-26 12:00:00"]);
    }

    #[test]
    fn clipboard_text_splits_into_title_and_body() {
        assert_eq!(draft_from_text("\r\n Title \r\nline 1\r\nline 2\n"), ("Title".into(), "line 1\nline 2".into()));
        assert_eq!(draft_from_text("only"), ("only".into(), "".into()));
        assert_eq!(draft_from_text("  "), ("".into(), "".into()));
    }
}
