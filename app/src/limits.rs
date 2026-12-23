//! Usage limits for the deck: Claude Code's subscription limits and the Claude API's rate limits.
//!
//! Claude Code gives its 5-hour and weekly limits only to a status line command, on stdin
//! (`rate_limits.five_hour` / `seven_day`: `used_percentage`, `resets_at`). "Connect" in Config makes
//! Sidekick that command (`sidekick.exe --statusline`): it saves the limits to a file here and prints the
//! status line the user had before, if any (kept in a file and run as it was), or a short one of its own.
//! The user's Claude Code settings are backed up first, and "Disconnect" puts the old status line back.
//!
//! The API's limits come from the `anthropic-ratelimit-*` headers of Sidekick's own requests, with the
//! tokens it used today.

use std::{
    io::{Read, Write},
    path::PathBuf,
    process::{Command, Stdio},
    sync::Mutex,
};

use chrono::{Local, TimeZone, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

pub const FLAG: &str = "--statusline";
const LIMITS_FILE: &str = "claude_limits.json";
const PREVIOUS_FILE: &str = "statusline_previous.txt";
const BACKUP_FILE: &str = "claude_settings_backup.json";
const USAGE_FILE: &str = "api_usage.json";

/// Sidekick's data folder, without Tauri (the status line runs as its own short process).
pub(crate) fn dir() -> PathBuf {
    let dir = std::env::var_os("SIDEKICK_DATA_DIR").map(PathBuf::from).unwrap_or_else(|| {
        PathBuf::from(std::env::var_os("APPDATA").unwrap_or_default()).join("dev.sidekick.app")
    });
    let _ = std::fs::create_dir_all(&dir);
    dir
}

/// Claude Code's user settings: in `CLAUDE_CONFIG_DIR` when set (as Claude Code reads it), else `~/.claude`.
fn claude_settings() -> PathBuf {
    let dir = std::env::var_os("CLAUDE_CONFIG_DIR").map(PathBuf::from).unwrap_or_else(|| {
        let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")).unwrap_or_default();
        PathBuf::from(home).join(".claude")
    });
    dir.join("settings.json")
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Window {
    pub used_percentage: f64,
    /// Local time, ISO.
    pub resets_at: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct Claude {
    pub five_hour: Option<Window>,
    pub seven_day: Option<Window>,
    /// When Claude Code last gave them (local, ISO).
    pub at: String,
}

fn window(v: &Value) -> Option<Window> {
    let used = v["used_percentage"].as_f64()?;
    let resets = Utc.timestamp_opt(v["resets_at"].as_i64()?, 0).single()?.with_timezone(&Local);
    Some(Window { used_percentage: used, resets_at: resets.naive_local().format("%Y-%m-%dT%H:%M:%S").to_string() })
}

/// The limits in a status line's input; `None` without them (API-key sessions, before the first reply).
fn from_statusline(input: &Value) -> Option<Claude> {
    let r = input.get("rate_limits")?;
    let claude = Claude {
        five_hour: window(&r["five_hour"]),
        seven_day: window(&r["seven_day"]),
        at: Local::now().naive_local().format("%Y-%m-%dT%H:%M:%S").to_string(),
    };
    (claude.five_hour.is_some() || claude.seven_day.is_some()).then_some(claude)
}

fn short_line(c: &Claude) -> String {
    let part = |name: &str, w: &Option<Window>| w.as_ref().map(|w| format!("{name} {:.0}%", w.used_percentage));
    [part("5h", &c.five_hour), part("week", &c.seven_day)].into_iter().flatten().collect::<Vec<_>>().join(" · ")
}

/// `sidekick.exe --statusline`: run by Claude Code with its session as JSON on stdin.
pub fn statusline() {
    let mut input = Vec::new();
    let _ = std::io::stdin().read_to_end(&mut input);
    let parsed: Value = serde_json::from_slice(&input).unwrap_or(Value::Null);
    let limits = from_statusline(&parsed);
    if let Some(l) = &limits {
        if let Ok(text) = serde_json::to_string(l) {
            // Written whole, then renamed: the deck may read it at any moment.
            let tmp = dir().join(format!("{LIMITS_FILE}.tmp"));
            if std::fs::write(&tmp, text).is_ok() {
                let _ = std::fs::rename(&tmp, dir().join(LIMITS_FILE));
            }
        }
    }
    let previous = std::fs::read_to_string(dir().join(PREVIOUS_FILE)).unwrap_or_default();
    let mut out = std::io::stdout();
    if !previous.trim().is_empty() {
        if let Some(text) = run_previous(previous.trim(), &input) {
            let _ = out.write_all(&text);
            return;
        }
    }
    let _ = write!(out, "{}", limits.as_ref().map(short_line).unwrap_or_default());
}

/// The user's own status line, given the same input. Claude Code runs it with a shell (Git Bash on
/// Windows): bash where it can be found, else cmd.
fn run_previous(command: &str, input: &[u8]) -> Option<Vec<u8>> {
    let spawn = |program: PathBuf, flag: &str| {
        Command::new(program).args([flag, command]).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().ok()
    };
    let mut child = if cfg!(windows) {
        std::env::var_os("CLAUDE_CODE_GIT_BASH_PATH")
            .and_then(|b| spawn(PathBuf::from(b), "-c"))
            .or_else(|| spawn(PathBuf::from("bash"), "-c"))
            .or_else(|| spawn(PathBuf::from("cmd"), "/C"))?
    } else {
        spawn(PathBuf::from("sh"), "-c")?
    };
    child.stdin.take()?.write_all(input).ok()?;
    Some(child.wait_with_output().ok()?.stdout)
}

fn our_command() -> Result<String, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    // Forward slashes and quotes: Claude Code may run it with bash or cmd.
    Ok(format!("\"{}\" {FLAG}", exe.display().to_string().replace('\\', "/")))
}

fn read_settings() -> Result<Value, String> {
    match std::fs::read_to_string(claude_settings()) {
        Ok(text) => serde_json::from_str(&text).map_err(|e| format!("Claude Code's settings.json does not parse: {e}")),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(json!({})),
        Err(e) => Err(e.to_string()),
    }
}

fn write_settings(settings: &Value) -> Result<(), String> {
    let text = serde_json::to_string_pretty(settings).map_err(|e| e.to_string())?;
    let path = claude_settings();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    std::fs::write(path, text + "\n").map_err(|e| e.to_string())
}

fn is_ours(command: &str) -> bool {
    command.contains(FLAG) && command.to_lowercase().contains("sidekick")
}

pub fn connected() -> bool {
    read_settings().is_ok_and(|s| s["statusLine"]["command"].as_str().is_some_and(is_ours))
}

/// Makes Sidekick Claude Code's status line, keeping the one there was.
pub fn connect() -> Result<(), String> {
    let mut settings = read_settings()?;
    let current = settings["statusLine"]["command"].as_str().unwrap_or_default().to_owned();
    if !is_ours(&current) {
        if let Ok(original) = std::fs::read_to_string(claude_settings()) {
            std::fs::write(dir().join(BACKUP_FILE), original).map_err(|e| e.to_string())?;
        }
        std::fs::write(dir().join(PREVIOUS_FILE), &current).map_err(|e| e.to_string())?;
    }
    let mut line = settings.get("statusLine").filter(|v| v.is_object()).cloned().unwrap_or_else(|| json!({}));
    line["type"] = json!("command");
    line["command"] = json!(our_command()?);
    settings.as_object_mut().ok_or("Claude Code's settings.json is not an object")?.insert("statusLine".into(), line);
    write_settings(&settings)
}

/// Puts back the status line there was before (or none).
pub fn disconnect() -> Result<(), String> {
    let mut settings = read_settings()?;
    let previous = std::fs::read_to_string(dir().join(PREVIOUS_FILE)).unwrap_or_default();
    let map = settings.as_object_mut().ok_or("Claude Code's settings.json is not an object")?;
    if previous.trim().is_empty() {
        map.remove("statusLine");
    } else if let Some(line) = map.get_mut("statusLine") {
        line["command"] = json!(previous.trim());
    }
    write_settings(&settings)?;
    let _ = std::fs::remove_file(dir().join(PREVIOUS_FILE));
    let _ = std::fs::remove_file(dir().join(LIMITS_FILE));
    Ok(())
}

// The API's limits

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct Bucket {
    pub limit: Option<u64>,
    pub remaining: Option<u64>,
    /// When it is full again (RFC 3339, from the header).
    pub reset: Option<String>,
}

#[derive(Serialize, Clone, Debug, Default)]
pub struct Api {
    pub requests: Bucket,
    pub input_tokens: Bucket,
    pub output_tokens: Bucket,
    /// When the last request answered (local, ISO); empty before the first.
    pub at: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct Usage {
    pub day: String,
    pub requests: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
}

static API: Mutex<Option<Api>> = Mutex::new(None);
static USAGE: Mutex<Option<Usage>> = Mutex::new(None);

fn today() -> String {
    Local::now().date_naive().to_string()
}

/// After each API reply: its rate-limit headers (`name` → value) and its `usage`.
pub fn record(header: impl Fn(&str) -> Option<String>, usage: &Value) {
    let bucket = |kind: &str| Bucket {
        limit: header(&format!("anthropic-ratelimit-{kind}-limit")).and_then(|v| v.parse().ok()),
        remaining: header(&format!("anthropic-ratelimit-{kind}-remaining")).and_then(|v| v.parse().ok()),
        reset: header(&format!("anthropic-ratelimit-{kind}-reset")),
    };
    let api = Api {
        requests: bucket("requests"),
        input_tokens: bucket("input-tokens"),
        output_tokens: bucket("output-tokens"),
        at: Local::now().naive_local().format("%Y-%m-%dT%H:%M:%S").to_string(),
    };
    *API.lock().unwrap_or_else(|e| e.into_inner()) = Some(api);

    let mut guard = USAGE.lock().unwrap_or_else(|e| e.into_inner());
    let mut u = guard.take().unwrap_or_else(load_usage);
    if u.day != today() {
        u = Usage { day: today(), ..Usage::default() };
    }
    u.requests += 1;
    let n = |k: &str| usage[k].as_u64().unwrap_or(0);
    u.input_tokens += n("input_tokens") + n("cache_read_input_tokens") + n("cache_creation_input_tokens");
    u.output_tokens += n("output_tokens");
    if let Ok(text) = serde_json::to_string(&u) {
        let _ = std::fs::write(dir().join(USAGE_FILE), text);
    }
    *guard = Some(u);
}

fn load_usage() -> Usage {
    std::fs::read_to_string(dir().join(USAGE_FILE))
        .ok()
        .and_then(|t| serde_json::from_str::<Usage>(&t).ok())
        .filter(|u| u.day == today())
        .unwrap_or_else(|| Usage { day: today(), ..Usage::default() })
}

#[derive(Serialize, Clone, Debug, Default)]
pub struct View {
    pub connected: bool,
    pub claude: Option<Claude>,
    pub api: Option<Api>,
    pub today: Usage,
}

pub fn view() -> View {
    let claude = std::fs::read_to_string(dir().join(LIMITS_FILE)).ok().and_then(|t| serde_json::from_str(&t).ok());
    let today = {
        let mut guard = USAGE.lock().unwrap_or_else(|e| e.into_inner());
        let u = guard.take().filter(|u| u.day == today()).unwrap_or_else(load_usage);
        *guard = Some(u.clone());
        u
    };
    View { connected: connected(), claude, api: API.lock().unwrap_or_else(|e| e.into_inner()).clone(), today }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_limits_are_read_from_a_status_line_input() {
        let input = json!({ "model": { "id": "x" }, "rate_limits": {
            "five_hour": { "used_percentage": 23.5, "resets_at": 1738425600 },
            "seven_day": { "used_percentage": 41.2, "resets_at": 1738857600 } } });
        let c = from_statusline(&input).unwrap();
        assert_eq!(c.five_hour.as_ref().unwrap().used_percentage, 23.5);
        assert_eq!(short_line(&c), "5h 24% · week 41%");
        assert!(from_statusline(&json!({ "model": {} })).is_none());
        assert!(from_statusline(&json!({ "rate_limits": {} })).is_none());
    }

    #[test]
    fn only_sidekicks_own_command_counts_as_connected() {
        assert!(is_ours("\"C:/x/Sidekick/app/target/release/sidekick.exe\" --statusline"));
        assert!(!is_ours("bash ~/.claude/statusline.sh"));
    }
}
