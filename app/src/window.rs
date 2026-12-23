//! Three windows, all hidden from screen capture unless the user allows it:
//! - `tasks`: the Ambient HUD, a see-through, click-through column of pods (status, the assistant,
//!   protocols, reminders), docked to a corner of one monitor's work area (settings `hud_corner`,
//!   `hud_monitor`). It never takes the mouse or the keyboard;
//! - `control`: the Command Deck, with tasks, report, settings: an ordinary window, with a title bar,
//!   in the taskbar and Alt+Tab. It opens at launch where the user left it (maximised or not); the hotkey
//!   brings it to the front, or hides it when it is in front; ✕ hides it to the tray;
//! - `meeting`: subtitles and the pause card, see-through and click-through, shown while its page asks
//!   (a meeting runs or a pause phrase is on screen). It goes to the monitor of the call's window, at the
//!   place the user left it on its own monitor, saved as `win.meeting` = "x,y,width,height".
//!
//! `meeting` takes the mouse only in layout mode, turned on from the settings: then it can be moved and resized.

use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering::Relaxed};

use tauri::{
    window::Color,
    AppHandle, Emitter, Manager, Monitor, PhysicalPosition, PhysicalSize, WebviewUrl, WebviewWindow,
    WebviewWindowBuilder, WindowEvent,
};
use windows::Win32::{
    Foundation::{HWND, RECT},
    UI::WindowsAndMessaging::{
        GetForegroundWindow, GetWindowDisplayAffinity, GetWindowRect, IsIconic, SetForegroundWindow,
        SetWindowDisplayAffinity, WDA_EXCLUDEFROMCAPTURE, WDA_NONE,
    },
};

use crate::App;

pub const TASKS: &str = "tasks";
pub const CONTROL: &str = "control";
pub const MEETING: &str = "meeting";
pub const ALL: [&str; 3] = [TASKS, CONTROL, MEETING];

/// Smallest sizes the user can resize them to, logical pixels.
const MIN_CONTROL: (f64, f64) = (1000.0, 640.0);
/// Where the deck window was left: "x,y,width,height" when not maximised, and whether it was maximised.
const DECK_RECT: &str = "win.deck";
const DECK_MAX: &str = "win.deck.max";
/// The deck page's own background, so the window is never white while it loads.
const DECK_BACKGROUND: Color = Color(5, 10, 16, 255);
const MIN_OVERLAY: (f64, f64) = (200.0, 80.0);
/// Width of the HUD's column of pods, logical pixels.
const HUD_WIDTH: f64 = 420.0;
/// Apps whose window says which monitor the call is on.
const CALL_APPS: [&str; 6] = ["ms-teams.exe", "teams.exe", "zoom.exe", "slack.exe", "webex.exe", "skype.exe"];

#[derive(Default)]
pub struct WindowState {
    /// The control window is shown.
    pub active: AtomicBool,
    /// Window that had focus before activation, restored on deactivation.
    previous: AtomicIsize,
    /// The meeting window takes the mouse, to be moved and resized.
    pub layout: AtomicBool,
    /// The meeting page has something to show.
    meeting_wanted: AtomicBool,
}

fn hwnd(window: &WebviewWindow) -> tauri::Result<HWND> {
    Ok(HWND(window.hwnd()?.0 as _))
}

/// Excludes the window from every kind of capture, or, if the user asked for it in the settings,
/// lets screen sharing show it. A window must never be shown before this succeeds.
pub fn set_capture_visible(window: &WebviewWindow, visible: bool) -> Result<(), Box<dyn std::error::Error>> {
    let h = hwnd(window)?;
    let wanted = if visible { WDA_NONE } else { WDA_EXCLUDEFROMCAPTURE };
    let mut affinity = 0u32;
    unsafe {
        SetWindowDisplayAffinity(h, wanted)?;
        GetWindowDisplayAffinity(h, &mut affinity)?;
    }
    if affinity != wanted.0 {
        return Err("Windows did not change whether screen capture shows the window".into());
    }
    Ok(())
}

pub fn create(app: &AppHandle) -> Result<(), Box<dyn std::error::Error>> {
    let visible = app.state::<App>().db().setting("show_in_capture").ok().flatten().as_deref() == Some("1");
    for label in ALL {
        if label == CONTROL {
            create_deck(app, visible)?;
            continue;
        }
        let window = WebviewWindowBuilder::new(app, label, WebviewUrl::App("index.html".into()))
            .title("Sidekick")
            .decorations(false)
            .resizable(false)
            .maximizable(false)
            .shadow(false)
            .skip_taskbar(true)
            .always_on_top(true)
            .focused(false)
            // Without WS_EX_NOACTIVATE from the start, show() steals the keyboard from the user's app.
            .focusable(false)
            .visible(false)
            // The control window is opaque by its page; transparent here keeps its rounded corners.
            .transparent(true)
            // No Acrylic: Windows draws it as solid grey while the window has no focus, and the
            // see-through windows never have it, so the opacity setting could not show through.
            .background_color(Color(0, 0, 0, 0))
            .build()?;
        if label == TASKS {
            place_hud(app);
        } else {
            let (pos, size) = saved_rect(app, &window, label).unwrap_or_else(|| default_rect(&window, label));
            window.set_size(size)?;
            window.set_position(pos)?;
            save_rect(app, &window);
            window.set_min_size(Some(tauri::Size::Logical(tauri::LogicalSize::new(MIN_OVERLAY.0, MIN_OVERLAY.1))))?;
        }
        set_capture_visible(&window, visible)?;
        window.set_ignore_cursor_events(true)?;
        if label == TASKS {
            window.show()?;
        }
        let (handle, w) = (app.clone(), window.clone());
        window.on_window_event(move |event| match w.label() {
            // The meeting window moves only in layout mode.
            MEETING if matches!(event, WindowEvent::Moved(_) | WindowEvent::Resized(_)) && layout(&handle) => save_rect(&handle, &w),
            // A new monitor setup or scale: the HUD docks again.
            TASKS if matches!(event, WindowEvent::ScaleFactorChanged { .. }) => place_hud(&handle),
            _ => {}
        });
    }
    Ok(())
}

/// The deck: an ordinary window, opaque, with Windows' own title bar.
fn create_deck(app: &AppHandle, capture_visible: bool) -> Result<(), Box<dyn std::error::Error>> {
    let window = WebviewWindowBuilder::new(app, CONTROL, WebviewUrl::App("index.html".into()))
        .title("Sidekick")
        .decorations(true)
        .resizable(true)
        .maximizable(true)
        .minimizable(true)
        .shadow(true)
        .skip_taskbar(false)
        .always_on_top(false)
        .focused(false)
        .visible(false)
        .background_color(DECK_BACKGROUND)
        .min_inner_size(MIN_CONTROL.0, MIN_CONTROL.1)
        .build()?;
    match saved_deck_rect(app, &window) {
        Some((pos, size)) => {
            window.set_size(size)?;
            window.set_position(pos)?;
        }
        None => {
            let (pos, size) = default_deck_rect(&window);
            window.set_size(size)?;
            window.set_position(pos)?;
        }
    }
    if setting(app, DECK_MAX).as_deref() != Some("0") {
        window.maximize()?;
    }
    set_capture_visible(&window, capture_visible)?;
    let (handle, w) = (app.clone(), window.clone());
    window.on_window_event(move |event| match event {
        // ✕ hides it to the tray: Sidekick goes on listening and reminding. Quit is in the tray menu.
        WindowEvent::CloseRequested { api, .. } => {
            api.prevent_close();
            set_active(&handle, false, None);
        }
        WindowEvent::Moved(_) | WindowEvent::Resized(_) => save_deck_rect(&handle, &w),
        // The HUD stays on top of everything: while the deck is in front it would cover it, and shows the same.
        // Its page empties itself then; the window stays shown (a webview hidden and shown again may stop drawing).
        // Focus events can come out of order (the webview's own after the window's): what counts is whether
        // the deck is the foreground window, looked at now and once things have settled.
        WindowEvent::Focused(_) => {
            tell_hud(&handle);
            let handle = handle.clone();
            std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_millis(300));
                tell_hud(&handle);
            });
        }
        _ => {}
    });
    Ok(())
}

/// Tells the HUD whether the deck is in front (it empties itself then).
fn tell_hud(app: &AppHandle) {
    let Some(deck) = app.get_webview_window(CONTROL) else { return };
    let in_front = deck.is_visible().unwrap_or(false)
        && !deck.is_minimized().unwrap_or(false)
        && hwnd(&deck).is_ok_and(|h| unsafe { GetForegroundWindow() } == h);
    let _ = app.emit_to(TASKS, "deck_focus", in_front);
}

/// Remembers whether the deck is maximised, and its place when it is not (a maximised or minimised
/// window's size is not the one to restore).
fn save_deck_rect(app: &AppHandle, window: &WebviewWindow) {
    if window.is_minimized().unwrap_or(false) || !window.is_visible().unwrap_or(false) {
        return;
    }
    let max = window.is_maximized().unwrap_or(false);
    let state = app.state::<App>();
    let db = state.db();
    let _ = db.set_setting(DECK_MAX, if max { "1" } else { "0" });
    if max {
        return;
    }
    let (Ok(p), Ok(s)) = (window.outer_position(), window.outer_size()) else { return };
    if s.width > 0 && s.height > 0 {
        let _ = db.set_setting(DECK_RECT, &format!("{},{},{},{}", p.x, p.y, s.width, s.height));
    }
}

fn saved_deck_rect(app: &AppHandle, window: &WebviewWindow) -> Option<(PhysicalPosition<i32>, PhysicalSize<u32>)> {
    let [x, y, w, h] = numbers::<4>(&setting(app, DECK_RECT)?)?;
    let rect = (PhysicalPosition::new(x as i32, y as i32), PhysicalSize::new(w as u32, h as u32));
    on_screen(window, rect).then_some(rect)
}

/// First launch: 80% of the main monitor's work area, in its middle (shown maximised).
fn default_deck_rect(window: &WebviewWindow) -> (PhysicalPosition<i32>, PhysicalSize<u32>) {
    let Some(m) = primary(window) else { return (PhysicalPosition::new(80, 60), PhysicalSize::new(1600, 960)) };
    let area = m.work_area();
    let size = PhysicalSize::new(area.size.width * 4 / 5, area.size.height * 4 / 5);
    let pos = PhysicalPosition::new(
        area.position.x + (area.size.width - size.width) as i32 / 2,
        area.position.y + (area.size.height - size.height) as i32 / 2,
    );
    (pos, size)
}

fn save_rect(app: &AppHandle, window: &WebviewWindow) {
    let (Ok(p), Ok(s)) = (window.outer_position(), window.outer_size()) else { return };
    if s.width == 0 || s.height == 0 {
        return; // minimised
    }
    let key = format!("win.{}", window.label());
    let _ = app.state::<App>().db().set_setting(&key, &format!("{},{},{},{}", p.x, p.y, s.width, s.height));
}

fn numbers<const N: usize>(text: &str) -> Option<[i64; N]> {
    let parts: Vec<i64> = text.split(',').map(|n| n.trim().parse().ok()).collect::<Option<_>>()?;
    parts.try_into().ok()
}

fn setting(app: &AppHandle, key: &str) -> Option<String> {
    app.state::<App>().db().setting(key).ok().flatten()
}

/// The place the user left it at, unless that spot is no longer on a monitor.
fn saved_rect(app: &AppHandle, window: &WebviewWindow, label: &str) -> Option<(PhysicalPosition<i32>, PhysicalSize<u32>)> {
    let [x, y, w, h] = numbers::<4>(&setting(app, &format!("win.{label}"))?)?;
    let rect = (PhysicalPosition::new(x as i32, y as i32), PhysicalSize::new(w as u32, h as u32));
    on_screen(window, rect).then_some(rect)
}

fn on_screen(window: &WebviewWindow, (pos, size): (PhysicalPosition<i32>, PhysicalSize<u32>)) -> bool {
    window.available_monitors().is_ok_and(|ms| ms.iter().any(|m| {
        let (p, s) = (m.position(), m.size());
        size.width <= s.width && size.height <= s.height
            && (p.x - 100..p.x + s.width as i32 - 100).contains(&pos.x)
            && (p.y..p.y + s.height as i32 - 100).contains(&pos.y)
    }))
}

/// First launch: the subtitles at the bottom middle.
fn default_rect(window: &WebviewWindow, _label: &str) -> (PhysicalPosition<i32>, PhysicalSize<u32>) {
    let monitor = window.primary_monitor().ok().flatten();
    let (m, area) = monitor
        .map(|m| (*m.position(), *m.size()))
        .unwrap_or((PhysicalPosition::new(0, 0), PhysicalSize::new(1920, 1080)));
    let share = |w: f64, h: f64| PhysicalSize::new((area.width as f64 * w) as u32, (area.height as f64 * h) as u32);
    let corner = |s: PhysicalSize<u32>| PhysicalPosition::new(
        m.x + area.width as i32 - s.width as i32 - 24,
        m.y + area.height as i32 - s.height as i32 - 72,
    );
    let size = share(0.42, 0.2);
    (PhysicalPosition::new(m.x + (area.width as i32 - size.width as i32) / 2, corner(size).y), size)
}

fn primary(window: &WebviewWindow) -> Option<Monitor> {
    window.primary_monitor().ok().flatten()
}

/// The monitor chosen for the HUD, by name; the main one when it is not set or not connected.
fn hud_monitor(app: &AppHandle, window: &WebviewWindow) -> Option<Monitor> {
    let wanted = setting(app, "hud_monitor").unwrap_or_default();
    if !wanted.is_empty() {
        let found = window.available_monitors().ok()?.into_iter().find(|m| m.name().is_some_and(|n| *n == wanted));
        if found.is_some() {
            return found;
        }
    }
    primary(window)
}

/// The names of the monitors, for the setting.
pub fn monitors(app: &AppHandle) -> Vec<String> {
    let Some(w) = app.get_webview_window(TASKS) else { return vec![] };
    w.available_monitors().unwrap_or_default().iter().filter_map(|m| m.name().cloned()).collect()
}

/// Docks the HUD's column to its corner: the full height of the work area, on the left or right edge.
/// Its page stacks the pods from the top or the bottom.
pub fn place_hud(app: &AppHandle) {
    let Some(window) = app.get_webview_window(TASKS) else { return };
    let Some(monitor) = hud_monitor(app, &window) else { return };
    let corner = setting(app, "hud_corner").unwrap_or_else(|| "top-right".into());
    let area = monitor.work_area();
    let width = ((HUD_WIDTH * monitor.scale_factor()) as u32).min(area.size.width);
    let x = if corner.ends_with("left") { area.position.x } else { area.position.x + area.size.width as i32 - width as i32 };
    let _ = window.set_size(PhysicalSize::new(width, area.size.height));
    let _ = window.set_position(PhysicalPosition::new(x, area.position.y));
}

/// The monitor of the first visible call app window (Teams, Zoom…), if one is open.
fn call_monitor(window: &WebviewWindow) -> Option<Monitor> {
    for (h, pid) in crate::apps::app_windows() {
        let exe = crate::apps::exe_of(pid).unwrap_or_default();
        if !CALL_APPS.contains(&exe.as_str()) || unsafe { IsIconic(h) }.as_bool() {
            continue;
        }
        let mut r = RECT::default();
        if unsafe { GetWindowRect(h, &mut r) }.is_ok() {
            let (x, y) = (((r.left + r.right) / 2) as f64, ((r.top + r.bottom) / 2) as f64);
            if let Ok(Some(m)) = window.monitor_from_point(x, y) {
                return Some(m);
            }
        }
    }
    None
}

/// The subtitles go to the call's monitor, at the same place as on the monitor the user left them on.
fn follow_call(window: &WebviewWindow) {
    let Some(target) = call_monitor(window) else { return };
    let (Ok(pos), Ok(size)) = (window.outer_position(), window.outer_size()) else { return };
    let centre = (pos.x as f64 + size.width as f64 / 2.0, pos.y as f64 + size.height as f64 / 2.0);
    let Some(current) = window.monitor_from_point(centre.0, centre.1).ok().flatten().or_else(|| primary(window)) else { return };
    if current.position() == target.position() {
        return;
    }
    let (from, to) = (current.work_area(), target.work_area());
    // The same share of the work area, from its top-left corner; never bigger than it.
    let fx = (pos.x - from.position.x) as f64 / from.size.width.max(1) as f64;
    let fy = (pos.y - from.position.y) as f64 / from.size.height.max(1) as f64;
    let w = size.width.min(to.size.width);
    let h = size.height.min(to.size.height);
    let x = (to.position.x + (fx * to.size.width as f64) as i32).min(to.position.x + to.size.width as i32 - w as i32);
    let y = (to.position.y + (fy * to.size.height as f64) as i32).min(to.position.y + to.size.height as i32 - h as i32);
    let _ = window.set_size(PhysicalSize::new(w, h));
    let _ = window.set_position(PhysicalPosition::new(x.max(to.position.x), y.max(to.position.y)));
}

/// At launch the control window opens: marked before the pages load, so its page opens on the
/// start screen (an event sent now would come before the page listens). `set_active` then shows it.
pub fn open_at_launch(app: &AppHandle) {
    let state = app.state::<App>();
    let previous = unsafe { GetForegroundWindow() };
    state.window.previous.store(previous.0 as isize, Relaxed);
    state.window.active.store(true, Relaxed);
}

/// The hotkey: brings the deck to the front, or hides it to the tray when it already is in front.
pub fn toggle(app: &AppHandle) {
    let Some(window) = app.get_webview_window(CONTROL) else { return };
    let in_front = window.is_visible().unwrap_or(false)
        && !window.is_minimized().unwrap_or(false)
        && hwnd(&window).is_ok_and(|h| unsafe { GetForegroundWindow() } == h);
    set_active(app, !in_front, None);
}

/// Shows the control window and gives it the keyboard, or hides it.
/// `view` tells its page what to open; None keeps what was there.
pub fn set_active(app: &AppHandle, active: bool, view: Option<&str>) {
    let Some(window) = app.get_webview_window(CONTROL) else { return };
    let state = app.state::<App>();
    let was_active = state.window.active.swap(active, Relaxed);
    if active {
        if !was_active {
            let previous = unsafe { GetForegroundWindow() };
            state.window.previous.store(previous.0 as isize, Relaxed);
        }
        let _ = window.show();
        if window.is_minimized().unwrap_or(false) {
            let _ = window.unminimize();
        }
        let _ = window.set_focus();
    } else if was_active {
        // Give the keyboard back only if we still have it: the user may have clicked elsewhere.
        let ours = hwnd(&window).is_ok_and(|h| unsafe { GetForegroundWindow() } == h);
        let previous = state.window.previous.swap(0, Relaxed);
        let _ = window.hide();
        if ours && previous != 0 {
            let _ = unsafe { SetForegroundWindow(HWND(previous as _)) };
        }
        let _ = app.emit_to(TASKS, "deck_focus", false);
        // Layout mode is set up from the control window: it ends with it.
        set_layout(app, false);
    }
    let _ = app.emit_to(CONTROL, "active", serde_json::json!({ "active": active, "view": view }));
}

/// Layout mode: the meeting window takes the mouse, can be moved and resized, and shows even without
/// a meeting so it can be placed. The HUD docks to its corner instead (Config).
pub fn set_layout(app: &AppHandle, on: bool) {
    let state = app.state::<App>();
    if state.window.layout.swap(on, Relaxed) == on {
        return;
    }
    if let Some(w) = app.get_webview_window(MEETING) {
        let _ = w.set_ignore_cursor_events(!on);
        let _ = w.set_resizable(on);
    }
    show_meeting(app);
    let _ = app.emit("layout", serde_json::json!({ "on": on }));
}

pub fn layout(app: &AppHandle) -> bool {
    app.state::<App>().window.layout.load(Relaxed)
}

/// The meeting page says whether it has something to show.
pub fn want_meeting(app: &AppHandle, wanted: bool) {
    app.state::<App>().window.meeting_wanted.store(wanted, Relaxed);
    show_meeting(app);
}

fn show_meeting(app: &AppHandle) {
    let Some(w) = app.get_webview_window(MEETING) else { return };
    let state = app.state::<App>();
    let shown = state.window.meeting_wanted.load(Relaxed) || state.window.layout.load(Relaxed);
    let layout = state.window.layout.load(Relaxed);
    if shown && !layout && !w.is_visible().unwrap_or(false) {
        follow_call(&w);
    }
    // show() does not take the keyboard: the window is not focusable.
    let _ = if shown { w.show() } else { w.hide() };
}
