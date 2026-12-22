//! What was done on a day, outside the task list: requests typed into Claude Code and commits.
//!
//! Claude Code keeps one JSON line per event in `~/.claude/projects/<folder>/<session>.jsonl`. The
//! format is internal and changes often, so this reads as little of it as possible: a line's
//! `type`, `cwd`, `timestamp`, `isSidechain`, `isMeta` and the text of the user's own messages.
//! Anything else in a line, or a line that does not parse, is skipped, never an error.
//!
//! Tickets are tracker keys such as `ITEWEB-127`: typed into a request, the issue a Jira tool was used
//! on in the session (opened, commented on, moved), or named in a commit subject. Work after one, in
//! the same session, belongs to it until another ticket comes up: the ticket is named once and then
//! worked on. Keys that only turn up in searches or in a compacted session's summary do not count.

use std::{
    collections::HashMap,
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    process::Command,
    time::SystemTime,
};

use chrono::{DateTime, Local, NaiveDate, TimeZone, Utc};
use serde::{Deserialize, Serialize};

/// Requests shorter than this many words ("continue", "yes") say nothing about the work.
const MIN_WORDS: usize = 3;
/// Characters kept from one request: the start says what it was about.
const REQUEST_CHARS: usize = 300;
/// A pause longer than this between events ends a stretch of work.
const IDLE_MINUTES: i64 = 10;

/// One folder (a git repository when it is in one) with work on that day.
#[derive(Serialize, Debug, Clone, Default, PartialEq)]
pub struct Folder {
    pub path: String,
    /// What the user asked Claude Code to do, in order, without repeats.
    pub requests: Vec<String>,
    /// Commit subjects by this repository's user.
    pub commits: Vec<String>,
    /// Time with Claude Code events no more than `IDLE_MINUTES` apart; parallel sessions count once.
    pub active_minutes: i64,
    /// Tickets worked on in this folder, in the order they first came up.
    pub tickets: Vec<Ticket>,
    /// The last Claude Code event that day.
    pub last_active: Option<DateTime<Utc>>,
}

#[derive(Serialize, Debug, Clone, Default, PartialEq)]
pub struct Ticket {
    pub key: String,
    /// The requests about it, as in `Folder::requests`.
    pub requests: Vec<String>,
    /// Commit subjects that name it.
    pub commits: Vec<String>,
    /// Comments posted to it from the session: they usually say what was done.
    pub notes: Vec<String>,
    pub active_minutes: i64,
    /// The summary for the client, filled in from the database by the report.
    pub memo: String,
}

/// Uppercase prefixes of things that look like ticket keys and are not.
const NOT_TICKETS: &[&str] = &[
    "UTF", "ISO", "SHA", "RFC", "MD", "AES", "RSA", "TLS", "SSL", "HTTP", "PEP", "WCAG", "GPT", "CVE", "ES",
    "ECMA", "PHP", "HTML", "CSS", "IPV", "WIN", "CP", "KB", "ID", "JAN", "FEB", "MAR", "APR", "MAY", "JUN", "JUL",
    "AUG", "SEP", "OCT", "NOV", "DEC",
];

/// Ticket keys in `text`, in order and without repeats: two to ten capitals and digits starting with a
/// capital, a hyphen and a number, standing alone (`ITEWEB-127`, also inside a tracker link).
pub fn ticket_keys(text: &str) -> Vec<String> {
    let mut keys: Vec<String> = vec![];
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let starts_word = i == 0 || !chars[i - 1].is_alphanumeric();
        if !(starts_word && chars[i].is_ascii_uppercase()) {
            i += 1;
            continue;
        }
        let mut j = i;
        while j < chars.len() && (chars[j].is_ascii_uppercase() || chars[j].is_ascii_digit()) {
            j += 1;
        }
        let prefix: String = chars[i..j].iter().collect();
        let mut k = j + 1;
        while k < chars.len() && chars[k].is_ascii_digit() {
            k += 1;
        }
        let digits = k - j - 1;
        let ends_word = k >= chars.len() || !chars[k].is_alphanumeric();
        if (2..=10).contains(&prefix.len()) && chars.get(j) == Some(&'-') && (1..=6).contains(&digits) && ends_word
            && !NOT_TICKETS.contains(&prefix.as_str())
        {
            let key: String = chars[i..k].iter().collect();
            if !keys.contains(&key) {
                keys.push(key);
            }
            i = k;
        } else {
            i = j.max(i + 1);
        }
    }
    keys
}

/// Work on `day` (local time): every folder Claude Code worked in, plus `repos` checked for commits
/// even without a session.
pub fn day(day: NaiveDate, repos: &[String]) -> Vec<Folder> {
    let (start, end) = bounds(day);
    let mut by_root: HashMap<String, (Folder, Vec<DateTime<Utc>>)> = HashMap::new();
    let mut roots: HashMap<String, String> = HashMap::new();
    // Folder key -> ticket key -> event times.
    let mut ticket_times: HashMap<String, HashMap<String, Vec<DateTime<Utc>>>> = HashMap::new();
    if let Some(dir) = sessions_dir() {
        for (cwd, activity) in read_sessions(&dir, start, end) {
            let root = roots.entry(cwd.clone()).or_insert_with(|| repo_root(&cwd).unwrap_or(cwd)).clone();
            let (folder, times) = by_root.entry(key(&root)).or_insert_with(|| (Folder { path: root, ..Default::default() }, vec![]));
            for r in activity.requests {
                if !folder.requests.contains(&r) {
                    folder.requests.push(r);
                }
            }
            times.extend(activity.times);
            let ticket_times = ticket_times.entry(key(&folder.path)).or_default();
            for (k, a) in activity.tickets {
                let i = match folder.tickets.iter().position(|t| t.key == k) {
                    Some(i) => i,
                    None => {
                        folder.tickets.push(Ticket { key: k.clone(), ..Default::default() });
                        folder.tickets.len() - 1
                    }
                };
                for r in a.requests {
                    if !folder.tickets[i].requests.contains(&r) {
                        folder.tickets[i].requests.push(r);
                    }
                }
                for n in a.notes {
                    if !folder.tickets[i].notes.contains(&n) {
                        folder.tickets[i].notes.push(n);
                    }
                }
                ticket_times.entry(k).or_default().extend(a.times);
            }
        }
    }
    for repo in repos {
        by_root.entry(key(repo)).or_insert_with(|| (Folder { path: repo.clone(), ..Default::default() }, vec![]));
    }
    let mut folders: Vec<Folder> = by_root
        .into_values()
        .filter_map(|(mut folder, mut times)| {
            times.sort();
            folder.active_minutes = active_minutes(&times);
            folder.last_active = times.last().copied();
            folder.commits = commits(&folder.path, day);
            let mut by_ticket = ticket_times.remove(&key(&folder.path)).unwrap_or_default();
            for c in &folder.commits {
                for k in ticket_keys(c) {
                    let i = match folder.tickets.iter().position(|t| t.key == k) {
                        Some(i) => i,
                        None => {
                            folder.tickets.push(Ticket { key: k.clone(), ..Default::default() });
                            folder.tickets.len() - 1
                        }
                    };
                    folder.tickets[i].commits.push(c.clone());
                }
            }
            for t in &mut folder.tickets {
                let mut times = by_ticket.remove(&t.key).unwrap_or_default();
                times.sort();
                t.active_minutes = active_minutes(&times);
            }
            (!folder.requests.is_empty() || !folder.commits.is_empty()).then_some(folder)
        })
        .collect();
    folders.sort_by(|a, b| a.path.cmp(&b.path));
    folders
}

/// Paths compare without case and with one kind of slash, as Windows does.
pub fn key(path: &str) -> String {
    path.trim_end_matches(['\\', '/']).replace('/', "\\").to_lowercase()
}

fn bounds(day: NaiveDate) -> (DateTime<Utc>, DateTime<Utc>) {
    let at = |d: NaiveDate| {
        let midnight = d.and_hms_opt(0, 0, 0).unwrap_or_default();
        // A day starting in a DST gap begins at the first time that exists.
        Local.from_local_datetime(&midnight).earliest().map_or_else(|| midnight.and_utc(), |t| t.with_timezone(&Utc))
    };
    (at(day), at(day.succ_opt().unwrap_or(day)))
}

fn sessions_dir() -> Option<PathBuf> {
    let base = std::env::var_os("CLAUDE_CONFIG_DIR")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("USERPROFILE").map(|h| PathBuf::from(h).join(".claude")))?;
    Some(base.join("projects"))
}

#[derive(Default, Debug)]
struct Activity {
    requests: Vec<String>,
    times: Vec<DateTime<Utc>>,
    /// Ticket key -> its share of the above, in the order the tickets came up.
    tickets: Vec<(String, TicketActivity)>,
}

#[derive(Default, Debug)]
struct TicketActivity {
    requests: Vec<String>,
    times: Vec<DateTime<Utc>>,
    notes: Vec<String>,
}

/// Characters kept from a comment posted to a ticket.
const NOTE_CHARS: usize = 600;

/// The tickets a Jira tool call works on, and the comment it posts, if any. Only the issue field
/// counts: a search or a comment may mention many other tickets.
fn jira_call(content: &serde_json::Value) -> Vec<(String, Option<String>)> {
    let Some(blocks) = content.as_array() else { return vec![] };
    blocks
        .iter()
        .filter(|b| b["type"] == "tool_use")
        .filter(|b| {
            let name = b["name"].as_str().unwrap_or_default().to_lowercase();
            name.contains("jira") && !name.contains("search") && !name.contains("create")
        })
        .filter_map(|b| {
            let input = &b["input"];
            let field = ["issueIdOrKey", "issueKey", "key"].iter().find_map(|f| input[*f].as_str())?;
            let key = ticket_keys(field).into_iter().next()?;
            let note = ["commentBody", "body", "comment"]
                .iter()
                .find_map(|f| input[*f].as_str())
                .map(|t| t.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(NOTE_CHARS).collect());
            Some((key, note))
        })
        .collect()
}

impl Activity {
    fn ticket(&mut self, key: &str) -> &mut TicketActivity {
        let i = match self.tickets.iter().position(|(k, _)| k == key) {
            Some(i) => i,
            None => {
                self.tickets.push((key.to_owned(), TicketActivity::default()));
                self.tickets.len() - 1
            }
        };
        &mut self.tickets[i].1
    }
}

/// cwd -> activity, from the session files written to since `start`.
fn read_sessions(dir: &Path, start: DateTime<Utc>, end: DateTime<Utc>) -> HashMap<String, Activity> {
    let mut out: HashMap<String, Activity> = HashMap::new();
    let since = SystemTime::from(start);
    let Ok(projects) = std::fs::read_dir(dir) else { return out };
    for project in projects.flatten() {
        // Only the folder's own files: subfolders hold subagents and tool output.
        let Ok(files) = std::fs::read_dir(project.path()) else { continue };
        for file in files.flatten() {
            let path = file.path();
            let fresh = file.metadata().and_then(|m| m.modified()).is_ok_and(|t| t >= since);
            if fresh && path.extension().is_some_and(|e| e == "jsonl") {
                if let Ok(f) = std::fs::File::open(&path) {
                    read_session(BufReader::new(f), start, end, &mut out);
                }
            }
        }
    }
    out
}

#[derive(Deserialize)]
struct Event {
    #[serde(rename = "type")]
    kind: Option<String>,
    cwd: Option<String>,
    timestamp: Option<String>,
    #[serde(rename = "isSidechain", default)]
    sidechain: bool,
    #[serde(rename = "isMeta", default)]
    meta: bool,
    /// The summary a compacted session continues from: Claude Code's text, not the user's.
    #[serde(rename = "isCompactSummary", default)]
    compact_summary: bool,
    #[serde(rename = "toolUseResult")]
    tool_result: Option<serde::de::IgnoredAny>,
    message: Option<Message>,
}

#[derive(Deserialize)]
struct Message {
    content: Option<serde_json::Value>,
}

fn read_session(file: impl BufRead, start: DateTime<Utc>, end: DateTime<Utc>, out: &mut HashMap<String, Activity>) {
    // The ticket last named in this session; one named before `start` still counts.
    let mut current: Option<String> = None;
    for line in file.lines() {
        let Ok(line) = line else { break };
        let Ok(e) = serde_json::from_str::<Event>(&line) else { continue };
        let (Some(kind), Some(cwd), Some(at)) = (e.kind.as_deref(), e.cwd, e.timestamp) else { continue };
        if !matches!(kind, "user" | "assistant") || e.sidechain {
            continue;
        }
        let Ok(at) = DateTime::parse_from_rfc3339(&at).map(|t| t.with_timezone(&Utc)) else { continue };
        let typed = if kind == "user" && !e.meta && !e.compact_summary && e.tool_result.is_none() {
            e.message.as_ref().and_then(|m| m.content.as_ref()).and_then(request)
        } else {
            None
        };
        let content = e.message.as_ref().and_then(|m| m.content.as_ref());
        let jira = if kind == "assistant" { content.map(jira_call).unwrap_or_default() } else { vec![] };
        let mut named = typed.as_deref().map(ticket_keys).unwrap_or_default();
        for (k, _) in &jira {
            if !named.contains(k) {
                named.push(k.clone());
            }
        }
        if let Some(last) = named.last() {
            current = Some(last.clone());
        }
        if at < start || at >= end {
            continue;
        }
        let activity = out.entry(cwd).or_default();
        activity.times.push(at);
        let tickets = if named.is_empty() { current.iter().cloned().collect() } else { named };
        for k in &tickets {
            activity.ticket(k).times.push(at);
        }
        for (k, note) in jira {
            if let Some(note) = note.filter(|n| !n.is_empty()) {
                let t = activity.ticket(&k);
                if !t.notes.contains(&note) {
                    t.notes.push(note);
                }
            }
        }
        if let Some(r) = typed {
            for k in &tickets {
                let t = activity.ticket(k);
                if !t.requests.contains(&r) {
                    t.requests.push(r.clone());
                }
            }
            if !activity.requests.contains(&r) {
                activity.requests.push(r);
            }
        }
    }
}

/// The text the user typed, or None for tool results, commands, notices and one-word replies.
fn request(content: &serde_json::Value) -> Option<String> {
    let text = match content {
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Array(blocks) => blocks
            .iter()
            .filter(|b| b["type"] == "text")
            .filter_map(|b| b["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => return None,
    };
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    // Tags are slash commands and their output; the brackets are interruptions.
    if text.starts_with('<') || text.starts_with('[') || text.split(' ').count() < MIN_WORDS {
        return None;
    }
    Some(text.chars().take(REQUEST_CHARS).collect())
}

fn active_minutes(sorted: &[DateTime<Utc>]) -> i64 {
    let seconds: i64 = sorted
        .windows(2)
        .map(|w| (w[1] - w[0]).num_seconds())
        .filter(|&s| s <= IDLE_MINUTES * 60)
        .sum();
    (seconds + 59) / 60
}

fn git(dir: &str, args: &[&str]) -> Option<String> {
    let mut command = Command::new("git");
    command.arg("-C").arg(dir).args(args);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let out = command.output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

/// The repository's top folder, so that work in its subfolders counts as one.
fn repo_root(dir: &str) -> Option<String> {
    let root = git(dir, &["rev-parse", "--show-toplevel"]).filter(|r| !r.is_empty())?;
    Some(if cfg!(windows) { root.replace('/', "\\") } else { root })
}

/// Subjects of the commits made on `day` by the user set in that repository, on any branch.
fn commits(dir: &str, day: NaiveDate) -> Vec<String> {
    let since = format!("--since={} 00:00:00", day.format("%Y-%m-%d"));
    let until = format!("--until={} 00:00:00", day.succ_opt().unwrap_or(day).format("%Y-%m-%d"));
    let mut args = vec!["log", "--all", "--no-merges", "--format=%s", since.as_str(), until.as_str()];
    let author = git(dir, &["config", "user.email"]).filter(|a| !a.is_empty()).map(|a| format!("--author={a}"));
    if let Some(a) = &author {
        args.push(a);
    }
    let mut subjects: Vec<String> = vec![];
    for s in git(dir, &args).unwrap_or_default().lines().rev() {
        let s = s.trim().to_owned();
        if !s.is_empty() && !subjects.contains(&s) {
            subjects.push(s);
        }
    }
    subjects
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(s: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
    }

    #[test]
    fn reads_only_the_users_own_requests_in_the_day() {
        let lines = [
            r#"{"type":"user","cwd":"C:\\p","timestamp":"2026-11-27T09:00:00Z","message":{"content":"add a crash guard please"}}"#,
            r#"{"type":"assistant","cwd":"C:\\p","timestamp":"2026-11-27T09:04:00Z","message":{"content":[{"type":"text","text":"ok"}]}}"#,
            r#"{"type":"user","cwd":"C:\\p","timestamp":"2026-11-27T09:05:00Z","toolUseResult":{},"message":{"content":[{"type":"tool_result"}]}}"#,
            r#"{"type":"user","cwd":"C:\\p","timestamp":"2026-11-27T09:06:00Z","message":{"content":"continue"}}"#,
            r#"{"type":"user","cwd":"C:\\p","timestamp":"2026-11-27T09:07:00Z","message":{"content":"<command-name>/clear</command-name> x y"}}"#,
            r#"{"type":"user","cwd":"C:\\p","timestamp":"2026-11-27T09:08:00Z","isSidechain":true,"message":{"content":"subagent task text here"}}"#,
            r#"{"type":"user","cwd":"C:\\p","timestamp":"2026-11-27T09:08:30Z","isCompactSummary":true,"message":{"content":"This session is being continued from a previous conversation"}}"#,
            r#"{"type":"user","cwd":"C:\\p","timestamp":"2026-11-27T09:09:00Z","message":{"content":[{"type":"image"},{"type":"text","text":"look at   this\nscreenshot"}]}}"#,
            r#"{"type":"user","cwd":"C:\\p","timestamp":"2026-11-28T09:00:00Z","message":{"content":"next day request text"}}"#,
            r#"{"type":"user","cwd":"C:\\p","timestamp":"2026-11-27T09:10:00Z","message":{"content":"add a crash guard please"}}"#,
            r#"not json"#,
            r#"{"type":"ai-title","aiTitle":"x"}"#,
        ];
        let mut out = HashMap::new();
        let (start, end) = (at("2026-11-27T00:00:00Z"), at("2026-11-28T00:00:00Z"));
        read_session(lines.join("\n").as_bytes(), start, end, &mut out);
        let a = &out["C:\\p"];
        assert_eq!(a.requests, ["add a crash guard please", "look at this screenshot"]);
        assert_eq!(a.times.len(), 8);
    }

    #[test]
    fn finds_ticket_keys_and_not_lookalikes() {
        assert_eq!(
            ticket_keys("fix ITEWEB-127 and https://x.atlassian.net/browse/ITEWEB-11?focused=1, then ITEWEB-127 again"),
            ["ITEWEB-127", "ITEWEB-11"]
        );
        assert!(ticket_keys("save as UTF-8, SHA-256, DEC-3, A-1, itEWEB-1, XITEWEB-12a, ABCDEFGHIJK-1").is_empty());
        assert_eq!(ticket_keys("(AB2-7)"), ["AB2-7"]);
    }

    #[test]
    fn requests_after_a_ticket_belong_to_it_until_the_next_one() {
        let lines = [
            r#"{"type":"user","cwd":"C:\\p","timestamp":"2026-11-26T18:00:00Z","message":{"content":"start on ITEWEB-91 please now"}}"#,
            r#"{"type":"user","cwd":"C:\\p","timestamp":"2026-11-27T09:00:00Z","message":{"content":"the header is still wrong"}}"#,
            r#"{"type":"assistant","cwd":"C:\\p","timestamp":"2026-11-27T09:05:00Z","message":{"content":[]}}"#,
            r#"{"type":"user","cwd":"C:\\p","timestamp":"2026-11-27T09:06:00Z","message":{"content":"now ITEWEB-92 footer links"}}"#,
            r#"{"type":"user","cwd":"C:\\p","timestamp":"2026-11-27T09:08:00Z","message":{"content":"make them open new tabs"}}"#,
        ];
        let mut out = HashMap::new();
        read_session(lines.join("\n").as_bytes(), at("2026-11-27T00:00:00Z"), at("2026-11-28T00:00:00Z"), &mut out);
        let a = &out["C:\\p"];
        let keys: Vec<_> = a.tickets.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(keys, ["ITEWEB-91", "ITEWEB-92"]);
        assert_eq!(a.tickets[0].1.requests, ["the header is still wrong"]);
        assert_eq!(a.tickets[0].1.times.len(), 2);
        assert_eq!(a.tickets[1].1.requests, ["now ITEWEB-92 footer links", "make them open new tabs"]);
        assert_eq!(a.requests.len(), 3);
    }

    #[test]
    fn jira_tool_calls_start_a_ticket_and_bring_their_comment() {
        let lines = [
            r#"{"type":"user","cwd":"C:\\p","timestamp":"2026-11-27T09:00:00Z","message":{"content":"take the next ticket from the board"}}"#,
            r#"{"type":"assistant","cwd":"C:\\p","timestamp":"2026-11-27T09:01:00Z","message":{"content":[{"type":"tool_use","name":"mcp__x__searchJiraIssuesUsingJql","input":{"jql":"key in (ITEWEB-1, ITEWEB-2)"}}]}}"#,
            r#"{"type":"assistant","cwd":"C:\\p","timestamp":"2026-11-27T09:02:00Z","message":{"content":[{"type":"tool_use","name":"mcp__x__getJiraIssue","input":{"cloudId":"c","issueIdOrKey":"ITEWEB-138"}}]}}"#,
            r#"{"type":"user","cwd":"C:\\p","timestamp":"2026-11-27T09:03:00Z","message":{"content":"the menu should stay open"}}"#,
            r#"{"type":"assistant","cwd":"C:\\p","timestamp":"2026-11-27T09:09:00Z","message":{"content":[{"type":"tool_use","name":"mcp__x__addOrEditJiraIssueComment","input":{"issueIdOrKey":"ITEWEB-138","commentBody":"Fixed the menu,  see ITEWEB-92 too"}}]}}"#,
        ];
        let mut out = HashMap::new();
        read_session(lines.join("\n").as_bytes(), at("2026-11-27T00:00:00Z"), at("2026-11-28T00:00:00Z"), &mut out);
        let a = &out["C:\\p"];
        let keys: Vec<_> = a.tickets.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(keys, ["ITEWEB-138"]);
        assert_eq!(a.tickets[0].1.requests, ["the menu should stay open"]);
        assert_eq!(a.tickets[0].1.notes, ["Fixed the menu, see ITEWEB-92 too"]);
        assert_eq!(a.tickets[0].1.times.len(), 3);
    }

    #[test]
    fn long_pauses_do_not_count_as_work() {
        let times = ["2026-11-27T09:00:00Z", "2026-11-27T09:09:00Z", "2026-11-27T11:00:00Z", "2026-11-27T11:00:30Z"];
        let times: Vec<_> = times.iter().map(|t| at(t)).collect();
        assert_eq!(active_minutes(&times), 10);
        assert_eq!(active_minutes(&[]), 0);
    }

    #[test]
    fn folders_match_without_case_or_slash_differences() {
        assert_eq!(key("c:/users/k/proj/"), key(r"C:\Users\k\Proj"));
        assert_ne!(key(r"C:\Users\k\Project2"), key(r"C:\Users\k\Proj"));
    }

    /// Prints today's real work on this machine: `cargo test work::tests::real -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn real() {
        for f in day(Local::now().date_naive(), &[]) {
            println!("{} ~{} min, {} requests, commits {:?}", f.path, f.active_minutes, f.requests.len(), f.commits);
            for t in &f.tickets {
                println!("    {} ~{} min, {} requests, {} commits, {} notes", t.key, t.active_minutes, t.requests.len(), t.commits.len(), t.notes.len());
            }
        }
    }
}
