//! Work apps: opened together by «Start work», closed together by «Finish work»; and starting
//! Sidekick with Windows.

use std::{
    collections::HashSet,
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::Command,
    thread,
    time::{Duration, Instant},
};

use serde::{Deserialize, Serialize};
use windows::{
    core::{BOOL, HSTRING, PWSTR},
    Win32::{
        Foundation::{CloseHandle, ERROR_SUCCESS, HANDLE, HWND, LPARAM, WPARAM},
        Storage::Packaging::Appx::GetApplicationUserModelId,
        System::{
            Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS},
            Registry::{RegDeleteKeyValueW, RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_SZ},
            Threading::{
                OpenProcess, QueryFullProcessImageNameW, TerminateProcess, PROCESS_NAME_WIN32,
                PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE,
            },
        },
        UI::WindowsAndMessaging::{
            EnumWindows, GetWindowLongPtrW, GetWindowTextLengthW, GetWindowThreadProcessId, IsWindowVisible, PostMessageW,
            GWL_EXSTYLE, WM_CLOSE, WS_EX_TOOLWINDOW,
        },
    },
};

/// Passed by Windows when Sidekick starts with it.
pub const AUTOSTART_FLAG: &str = "--autostart";
/// Where Sidekick used to start from: Windows starts these last, after a delay of several seconds.
const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const RUN_VALUE: &str = "Sidekick";
/// The Task Scheduler task that starts it at logon, before the Run key's apps.
const TASK: &str = "Sidekick";
/// How long apps get to close on their own before they are ended.
const CLOSE_GRACE: Duration = Duration::from_secs(5);

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const DETACHED_PROCESS: u32 = 0x0000_0008;

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct WorkApp {
    pub name: String,
    /// What to start: an .exe, or for a Store app the .exe it runs as (used to find it running).
    pub path: String,
    /// Store apps (the new Teams…) cannot be started from their .exe: they start by this id.
    #[serde(default)]
    pub app_id: Option<String>,
}

impl WorkApp {
    /// Running copies are found by .exe name: updates move some apps to a new folder.
    fn exe(&self) -> String {
        file_name(&self.path)
    }
}

fn file_name(path: &str) -> String {
    Path::new(path).file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default()
}

// Starting with Windows
//
// A logon task in Task Scheduler: it starts as soon as the user logs on, not after the Run key's
// delay, and at normal priority (a task's default is below normal). Before the taskbar is there the
// tray icon waits for it (the tray library adds it on TaskbarCreated).

/// Known after the first check: asking schtasks takes a moment and the settings are read often.
static AUTOSTART: std::sync::Mutex<Option<bool>> = std::sync::Mutex::new(None);

fn run_key_set() -> bool {
    unsafe {
        RegGetValueW(HKEY_CURRENT_USER, &HSTRING::from(RUN_KEY), &HSTRING::from(RUN_VALUE), RRF_RT_REG_SZ, None, None, None)
            == ERROR_SUCCESS
    }
}

fn schtasks(args: &[&str]) -> Result<(), String> {
    let out = Command::new("schtasks.exe").args(args).creation_flags(CREATE_NO_WINDOW).output().map_err(|e| e.to_string())?;
    if out.status.success() {
        return Ok(());
    }
    // schtasks writes in the console's code page: show what is readable.
    Err(String::from_utf8_lossy(&out.stderr).trim().to_owned())
}

pub fn autostart() -> bool {
    let mut known = AUTOSTART.lock().unwrap_or_else(|e| e.into_inner());
    *known.get_or_insert_with(|| schtasks(&["/Query", "/TN", TASK]).is_ok() || run_key_set())
}

fn xml_text(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

fn task_xml(exe: &Path) -> String {
    let user = format!("{}\\{}", std::env::var("USERDOMAIN").unwrap_or_default(), std::env::var("USERNAME").unwrap_or_default());
    let user = xml_text(user.trim_start_matches('\\'));
    format!(r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo><Description>Starts Sidekick when you log on.</Description></RegistrationInfo>
  <Triggers><LogonTrigger><Enabled>true</Enabled><UserId>{user}</UserId></LogonTrigger></Triggers>
  <Principals><Principal id="Author"><UserId>{user}</UserId><LogonType>InteractiveToken</LogonType><RunLevel>LeastPrivilege</RunLevel></Principal></Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <Priority>4</Priority>
  </Settings>
  <Actions Context="Author"><Exec><Command>{}</Command><Arguments>{AUTOSTART_FLAG}</Arguments></Exec></Actions>
</Task>
"#, xml_text(&exe.display().to_string()))
}

pub fn set_autostart(on: bool) -> Result<(), String> {
    let result = if on {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let file = std::env::temp_dir().join("sidekick-task.xml");
        // schtasks reads the file as UTF-16, with its byte order mark.
        let bytes: Vec<u8> = [0xFF, 0xFE].into_iter()
            .chain(task_xml(&exe).encode_utf16().flat_map(u16::to_le_bytes))
            .collect();
        std::fs::write(&file, bytes).map_err(|e| e.to_string())?;
        let done = schtasks(&["/Create", "/TN", TASK, "/XML", &file.display().to_string(), "/F"]);
        let _ = std::fs::remove_file(&file);
        done
    } else if schtasks(&["/Query", "/TN", TASK]).is_ok() {
        schtasks(&["/Delete", "/TN", TASK, "/F"])
    } else {
        Ok(())
    };
    result.map_err(|e| format!("Could not change autostart: {e}"))?;
    // The task replaces the old Run entry: two would start it twice.
    if run_key_set() {
        let error = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, &HSTRING::from(RUN_KEY), &HSTRING::from(RUN_VALUE)) };
        if error != ERROR_SUCCESS {
            return Err(format!("Could not change autostart: {}", windows::core::Error::from(error.to_hresult()).message()));
        }
    }
    *AUTOSTART.lock().unwrap_or_else(|e| e.into_inner()) = Some(on);
    Ok(())
}

/// Moves autostart from the Run key, where earlier versions put it, to the logon task.
pub fn move_autostart() {
    if run_key_set() {
        if let Err(e) = set_autostart(true) {
            eprintln!("{e}");
        }
    }
}

// Processes and windows

struct Process {
    pid: u32,
    path: String,
}

pub(crate) struct OwnedHandle(HANDLE);

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.0) };
    }
}

pub(crate) fn open(pid: u32, access: windows::Win32::System::Threading::PROCESS_ACCESS_RIGHTS) -> Option<OwnedHandle> {
    unsafe { OpenProcess(access, false, pid) }.ok().map(OwnedHandle)
}

/// The lower-case .exe name of a process, such as "ms-teams.exe".
pub(crate) fn exe_of(pid: u32) -> Option<String> {
    let process = open(pid, windows::Win32::System::Threading::PROCESS_QUERY_LIMITED_INFORMATION)?;
    image_path(&process).map(|p| file_name(&p))
}

pub(crate) fn image_path(process: &OwnedHandle) -> Option<String> {
    let mut buf = [0u16; 1024];
    let mut len = buf.len() as u32;
    unsafe { QueryFullProcessImageNameW(process.0, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len) }.ok()?;
    Some(String::from_utf16_lossy(&buf[..len as usize]))
}

fn app_id(process: &OwnedHandle) -> Option<String> {
    let mut buf = [0u16; 512];
    let mut len = buf.len() as u32;
    let error = unsafe { GetApplicationUserModelId(process.0, &mut len, Some(PWSTR(buf.as_mut_ptr()))) };
    (error == ERROR_SUCCESS).then(|| String::from_utf16_lossy(&buf[..len.saturating_sub(1) as usize]))
}

fn processes() -> Vec<Process> {
    let Ok(snap) = (unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }) else { return vec![] };
    let snap = OwnedHandle(snap);
    let mut entry = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
    let mut out = vec![];
    let mut ok = unsafe { Process32FirstW(snap.0, &mut entry) }.is_ok();
    while ok {
        let pid = entry.th32ProcessID;
        if let Some(path) = open(pid, PROCESS_QUERY_LIMITED_INFORMATION).and_then(|h| image_path(&h)) {
            out.push(Process { pid, path });
        }
        ok = unsafe { Process32NextW(snap.0, &mut entry) }.is_ok();
    }
    out
}

/// Visible top-level windows an app would show in the taskbar, with their process ids.
pub(crate) fn app_windows() -> Vec<(HWND, u32)> {
    unsafe extern "system" fn each(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let found = unsafe { &mut *(lparam.0 as *mut Vec<(HWND, u32)>) };
        let tool = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) } as u32 & WS_EX_TOOLWINDOW.0 != 0;
        if unsafe { IsWindowVisible(hwnd) }.as_bool() && !tool && unsafe { GetWindowTextLengthW(hwnd) } > 0 {
            let mut pid = 0;
            unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
            found.push((hwnd, pid));
        }
        BOOL(1)
    }
    let mut found: Vec<(HWND, u32)> = vec![];
    let _ = unsafe { EnumWindows(Some(each), LPARAM(&mut found as *mut _ as isize)) };
    found
}

/// Windows' own processes, never offered as work apps.
const SYSTEM: [&str; 6] =
    ["explorer.exe", "applicationframehost.exe", "textinputhost.exe", "systemsettings.exe", "shellexperiencehost.exe", "searchhost.exe"];

/// Apps with a window open now, to pick work apps from. Sidekick itself is left out.
pub fn open_apps() -> Vec<WorkApp> {
    let own = std::env::current_exe().map(|p| p.to_string_lossy().to_lowercase()).unwrap_or_default();
    let mut seen = HashSet::new();
    let mut apps = vec![];
    for (_, pid) in app_windows() {
        let Some(process) = open(pid, PROCESS_QUERY_LIMITED_INFORMATION) else { continue };
        let Some(path) = image_path(&process) else { continue };
        let exe = file_name(&path);
        if path.to_lowercase() == own || SYSTEM.contains(&exe.as_str()) || !seen.insert(exe) {
            continue;
        }
        apps.push(WorkApp { name: display_name(&path), path: launcher(&path), app_id: app_id(&process) });
    }
    apps.sort_by_key(|a| a.name.to_lowercase());
    apps
}

/// "chrome.exe" -> "Chrome", "ms-teams.exe" -> "Ms-teams".
pub(crate) fn display_name(path: &str) -> String {
    let stem = Path::new(path).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let mut chars = stem.chars();
    chars.next().map(|c| c.to_uppercase().chain(chars).collect()).unwrap_or_default()
}

/// Apps that update themselves (Slack, Discord…) run from `<root>\app-<version>\x.exe`, a folder an update
/// replaces; `<root>\x.exe` is the launcher that stays.
fn launcher(path: &str) -> String {
    let p = PathBuf::from(path);
    let versioned = p.parent().and_then(|d| d.file_name()).is_some_and(|d| d.to_string_lossy().starts_with("app-"));
    if versioned {
        if let (Some(root), Some(name)) = (p.parent().and_then(Path::parent), p.file_name()) {
            if root.join(name).is_file() {
                return root.join(name).to_string_lossy().into_owned();
            }
        }
    }
    path.to_owned()
}

// Start and finish

/// Opens the apps that are not running. Returns the names opened and the errors.
pub fn start(apps: &[WorkApp]) -> (Vec<String>, Vec<String>) {
    let running: HashSet<String> = processes().iter().map(|p| file_name(&p.path)).collect();
    let (mut opened, mut errors) = (vec![], vec![]);
    for app in apps.iter().filter(|a| !running.contains(&a.exe())) {
        let started = match &app.app_id {
            Some(id) => Command::new("explorer.exe").arg(format!(r"shell:AppsFolder\{id}")).creation_flags(CREATE_NO_WINDOW).spawn(),
            None => {
                let path = Path::new(&app.path);
                let mut cmd = Command::new(path);
                if let Some(dir) = path.parent() {
                    cmd.current_dir(dir);
                }
                // Not tied to Sidekick: the app stays when Sidekick quits.
                cmd.creation_flags(DETACHED_PROCESS).spawn()
            }
        };
        match started {
            Ok(_) => opened.push(app.name.clone()),
            Err(e) => errors.push(format!("{}: {e}", app.name)),
        }
    }
    (opened, errors)
}

/// Asks the apps' windows to close, then ends what is still running after `CLOSE_GRACE`
/// (apps that hide in the tray). Returns the names of the apps that were running.
pub fn finish(apps: &[WorkApp]) -> Vec<String> {
    let exes: HashSet<String> = apps.iter().map(WorkApp::exe).collect();
    let ours = |exe: &str| exes.contains(exe);
    let pids: HashSet<u32> = processes().into_iter().filter(|p| ours(&file_name(&p.path))).map(|p| p.pid).collect();
    let closed: Vec<String> = apps
        .iter()
        .filter(|a| processes().iter().any(|p| pids.contains(&p.pid) && file_name(&p.path) == a.exe()))
        .map(|a| a.name.clone())
        .collect();
    for (hwnd, pid) in app_windows() {
        if pids.contains(&pid) {
            let _ = unsafe { PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) };
        }
    }
    let started = Instant::now();
    let left = || -> Vec<u32> { processes().into_iter().filter(|p| pids.contains(&p.pid)).map(|p| p.pid).collect() };
    while !left().is_empty() && started.elapsed() < CLOSE_GRACE {
        thread::sleep(Duration::from_millis(300));
    }
    for pid in left() {
        if let Some(process) = open(pid, PROCESS_TERMINATE) {
            let _ = unsafe { TerminateProcess(process.0, 0) };
        }
    }
    closed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_exe_matching() {
        assert_eq!(display_name(r"C:\Program Files\Google\Chrome\Application\chrome.exe"), "Chrome");
        let app = WorkApp { name: "Slack".into(), path: r"C:\Users\u\AppData\Local\slack\slack.exe".into(), app_id: None };
        assert_eq!(app.exe(), "slack.exe");
        assert_eq!(file_name(r"C:\Users\u\AppData\Local\slack\app-4.41.105\Slack.exe"), "slack.exe");
    }

    /// Turns starting with Windows on and back to how it was:
    /// `cargo test apps::tests::real_autostart -- --ignored`.
    #[test]
    #[ignore]
    fn real_autostart() {
        let before = autostart();
        set_autostart(true).unwrap();
        assert!(autostart());
        set_autostart(false).unwrap();
        assert!(!autostart());
        set_autostart(before).unwrap();
    }

    /// Opens and closes Character Map, a harmless built-in app:
    /// `cargo test apps::tests::real_start_finish -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn real_start_finish() {
        let apps = [WorkApp { name: "Charmap".into(), path: r"C:\Windows\System32\charmap.exe".into(), app_id: None }];
        let (opened, errors) = start(&apps);
        assert_eq!((opened.as_slice(), errors.as_slice()), (["Charmap".to_owned()].as_slice(), [].as_slice()));
        thread::sleep(Duration::from_secs(2));
        // Already running: not opened twice.
        assert!(start(&apps).0.is_empty());
        let started = Instant::now();
        assert_eq!(finish(&apps), ["Charmap"]);
        println!("closed in {:?}", started.elapsed());
        assert!(!processes().iter().any(|p| file_name(&p.path) == "charmap.exe"));
    }

    /// Lists the apps with windows open now: `cargo test apps::tests::real_open_apps -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn real_open_apps() {
        for app in open_apps() {
            println!("{app:?}");
        }
    }
}

// Evening and shutdown

/// A string value under HKEY_CURRENT_USER, if it is there.
fn user_registry_string(key: &str, value: &str) -> Option<String> {
    let mut len: u32 = 0;
    let (k, v) = (HSTRING::from(key), HSTRING::from(value));
    unsafe {
        if RegGetValueW(HKEY_CURRENT_USER, &k, &v, RRF_RT_REG_SZ, None, None, Some(&mut len)) != ERROR_SUCCESS {
            return None;
        }
        let mut buf = vec![0u16; (len as usize).div_ceil(2)];
        if RegGetValueW(HKEY_CURRENT_USER, &k, &v, RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr().cast()), Some(&mut len))
            != ERROR_SUCCESS
        {
            return None;
        }
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        Some(String::from_utf16_lossy(&buf[..end]))
    }
}

/// The evening apps before the user picks any: Steam and Discord, where they are installed.
pub fn default_evening_apps() -> Vec<WorkApp> {
    let mut apps = vec![];
    if let Some(steam) = user_registry_string(r"Software\Valve\Steam", "SteamExe") {
        let steam = steam.replace('/', "\\");
        if Path::new(&steam).is_file() {
            apps.push(WorkApp { name: "Steam".into(), path: steam, app_id: None });
        }
    }
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        let discord = PathBuf::from(local).join("Discord").join("Discord.exe");
        if discord.is_file() {
            apps.push(WorkApp { name: "Discord".into(), path: discord.to_string_lossy().into_owned(), app_id: None });
        }
    }
    apps
}

/// The apps with a window open, but not Sidekick and not Windows itself: what "close everything" closes.
fn closable_windows() -> Vec<(HWND, u32, String)> {
    let own = std::process::id();
    app_windows()
        .into_iter()
        .filter(|(_, pid)| *pid != own)
        .filter_map(|(h, pid)| {
            let path = open(pid, PROCESS_QUERY_LIMITED_INFORMATION).and_then(|p| image_path(&p))?;
            let exe = file_name(&path);
            (!SYSTEM.contains(&exe.as_str()) && exe != "sidekick.exe").then(|| (h, pid, display_name(&path)))
        })
        .collect()
}

/// Asks every open app to close, the way its own close button does: an app with unsaved work can
/// still ask to save. Nothing is ended by force. `dry`: only says which. Returns their names.
pub fn close_all(dry: bool) -> Vec<String> {
    let windows = closable_windows();
    let mut names: Vec<String> = windows.iter().map(|(_, _, n)| n.clone()).collect();
    names.sort_by_key(|n| n.to_lowercase());
    names.dedup();
    if dry {
        return names;
    }
    for (hwnd, _, _) in &windows {
        let _ = unsafe { PostMessageW(Some(*hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) };
    }
    let started = Instant::now();
    while !closable_windows().is_empty() && started.elapsed() < Duration::from_secs(10) {
        thread::sleep(Duration::from_millis(400));
    }
    names
}

/// Turns the PC off in `seconds`, Windows' own way (apps still open may hold it with unsaved work).
pub fn shutdown_pc(seconds: u32) -> Result<(), String> {
    let out = Command::new("shutdown.exe")
        .args(["/s", "/t", &seconds.to_string(), "/c", "Sidekick is shutting the PC down. Say “stop” to cancel."])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| e.to_string())?;
    if out.status.success() { Ok(()) } else { Err(String::from_utf8_lossy(&out.stderr).trim().to_owned()) }
}

/// Calls off a shutdown that is counting down.
pub fn cancel_shutdown() -> bool {
    Command::new("shutdown.exe").arg("/a").creation_flags(CREATE_NO_WINDOW).status().is_ok_and(|s| s.success())
}

/// Apps that stay open in every mode (Telegram): opened with any list, never closed with one.
/// Before the user picks: Telegram, from the Microsoft Store or from telegram.org.
pub fn default_always_apps() -> Vec<WorkApp> {
    const STORE_PACKAGE: &str = "TelegramMessengerLLP.TelegramDesktop_t4vj0pshhgkwm";
    let mut apps = vec![];
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        if PathBuf::from(local).join("Packages").join(STORE_PACKAGE).is_dir() {
            apps.push(WorkApp {
                name: "Telegram".into(),
                path: "Telegram.exe".into(),
                app_id: Some(format!("{STORE_PACKAGE}!Telegram.TelegramDesktop.Store")),
            });
            return apps;
        }
    }
    if let Some(roaming) = std::env::var_os("APPDATA") {
        let exe = PathBuf::from(roaming).join("Telegram Desktop").join("Telegram.exe");
        if exe.is_file() {
            apps.push(WorkApp { name: "Telegram".into(), path: exe.to_string_lossy().into_owned(), app_id: None });
        }
    }
    apps
}

/// `list` and the always-open apps, each once: what to open.
pub fn with_always(list: &[WorkApp], always: &[WorkApp]) -> Vec<WorkApp> {
    let mut out = list.to_vec();
    for a in always {
        if !out.iter().any(|b| b.exe() == a.exe()) {
            out.push(a.clone());
        }
    }
    out
}

/// `list` without the always-open apps: what to close.
pub fn without_always(list: &[WorkApp], always: &[WorkApp]) -> Vec<WorkApp> {
    list.iter().filter(|a| !always.iter().any(|b| b.exe() == a.exe())).cloned().collect()
}

#[cfg(test)]
mod always_tests {
    use super::*;

    fn app(path: &str) -> WorkApp {
        WorkApp { name: display_name(path), path: path.into(), app_id: None }
    }

    #[test]
    fn always_open_apps_are_opened_and_never_closed() {
        let work = vec![app(r"C:\a\Code.exe"), app(r"C:\b\Telegram.exe")];
        let always = vec![app("Telegram.exe")];
        let open = with_always(&work, &always);
        assert_eq!(open.len(), 2);
        assert_eq!(with_always(&[app(r"D:\Steam\steam.exe")], &always).len(), 2);
        let close = without_always(&work, &always);
        assert_eq!(close.len(), 1);
        assert_eq!(close[0].name, "Code");
    }
}
