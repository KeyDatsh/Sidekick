//! The assistant's hands on the PC: apps, sites, files, windows, keys, media, UI Automation
//! (reading and clicking controls by name), screenshots with clicks at a point, and PowerShell.
//!
//! The order of preference, as freefall does it: a direct action (open an app, focus a window), then
//! UI Automation, which finds a control by its name; a screenshot and a click at a point only when
//! the app exposes nothing. Anything hard to undo asks first through [`agent::confirm`]: closing a
//! window, PowerShell, running a program file, Enter, and clicks on controls named like "Send",
//! "Delete" or "Pay". PowerShell gets its inputs through environment variables, never spliced into
//! the script, so a window title or a file name cannot become code.

use std::{
    io::Read,
    os::windows::process::CommandExt,
    path::Path,
    process::{Command, Stdio},
    sync::Mutex,
    time::{Duration, Instant},
};

use serde_json::{json, Value};
use tauri::AppHandle;
use windows::Win32::{
    Foundation::{HWND, LPARAM, WPARAM},
    UI::{
        Input::KeyboardAndMouse::{
            keybd_event, mouse_event, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYBD_EVENT_FLAGS,
            KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_RIGHTDOWN,
            MOUSEEVENTF_RIGHTUP, VIRTUAL_KEY,
        },
        WindowsAndMessaging::{
            GetForegroundWindow, GetWindowTextW, IsIconic, PostMessageW, SetCursorPos, SetForegroundWindow,
            ShowWindow, SW_RESTORE, WM_CLOSE,
        },
    },
};

use crate::{
    agent::{confirm, tool},
    apps,
};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
/// PowerShell that runs longer than this is stopped.
const PS_TIMEOUT: Duration = Duration::from_secs(60);
/// Tool output kept for Claude.
const MAX_OUTPUT: usize = 12_000;
/// Screenshots are scaled down to this long edge: what Claude sees at full detail.
const SHOT_EDGE: u32 = 1568;

/// Names of controls whose click is hard to undo.
const RISKY: &[&str] = &[
    "send", "delete", "remove", "erase", "pay", "purchase", "buy", "order", "submit", "post", "publish",
    "transfer", "uninstall", "format", "sign out", "log out",
    // Ukrainian and Russian, the languages of the system and its apps here
    "надіслати", "відправити", "видалити", "оплатити", "купити", "вийти",
    "отправить", "удалить", "оплатить", "купить", "выйти", "опубликовать",
];

/// Where the last screenshot was taken and how much it was scaled: clicks come in its coordinates.
static SHOT: Mutex<Option<(i32, i32, f64)>> = Mutex::new(None);

pub fn tools() -> Vec<Value> {
    let window = json!({ "type": "string", "description": "Part of the window title or of the app's .exe name" });
    vec![
        tool("open_app", "Starts an installed app by its name as the Start menu shows it (\"Telegram\", \
              \"PhpStorm\", \"Calculator\").", json!({ "name": { "type": "string" } }), &["name"]),
        tool("open", "Opens a web address (https://…), a file or a folder with its default app.",
            json!({ "target": { "type": "string" } }), &["target"]),
        tool("list_windows", "The open windows: title and app.", json!({}), &[]),
        tool("focus_window", "Brings a window to the front.", json!({ "window": window }), &["window"]),
        tool("close_window", "Closes a window, as its ✕ button does.", json!({ "window": window }), &["window"]),
        tool("media", "Media keys: play or pause, next and previous track, volume. `times`: how many \
              steps for volume (2% each).",
            json!({
                "action": { "type": "string", "enum": ["play_pause", "next", "previous", "stop", "volume_up", "volume_down", "mute"] },
                "times": { "type": "integer" },
            }), &["action", "times"]),
        tool("press_keys", "Presses a key combination in the window in front, such as \"ctrl+s\", \
              \"alt+tab\", \"enter\", \"ctrl+shift+t\". Focus the window first.",
            json!({ "keys": { "type": "string" } }), &["keys"]),
        tool("type_text", "Types text into the focused field of the window in front. Does not press Enter.",
            json!({ "text": { "type": "string" } }), &["text"]),
        tool("ui_read", "Lists the controls of a window (buttons, fields, links, list items) with their names, \
              through UI Automation. Use before ui_click or ui_set_text.", json!({ "window": window }), &["window"]),
        tool("ui_click", "Clicks a control in a window by its name from ui_read.",
            json!({ "window": window, "name": { "type": "string" } }), &["window", "name"]),
        tool("ui_set_text", "Puts text into a field of a window, found by its name from ui_read.",
            json!({ "window": window, "field": { "type": "string" }, "text": { "type": "string" } }),
            &["window", "field", "text"]),
        tool("screenshot", "A picture of the monitor with the active window (or of all monitors), for when \
              UI Automation shows nothing useful. Clicks with click_at use its coordinates.",
            json!({ "all_monitors": { "type": "boolean" } }), &["all_monitors"]),
        tool("click_at", "Clicks a point of the last screenshot.",
            json!({
                "x": { "type": "integer" },
                "y": { "type": "integer" },
                "button": { "type": "string", "enum": ["left", "right", "double"] },
            }), &["x", "y", "button"]),
        tool("clipboard", "Reads the clipboard, or puts text on it when `text` is not null.",
            json!({ "text": { "type": ["string", "null"] } }), &["text"]),
        tool("lock_screen", "Locks the PC.", json!({}), &[]),
        tool("run_powershell", "Runs a PowerShell script and returns its output. For what the other tools \
              cannot do: files, settings, system information. The user is asked first.",
            json!({ "script": { "type": "string" } }), &["script"]),
    ]
}

/// Runs a PC tool; None when `name` is not one of them.
pub fn run(handle: &AppHandle, name: &str, input: &Value) -> Option<(String, Result<Value, String>)> {
    let s = |key: &str| input[key].as_str().unwrap_or_default().trim().to_owned();
    let done = match name {
        "open_app" => {
            let app = s("name");
            (format!("Opened {app}"), open_app(&app))
        }
        "open" => {
            let target = s("target");
            (format!("Opened {target}"), open(handle, &target))
        }
        "list_windows" => ("Looked at the windows".into(), Ok(json!(windows_list().into_iter().map(|w| w.label()).collect::<Vec<_>>()))),
        "focus_window" => {
            let w = s("window");
            (format!("Switched to {w}"), find_window(&w).and_then(|w| focus(&w)))
        }
        "close_window" => {
            let w = s("window");
            let result = find_window(&w).and_then(|w| {
                if !confirm(handle, &format!("close {}", w.title)) {
                    return Err("The user said no".into());
                }
                unsafe { PostMessageW(Some(w.hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) }.map_err(|e| e.to_string())?;
                Ok(json!("ok"))
            });
            (format!("Closed {w}"), result)
        }
        "media" => {
            let action = s("action");
            (format!("Media: {}", action.replace('_', " ")), media(&action, input["times"].as_i64().unwrap_or(1)))
        }
        "press_keys" => {
            let keys = s("keys");
            let result = (|| {
                let codes = parse_keys(&keys)?;
                if codes.contains(&0x0D) && !confirm(handle, &format!("press {keys} in {}", foreground_title())) {
                    return Err("The user said no".to_owned());
                }
                press(&codes);
                Ok(json!("ok"))
            })();
            (format!("Pressed {keys}"), result)
        }
        "type_text" => {
            let text = input["text"].as_str().unwrap_or_default().to_owned();
            ("Typed text".into(), type_text(&text))
        }
        "ui_read" => {
            let w = s("window");
            (format!("Read the controls of {w}"), ui(UI_READ, &[("SK_WINDOW", &w)]).map(Value::String))
        }
        "ui_click" => {
            let (w, control) = (s("window"), s("name"));
            let result = (|| {
                let lower = control.to_lowercase();
                if RISKY.iter().any(|r| lower.contains(r)) && !confirm(handle, &format!("click “{control}” in {w}")) {
                    return Err("The user said no".to_owned());
                }
                ui(UI_CLICK, &[("SK_WINDOW", &w), ("SK_NAME", &control)]).map(Value::String)
            })();
            (format!("Clicked {control}"), result)
        }
        "ui_set_text" => {
            let (w, field) = (s("window"), s("field"));
            let text = input["text"].as_str().unwrap_or_default();
            let result = ui(UI_SET, &[("SK_WINDOW", &w), ("SK_NAME", &field), ("SK_TEXT", text)]).map(Value::String);
            (format!("Filled in {field}"), result)
        }
        "screenshot" => ("Took a screenshot".into(), screenshot(input["all_monitors"].as_bool().unwrap_or(false))),
        "click_at" => {
            let (x, y) = (input["x"].as_i64().unwrap_or(0), input["y"].as_i64().unwrap_or(0));
            ("Clicked on the screen".into(), click_at(x, y, &s("button")))
        }
        "clipboard" => match input["text"].as_str() {
            Some(text) => ("Copied to the clipboard".into(), crate::set_clipboard(text).map(|()| json!("ok"))),
            None => ("Read the clipboard".into(), crate::clipboard_text().map(|t| json!(cut(&t)))),
        },
        "lock_screen" => {
            let result = Command::new("rundll32.exe").args(["user32.dll,LockWorkStation"]).spawn().map(|_| json!("ok"));
            ("Locked the PC".into(), result.map_err(|e| e.to_string()))
        }
        "run_powershell" => {
            let script = input["script"].as_str().unwrap_or_default().to_owned();
            let result = if confirm_detail(handle, "run this PowerShell script", &script) {
                powershell(&script, &[]).map(|out| json!(cut(&out)))
            } else {
                Err("The user said no".into())
            };
            ("Ran PowerShell".into(), result)
        }
        _ => return None,
    };
    // A step the user said no to did not happen: the activity log must not say it did.
    let (label, result) = done;
    let declined = matches!(&result, Err(e) if e.as_str() == "The user said no");
    Some((if declined { format!("Cancelled (you said no): {label}") } else { label }, result))
}

fn confirm_detail(handle: &AppHandle, what: &str, detail: &str) -> bool {
    // The window shows the question with the script under it; only the question is spoken.
    confirm(handle, &format!("{what}\n{detail}"))
}

fn cut(text: &str) -> String {
    if text.chars().count() <= MAX_OUTPUT {
        return text.to_owned();
    }
    let kept: String = text.chars().take(MAX_OUTPUT).collect();
    format!("{kept}\n… (cut)")
}

// PowerShell

/// Base64 of `bytes`: PowerShell's -EncodedCommand and the screenshot for Claude.
pub fn base64(bytes: &[u8]) -> String {
    const ABC: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = (chunk[0] as u32) << 16 | (*chunk.get(1).unwrap_or(&0) as u32) << 8 | *chunk.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(ABC[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// Runs `script` with `env` set; its output (stdout, then stderr) or why it failed.
pub fn powershell(script: &str, env: &[(&str, &str)]) -> Result<String, String> {
    let full = format!("$ProgressPreference='SilentlyContinue'; [Console]::OutputEncoding=[Text.Encoding]::UTF8\n{script}");
    let encoded: Vec<u8> = full.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let mut cmd = Command::new("powershell.exe");
    cmd.args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-EncodedCommand", &base64(&encoded)]);
    for (k, v) in env {
        cmd.env(k, v);
    }
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map_err(|e| format!("PowerShell: {e}"))?;
    // Read on other threads, or a full pipe would stall the script.
    let mut out = child.stdout.take().ok_or("no stdout")?;
    let mut err = child.stderr.take().ok_or("no stderr")?;
    let out = std::thread::spawn(move || {
        let mut b = vec![];
        let _ = out.read_to_end(&mut b);
        b
    });
    let err = std::thread::spawn(move || {
        let mut b = vec![];
        let _ = err.read_to_end(&mut b);
        b
    });
    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
            break status;
        }
        if started.elapsed() > PS_TIMEOUT {
            let _ = child.kill();
            return Err(format!("Stopped after {} s", PS_TIMEOUT.as_secs()));
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    let out = String::from_utf8_lossy(&out.join().unwrap_or_default()).trim().to_owned();
    let err = String::from_utf8_lossy(&err.join().unwrap_or_default()).trim().to_owned();
    if status.success() {
        Ok(if err.is_empty() { out } else { format!("{out}\n{err}") })
    } else {
        Err(if err.is_empty() { out } else { err })
    }
}

// Apps, sites, files

const OPEN_APP: &str = r#"
$want = $env:SK_NAME.ToLower()
$apps = Get-StartApps
$app = $apps | Where-Object { $_.Name.ToLower() -eq $want } | Select-Object -First 1
if (-not $app) { $app = $apps | Where-Object { $_.Name.ToLower().StartsWith($want) } | Sort-Object { $_.Name.Length } | Select-Object -First 1 }
if (-not $app) { $app = $apps | Where-Object { $_.Name.ToLower().Contains($want) } | Sort-Object { $_.Name.Length } | Select-Object -First 1 }
if (-not $app) {
  $words = $want.Split(' ', [StringSplitOptions]::RemoveEmptyEntries)
  $close = $apps | Where-Object { $n = $_.Name.ToLower(); ($words | Where-Object { $n.Contains($_) }).Count -gt 0 } | Select-Object -First 10 -ExpandProperty Name
  [Console]::Error.WriteLine("No app named '$($env:SK_NAME)'. Similar: $($close -join ', ')")
  exit 1
}
"$($app.AppID)`t$($app.Name)"
"#;

fn open_app(name: &str) -> Result<Value, String> {
    if name.is_empty() {
        return Err("No app name".into());
    }
    let found = powershell(OPEN_APP, &[("SK_NAME", name)])?;
    let (id, title) = found.trim().split_once('\t').ok_or_else(|| format!("Start menu search failed: {found}"))?;
    // Explorer, not Start-Process in the PowerShell: that one exits at once and the launch dies with it.
    explorer(&format!("shell:AppsFolder\\{id}"))?;
    Ok(json!(format!("Started {title}")))
}

/// Opens `target` as a double-click would: an app id, a web address, a file or a folder.
fn explorer(target: &str) -> Result<(), String> {
    Command::new("explorer.exe").arg(target).spawn().map(|_| ()).map_err(|e| format!("Explorer: {e}"))
}

/// Files that run a program: asked first.
const PROGRAMS: [&str; 10] = ["exe", "bat", "cmd", "ps1", "vbs", "msi", "js", "lnk", "scr", "com"];

fn open(handle: &AppHandle, target: &str) -> Result<Value, String> {
    let lower = target.to_lowercase();
    let web = ["http://", "https://", "mailto:"].iter().any(|p| lower.starts_with(p));
    if !web {
        let path = Path::new(target);
        if !path.exists() {
            return Err(format!("Not found: {target}. Give a full path or a web address."));
        }
        let ext = path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
        if PROGRAMS.contains(&ext.as_str()) && !confirm(handle, &format!("run {}", path.display())) {
            return Err("The user said no".into());
        }
    }
    explorer(target).map(|()| json!("ok"))
}

// Windows

struct Win {
    hwnd: HWND,
    title: String,
    exe: String,
}

impl Win {
    fn label(&self) -> String {
        format!("{} — {}", self.title, self.exe)
    }
}

fn title(hwnd: HWND) -> String {
    let mut buf = [0u16; 512];
    let n = unsafe { GetWindowTextW(hwnd, &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

fn foreground_title() -> String {
    title(unsafe { GetForegroundWindow() })
}

/// Visible app windows, Sidekick's own left out.
fn windows_list() -> Vec<Win> {
    let own = std::process::id();
    apps::app_windows()
        .into_iter()
        .filter(|(_, pid)| *pid != own)
        .map(|(hwnd, pid)| {
            let exe = apps::open(pid, windows::Win32::System::Threading::PROCESS_QUERY_LIMITED_INFORMATION)
                .and_then(|h| apps::image_path(&h))
                .map(|p| Path::new(&p).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default())
                .unwrap_or_default();
            Win { hwnd, title: title(hwnd), exe }
        })
        .collect()
}

fn find_window(want: &str) -> Result<Win, String> {
    let want = want.to_lowercase();
    let want = want.trim().trim_end_matches(".exe").to_owned();
    if want.is_empty() {
        return Err("No window named".into());
    }
    let all = windows_list();
    let titles: Vec<String> = all.iter().map(Win::label).collect();
    all.into_iter()
        .find(|w| w.title.to_lowercase().contains(&want) || w.exe.to_lowercase().trim_end_matches(".exe").contains(&want))
        .ok_or_else(|| format!("No window like “{want}”. Open: {}", titles.join("; ")))
}

fn focus(w: &Win) -> Result<Value, String> {
    unsafe {
        if IsIconic(w.hwnd).as_bool() {
            let _ = ShowWindow(w.hwnd, SW_RESTORE);
        }
        // Windows lets a process take the foreground only right after input: a lone Alt counts.
        keybd_event(0x12, 0, KEYBD_EVENT_FLAGS(0), 0);
        keybd_event(0x12, 0, KEYEVENTF_KEYUP, 0);
        let _ = SetForegroundWindow(w.hwnd);
    }
    std::thread::sleep(Duration::from_millis(150));
    if unsafe { GetForegroundWindow() } == w.hwnd {
        Ok(json!("ok"))
    } else {
        Err(format!("Windows did not let {} come to the front", w.title))
    }
}

// Keys and mouse

fn media(action: &str, times: i64) -> Result<Value, String> {
    let key: u8 = match action {
        "play_pause" => 0xB3,
        "next" => 0xB0,
        "previous" => 0xB1,
        "stop" => 0xB2,
        "volume_up" => 0xAF,
        "volume_down" => 0xAE,
        "mute" => 0xAD,
        _ => return Err(format!("Unknown action {action}")),
    };
    let times = if action.starts_with("volume") { times.clamp(1, 50) } else { 1 };
    for _ in 0..times {
        press(&[key]);
    }
    Ok(json!("ok"))
}

/// "ctrl+shift+t" -> virtual key codes, modifiers first.
fn parse_keys(keys: &str) -> Result<Vec<u8>, String> {
    keys.split('+')
        .map(|k| {
            let k = k.trim().to_lowercase();
            let code = match k.as_str() {
                "ctrl" | "control" => 0x11,
                "alt" => 0x12,
                "shift" => 0x10,
                "win" | "windows" | "meta" => 0x5B,
                "enter" | "return" => 0x0D,
                "tab" => 0x09,
                "esc" | "escape" => 0x1B,
                "space" => 0x20,
                "backspace" => 0x08,
                "delete" | "del" => 0x2E,
                "insert" => 0x2D,
                "home" => 0x24,
                "end" => 0x23,
                "pageup" => 0x21,
                "pagedown" => 0x22,
                "left" => 0x25,
                "up" => 0x26,
                "right" => 0x27,
                "down" => 0x28,
                _ if k.len() == 1 && k.chars().all(|c| c.is_ascii_alphanumeric()) => k.to_ascii_uppercase().as_bytes()[0],
                _ if k.starts_with('f') && k[1..].parse::<u8>().is_ok_and(|n| (1..=24).contains(&n)) => {
                    0x6F + k[1..].parse::<u8>().unwrap_or(1)
                }
                _ => return Err(format!("Unknown key “{k}”")),
            };
            Ok(code)
        })
        .collect()
}

/// Presses the keys together and lets them go in reverse order.
fn press(codes: &[u8]) {
    unsafe {
        for &c in codes {
            keybd_event(c, 0, KEYBD_EVENT_FLAGS(0), 0);
        }
        for &c in codes.iter().rev() {
            keybd_event(c, 0, KEYEVENTF_KEYUP, 0);
        }
    }
}

fn type_text(text: &str) -> Result<Value, String> {
    let mut inputs = vec![];
    for unit in text.replace("\r\n", "\n").encode_utf16() {
        // Enter is a key of its own, pressed with press_keys.
        if unit == '\n' as u16 {
            continue;
        }
        for flags in [KEYEVENTF_UNICODE, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP] {
            inputs.push(INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: VIRTUAL_KEY(0), wScan: unit, dwFlags: flags, time: 0, dwExtraInfo: 0 } },
            });
        }
    }
    let sent = unsafe { SendInput(&inputs, size_of::<INPUT>() as i32) };
    if sent as usize == inputs.len() {
        Ok(json!("ok"))
    } else {
        Err("Windows blocked the typing (is the window in front running as administrator?)".into())
    }
}

fn click_at(x: i64, y: i64, button: &str) -> Result<Value, String> {
    let (left, top, scale) = SHOT.lock().unwrap_or_else(|e| e.into_inner()).ok_or("Take a screenshot first")?;
    let (sx, sy) = (left + (x as f64 / scale).round() as i32, top + (y as f64 / scale).round() as i32);
    unsafe {
        SetCursorPos(sx, sy).map_err(|e| e.to_string())?;
        std::thread::sleep(Duration::from_millis(60));
        let (down, up) = if button == "right" {
            (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP)
        } else {
            (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP)
        };
        for _ in 0..if button == "double" { 2 } else { 1 } {
            mouse_event(down, 0, 0, 0, 0);
            mouse_event(up, 0, 0, 0, 0);
        }
    }
    Ok(json!("ok"))
}

// Screenshot

const SCREENSHOT: &str = r#"
Add-Type -AssemblyName System.Drawing, System.Windows.Forms
Add-Type -Name Dpi -Namespace SK -MemberDefinition '[DllImport("user32.dll")] public static extern bool SetProcessDPIAware(); [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();'
[void][SK.Dpi]::SetProcessDPIAware()
if ($env:SK_ALL -eq '1') { $b = [System.Windows.Forms.SystemInformation]::VirtualScreen }
else { $b = [System.Windows.Forms.Screen]::FromHandle([SK.Dpi]::GetForegroundWindow()).Bounds }
$full = New-Object System.Drawing.Bitmap $b.Width, $b.Height
$g = [System.Drawing.Graphics]::FromImage($full); $g.CopyFromScreen($b.Left, $b.Top, 0, 0, $full.Size); $g.Dispose()
$edge = [int]$env:SK_EDGE
$scale = [Math]::Min(1.0, $edge / [Math]::Max($b.Width, $b.Height))
$w = [int]($b.Width * $scale); $h = [int]($b.Height * $scale)
$small = New-Object System.Drawing.Bitmap $w, $h
$g = [System.Drawing.Graphics]::FromImage($small)
$g.InterpolationMode = [System.Drawing.Drawing2D.InterpolationMode]::HighQualityBicubic
$g.DrawImage($full, 0, 0, $w, $h); $g.Dispose()
$small.Save($env:SK_FILE, [System.Drawing.Imaging.ImageFormat]::Png)
"$($b.Left) $($b.Top) $scale $w $h"
"#;

fn screenshot(all: bool) -> Result<Value, String> {
    let file = std::env::temp_dir().join(format!("sidekick-shot-{}.png", std::process::id()));
    let file_s = file.to_string_lossy().into_owned();
    let env = [("SK_FILE", file_s.as_str()), ("SK_EDGE", &SHOT_EDGE.to_string()), ("SK_ALL", if all { "1" } else { "0" })];
    let out = powershell(SCREENSHOT, &env)?;
    let bytes = std::fs::read(&file).map_err(|e| e.to_string());
    let _ = std::fs::remove_file(&file);
    let bytes = bytes?;
    let nums: Vec<f64> = out.split_whitespace().filter_map(|n| n.replace(',', ".").parse().ok()).collect();
    let [left, top, scale, w, h] = nums[..] else { return Err(format!("Screenshot failed: {out}")) };
    *SHOT.lock().unwrap_or_else(|e| e.into_inner()) = Some((left as i32, top as i32, scale));
    Ok(json!([
        { "type": "image", "source": { "type": "base64", "media_type": "image/png", "data": base64(&bytes) } },
        { "type": "text", "text": format!("The screen, {w}×{h}. click_at takes points of this picture.") },
    ]))
}

// UI Automation

const UI_COMMON: &str = r#"
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes
$A = [System.Windows.Automation.AutomationElement]
$T = [System.Windows.Automation.TreeScope]
$want = $env:SK_WINDOW.ToLower()
$wins = $A::RootElement.FindAll($T::Children, [System.Windows.Automation.Condition]::TrueCondition)
$win = $wins | Where-Object { $_.Current.Name.ToLower().Contains($want) -or $_.Current.ClassName.ToLower() -eq $want } | Select-Object -First 1
if (-not $win) {
  $win = $wins | Where-Object { try { (Get-Process -Id $_.Current.ProcessId).ProcessName.ToLower().Contains($want) } catch { $false } } | Select-Object -First 1
}
if (-not $win) { [Console]::Error.WriteLine("No window like '$($env:SK_WINDOW)'"); exit 1 }
$all = $win.FindAll($T::Descendants, [System.Windows.Automation.Condition]::TrueCondition)
function Find-Control($name) {
  $n = $name.ToLower()
  $hit = $all | Where-Object { $_.Current.Name.ToLower() -eq $n -or $_.Current.AutomationId.ToLower() -eq $n } | Select-Object -First 1
  if (-not $hit) { $hit = $all | Where-Object { $_.Current.Name.ToLower().Contains($n) } | Select-Object -First 1 }
  if (-not $hit) { [Console]::Error.WriteLine("No control like '$name' in $($win.Current.Name)"); exit 1 }
  $hit
}
"#;

const UI_READ: &str = r#"
"Window: $($win.Current.Name)"
$useful = 'Button','Edit','Hyperlink','MenuItem','ListItem','TabItem','CheckBox','RadioButton','ComboBox','TreeItem','Text','Document','SplitButton','DataItem'
$n = 0
foreach ($e in $all) {
  $c = $e.Current
  $type = $c.ControlType.ProgrammaticName -replace '^ControlType\.', ''
  if (-not $c.Name -and -not $c.AutomationId) { continue }
  if ($useful -notcontains $type) { continue }
  if ($type -eq 'Text' -and $c.Name.Length -gt 120) { continue }
  $value = ''
  try { $vp = $e.GetCurrentPattern([System.Windows.Automation.ValuePattern]::Pattern); $value = ' = ' + $vp.Current.Value } catch {}
  "$type | $($c.Name)$(if ($c.AutomationId) { ' | id ' + $c.AutomationId })$value"
  $n++
  if ($n -ge 300) { '… more'; break }
}
"#;

const UI_CLICK: &str = r#"
$e = Find-Control $env:SK_NAME
$done = $false
foreach ($p in [System.Windows.Automation.InvokePattern]::Pattern, [System.Windows.Automation.SelectionItemPattern]::Pattern, [System.Windows.Automation.TogglePattern]::Pattern, [System.Windows.Automation.ExpandCollapsePattern]::Pattern) {
  $obj = $null
  if ($e.TryGetCurrentPattern($p, [ref]$obj)) {
    switch ($p.ProgrammaticName) {
      'InvokePatternIdentifiers.Pattern' { $obj.Invoke() }
      'SelectionItemPatternIdentifiers.Pattern' { $obj.Select() }
      'TogglePatternIdentifiers.Pattern' { $obj.Toggle() }
      'ExpandCollapsePatternIdentifiers.Pattern' { $obj.Expand() }
    }
    $done = $true; break
  }
}
if (-not $done) {
  Add-Type -Name Mouse -Namespace SK -MemberDefinition '[DllImport("user32.dll")] public static extern bool SetProcessDPIAware(); [DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y); [DllImport("user32.dll")] public static extern void mouse_event(int f, int x, int y, int d, int e);'
  [void][SK.Mouse]::SetProcessDPIAware()
  $r = $e.Current.BoundingRectangle
  [void][SK.Mouse]::SetCursorPos([int]($r.X + $r.Width / 2), [int]($r.Y + $r.Height / 2))
  Start-Sleep -Milliseconds 60
  [SK.Mouse]::mouse_event(2, 0, 0, 0, 0); [SK.Mouse]::mouse_event(4, 0, 0, 0, 0)
}
"Clicked '$($e.Current.Name)'"
"#;

const UI_SET: &str = r#"
$e = Find-Control $env:SK_NAME
$obj = $null
if (-not $e.TryGetCurrentPattern([System.Windows.Automation.ValuePattern]::Pattern, [ref]$obj)) {
  [Console]::Error.WriteLine("'$($e.Current.Name)' does not take text: focus it and use type_text"); exit 1
}
$obj.SetValue($env:SK_TEXT)
"Filled in '$($e.Current.Name)'"
"#;

fn ui(script: &str, env: &[(&str, &str)]) -> Result<String, String> {
    powershell(&format!("{UI_COMMON}\n{script}"), env).map(|out| cut(&out))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_matches_the_standard() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn key_combinations_parse() {
        assert_eq!(parse_keys("ctrl+shift+t").unwrap(), vec![0x11, 0x10, b'T']);
        assert_eq!(parse_keys("Alt + F4").unwrap(), vec![0x12, 0x73]);
        assert_eq!(parse_keys("enter").unwrap(), vec![0x0D]);
        assert!(parse_keys("ctrl+banana").is_err());
    }

    #[test]
    #[ignore = "runs PowerShell"]
    fn powershell_gets_inputs_from_the_environment() {
        let out = powershell("\"[$env:SK_X]\"", &[("SK_X", "a'; Remove-Item x; 'b")]).unwrap();
        assert_eq!(out, "[a'; Remove-Item x; 'b]");
    }
}

#[cfg(test)]
mod live {
    use super::*;

    #[test]
    #[ignore = "takes a screenshot"]
    fn screenshot_is_a_scaled_png() {
        let shot = screenshot(false).unwrap();
        let data = shot[0]["source"]["data"].as_str().unwrap();
        assert!(data.starts_with("iVBORw0KGgo"), "PNG");
        println!("{}", shot[1]["text"]);
        assert!(SHOT.lock().unwrap().is_some());
    }

    #[test]
    #[ignore = "reads the taskbar through UI Automation"]
    fn ui_read_lists_controls() {
        let out = ui(UI_READ, &[("SK_WINDOW", "shell_traywnd")]).unwrap();
        println!("{}", out.lines().take(12).collect::<Vec<_>>().join("\n"));
        assert!(out.contains("Button |"));
    }
}
