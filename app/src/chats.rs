//! Chats on claude.ai (the browser, the desktop app's chat, Claude in Chrome) live on Anthropic's servers
//! and have no API. What can be read is the data export: claude.ai → Settings → Privacy → Export data
//! mails a link to `data-….zip`, which holds `conversations.json`. The newest such archive in the
//! Downloads folder (or the folder in the settings) is read here, and its chats of a day go into the
//! assistant's report. [`request_export`] asks Claude Code to do the clicking in Chrome.

use std::{
    fs::File,
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::Mutex,
    time::SystemTime,
};

use chrono::{DateTime, Local};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::App;

/// Characters kept of each message for the report.
const MESSAGE_CHARS: usize = 300;

#[derive(Deserialize)]
struct RawChat {
    #[serde(default)]
    name: String,
    #[serde(default)]
    chat_messages: Vec<RawMessage>,
}

#[derive(Deserialize)]
struct RawMessage {
    #[serde(default)]
    sender: String,
    #[serde(default)]
    text: String,
    #[serde(default)]
    content: Vec<Value>,
    #[serde(default)]
    created_at: String,
}

#[derive(Clone)]
pub struct Chat {
    pub title: String,
    /// What the user wrote, with the local date and time it was written.
    pub asked: Vec<(DateTime<Local>, String)>,
}

static CACHE: Mutex<Option<(PathBuf, SystemTime, Vec<Chat>)>> = Mutex::new(None);

fn folder(app: &App) -> PathBuf {
    let saved = app.db().setting("chats_dir").ok().flatten().unwrap_or_default();
    if !saved.trim().is_empty() {
        return PathBuf::from(saved.trim());
    }
    std::env::var_os("USERPROFILE").map(|h| PathBuf::from(h).join("Downloads")).unwrap_or_default()
}

/// The newest `data-*.zip` in the folder.
fn latest(dir: &Path) -> Option<(PathBuf, SystemTime)> {
    std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .filter(|e| {
            let name = e.file_name().to_string_lossy().to_lowercase();
            name.starts_with("data-") && name.ends_with(".zip")
        })
        .filter_map(|e| Some((e.path(), e.metadata().ok()?.modified().ok()?)))
        .max_by_key(|(_, t)| *t)
}

fn parse(path: &Path) -> Result<Vec<Chat>, String> {
    let file = File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut zip = zip::ZipArchive::new(file).map_err(|e| format!("{}: {e}", path.display()))?;
    let entry = zip.by_name("conversations.json").map_err(|_| format!("No conversations.json in {}", path.display()))?;
    let raw: Vec<RawChat> = serde_json::from_reader(std::io::BufReader::new(entry)).map_err(|e| e.to_string())?;
    Ok(raw
        .into_iter()
        .map(|c| Chat {
            title: c.name,
            asked: c
                .chat_messages
                .into_iter()
                .filter(|m| m.sender == "human")
                .filter_map(|m| {
                    let at = DateTime::parse_from_rfc3339(&m.created_at).ok()?.with_timezone(&Local);
                    let text = if m.text.trim().is_empty() {
                        m.content.iter().filter_map(|b| b["text"].as_str()).collect::<Vec<_>>().join("\n")
                    } else {
                        m.text
                    };
                    Some((at, text.trim().to_owned()))
                })
                .collect(),
        })
        .collect())
}

/// The chats of the newest export, read once per archive.
fn chats(app: &App) -> Result<(PathBuf, Vec<Chat>), String> {
    let (path, modified) = latest(&folder(app)).ok_or_else(|| format!("No data-….zip in {}", folder(app).display()))?;
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((p, t, chats)) = &*cache {
        if *p == path && *t == modified {
            return Ok((path, chats.clone()));
        }
    }
    let chats = parse(&path)?;
    *cache = Some((path.clone(), modified, chats.clone()));
    Ok((path, chats))
}

/// The chats with messages written on `day` (YYYY-MM-DD), and what was asked in them.
pub fn day(app: &App, day: &str) -> Value {
    let (path, chats) = match chats(app) {
        Ok(c) => c,
        Err(e) => return json!({ "note": e }),
    };
    let found: Vec<Value> = chats
        .iter()
        .filter_map(|c| {
            let asked: Vec<String> = c
                .asked
                .iter()
                .filter(|(at, _)| at.format("%Y-%m-%d").to_string() == day)
                .map(|(at, text)| {
                    let short: String = text.chars().take(MESSAGE_CHARS).collect();
                    format!("{} {short}", at.format("%H:%M"))
                })
                .collect();
            (!asked.is_empty()).then(|| json!({ "chat": c.title, "asked": asked }))
        })
        .collect();
    let newest = chats.iter().flat_map(|c| c.asked.iter().map(|(at, _)| *at)).max();
    json!({
        "export": path.file_name().map(|n| n.to_string_lossy().into_owned()),
        "export_covers_until": newest.map(|t| t.format("%Y-%m-%d %H:%M").to_string()),
        "chats": found,
    })
}

/// For the settings: which export is read and how far it goes.
pub fn status(app: &App) -> String {
    match chats(app) {
        Ok((path, chats)) => {
            let newest = chats.iter().flat_map(|c| c.asked.iter().map(|(at, _)| *at)).max();
            format!(
                "{}: {} chats, the newest message {}",
                path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
                chats.len(),
                newest.map_or("—".into(), |t| t.format("%d %b %Y %H:%M").to_string()),
            )
        }
        Err(e) => e,
    }
}

const EXPORT_PROMPT: &str = "Use Claude in Chrome. 1) Open https://claude.ai/settings/data-privacy-controls in a \
new tab, click 'Export data' and confirm the export. 2) Wait 10 minutes, then open the user's email in a new tab \
(Gmail: https://mail.google.com), find the newest message from Anthropic or Claude about the data export, open it \
and click its download link so that the data-….zip file downloads. If the message has not arrived, wait 5 more \
minutes and look again, up to 3 times. Do nothing else in the email: do not reply, delete, archive or open other \
messages. Close the tabs you opened when done.";

/// Starts Claude Code with Claude in Chrome to request a new export and download it. Runs on its own;
/// the archive is picked up from Downloads when it lands. Its log goes to `claude-export.log`.
pub fn request_export(app: &App) -> Result<(), String> {
    let log = File::create(app.data_dir.join("claude-export.log")).map_err(|e| e.to_string())?;
    let err = log.try_clone().map_err(|e| e.to_string())?;
    Command::new("claude")
        .args(["-p", EXPORT_PROMPT, "--chrome", "--allowedTools", "mcp__claude-in-chrome__*"])
        .stdin(Stdio::null())
        .stdout(log)
        .stderr(err)
        .creation_flags(0x0800_0000)
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("Could not start Claude Code (claude): {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn an_export_is_read_from_its_zip() {
        let dir = std::env::temp_dir().join(format!("sidekick-chats-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("data-test.zip");
        let mut zip = zip::ZipWriter::new(File::create(&path).unwrap());
        zip.start_file("conversations.json", zip::write::SimpleFileOptions::default()).unwrap();
        zip.write_all(br#"[{"name":"Stripe webhooks","chat_messages":[
            {"sender":"human","text":"","content":[{"type":"text","text":"How do I verify a webhook?"}],"created_at":"2026-12-21T10:00:00.000000Z"},
            {"sender":"assistant","text":"Use the signing secret.","created_at":"2026-12-21T10:00:05.000000Z"}]}]"#).unwrap();
        zip.finish().unwrap();
        let chats = parse(&path).unwrap();
        assert_eq!(chats[0].title, "Stripe webhooks");
        assert_eq!(chats[0].asked.len(), 1);
        assert_eq!(chats[0].asked[0].1, "How do I verify a webhook?");
        assert_eq!(latest(&dir).unwrap().0, path);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
