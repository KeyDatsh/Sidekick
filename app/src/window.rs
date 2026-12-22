//! Three windows, each with its own place and size, saved as `win.<label>` = "x,y,width,height":
//! - `tasks`: today's tasks, always shown, see-through and click-through;
//! - `control`: the Command Deck, with tasks, report, settings. Shown by the hotkey over the whole
//!   monitor the mouse is on, takes the keyboard; Esc hides it;
//! - `meeting`: subtitles and the pause card, see-through and click-through, shown while its page asks
//!   (a meeting runs or a pause phrase is on screen).
//!
//! `tasks` and `meeting` take the mouse only in layout mode, turned on from the settings: then they can be
//! moved and resized like the control window. All three are hidden from screen capture unless the user allows it.

use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering::Relaxed};

use tauri::{
    window::Color,
    AppHandle, Emitter, Manager, PhysicalPosition, PhysicalSize, WebviewUrl, WebviewWindow,
    WebviewWindowBuilder, WindowEvent,
};
use windows::Win32::{
    Foundation::HWND,
    UI::WindowsAndMessaging::{
        GetForegroundWindow, GetWindowDisplayAffinity, SetForegroundWindow, SetWindowDisplayAffinity,
        WDA_EXCLUDEFROMCAPTURE, WDA_NONE,
    },
};

use crate::App;

pub const TASKS: &str = "tasks";
pub const CONTROL: &str = "control";
pub const MEETING: &str = "meeting";
pub const ALL: [&str; 3] = [TASKS, CONTROL, MEETING];

/// Smallest sizes the user can resize them to, logical pixels.
const MIN_CONTROL: (f64, f64) = (420.0, 260.0);
const MIN_OVERLAY: (f64, f64) = (200.0, 80.0);

#[derive(Default)]
pub struct WindowState {
    /// The control window is shown.
    pub active: AtomicBool,
    /// Window that had focus before activation, restored on deactivation.
    previous: AtomicIsize,
    /// The see-through windows take the mouse, to be moved and resized.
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
        let (pos, size) = saved_rect(app, &window, label).unwrap_or_else(|| default_rect(app, &window, label));
        window.set_size(size)?;
        window.set_position(pos)?;
        save_rect(app, &window);
        let min = if label == CONTROL { MIN_CONTROL } else { MIN_OVERLAY };
        window.set_min_size(Some(tauri::Size::Logical(tauri::LogicalSize::new(min.0, min.1))))?;
        set_capture_visible(&window, visible)?;
        if label != CONTROL {
            window.set_ignore_cursor_events(true)?;
        }
        if label == TASKS {
            window.show()?;
        }
        let (handle, w) = (app.clone(), window.clone());
        window.on_window_event(move |event| {
            // The see-through windows move only in layout mode; the deck always fills its monitor.
            if w.label() != CONTROL && matches!(event, WindowEvent::Moved(_) | WindowEvent::Resized(_)) && w.is_visible().unwrap_or(false) {
                save_rect(&handle, &w);
            }
        });
    }
    Ok(())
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

/// First launch: the control window in the bottom right corner, the tasks above where the taskbar
/// is, the subtitles at the bottom middle. Before there were three windows, one window had `position`
/// and `size` (active) and `inactive_scale`: the control and tasks windows start from those.
fn default_rect(app: &AppHandle, window: &WebviewWindow, label: &str) -> (PhysicalPosition<i32>, PhysicalSize<u32>) {
    let monitor = window.primary_monitor().ok().flatten();
    let (m, area) = monitor
        .map(|m| (*m.position(), *m.size()))
        .unwrap_or((PhysicalPosition::new(0, 0), PhysicalSize::new(1920, 1080)));
    let share = |w: f64, h: f64| PhysicalSize::new((area.width as f64 * w) as u32, (area.height as f64 * h) as u32);
    let corner = |s: PhysicalSize<u32>| PhysicalPosition::new(
        m.x + area.width as i32 - s.width as i32 - 24,
        m.y + area.height as i32 - s.height as i32 - 72,
    );
    let old_size = setting(app, "size").and_then(|t| numbers::<2>(&t)).map(|[w, h]| PhysicalSize::new(w as u32, h as u32));
    let old_pos = setting(app, "position").and_then(|t| numbers::<2>(&t)).map(|[x, y]| PhysicalPosition::new(x as i32, y as i32));
    let scale = setting(app, "inactive_scale").and_then(|s| s.parse::<u32>().ok()).unwrap_or(100).clamp(30, 100);
    let old = |size: PhysicalSize<u32>| old_pos.map(|p| (p, size)).filter(|r| on_screen(window, *r));
    match label {
        CONTROL => {
            let size = old_size.unwrap_or(share(0.35, 0.35));
            old(size).unwrap_or((corner(size), size))
        }
        TASKS => {
            let size = old_size.map(|s| PhysicalSize::new(s.width * scale / 100, s.height * scale / 100))
                .unwrap_or(share(0.22, 0.22));
            // The old window shrank into the corner it was nearest to.
            match (old_size, old(size)) {
                (Some(full), Some((p, _))) => (pinned(window, p, full, size), size),
                _ => (corner(size), size),
            }
        }
        _ => {
            let size = share(0.42, 0.2);
            (PhysicalPosition::new(m.x + (area.width as i32 - size.width as i32) / 2, corner(size).y), size)
        }
    }
}

/// Where a window at `pos` of size `from` goes when it becomes `to`: the corner nearest the
/// screen's corner stays put.
fn pinned(window: &WebviewWindow, pos: PhysicalPosition<i32>, from: PhysicalSize<u32>, to: PhysicalSize<u32>) -> PhysicalPosition<i32> {
    let Some(monitor) = window.primary_monitor().ok().flatten() else { return pos };
    let (m, area) = (monitor.position(), monitor.size());
    let right = pos.x + from.width as i32 / 2 > m.x + area.width as i32 / 2;
    let bottom = pos.y + from.height as i32 / 2 > m.y + area.height as i32 / 2;
    PhysicalPosition::new(
        if right { pos.x + from.width as i32 - to.width as i32 } else { pos.x },
        if bottom { pos.y + from.height as i32 - to.height as i32 } else { pos.y },
    )
}

/// At launch the control window opens: marked before the pages load, so its page opens on the
/// start screen (an event sent now would come before the page listens). `set_active` then shows it.
pub fn open_at_launch(app: &AppHandle) {
    let state = app.state::<App>();
    let previous = unsafe { GetForegroundWindow() };
    state.window.previous.store(previous.0 as isize, Relaxed);
    state.window.active.store(true, Relaxed);
}

pub fn is_active(app: &AppHandle) -> bool {
    app.state::<App>().window.active.load(Relaxed)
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
        // Hidden until now (also at launch, when it was marked active early).
        if !window.is_visible().unwrap_or(false) {
            fill_monitor(app, &window);
        }
        let _ = window.set_focusable(true);
        let _ = window.show();
        let _ = window.set_focus();
    } else if was_active {
        // Give the keyboard back only if we still have it: the user may have clicked elsewhere.
        let ours = hwnd(&window).is_ok_and(|h| unsafe { GetForegroundWindow() } == h);
        let previous = state.window.previous.swap(0, Relaxed);
        let _ = window.hide();
        let _ = window.set_focusable(false);
        if ours && previous != 0 {
            let _ = unsafe { SetForegroundWindow(HWND(previous as _)) };
        }
        // Layout mode is set up from the control window: it ends with it.
        set_layout(app, false);
    }
    let _ = app.emit_to(CONTROL, "active", serde_json::json!({ "active": active, "view": view }));
}

/// The deck covers the work area (all but the taskbar) of the monitor the mouse is on.
fn fill_monitor(app: &AppHandle, window: &WebviewWindow) {
    let monitor = app
        .cursor_position()
        .ok()
        .and_then(|p| app.monitor_from_point(p.x, p.y).ok().flatten())
        .or_else(|| window.primary_monitor().ok().flatten());
    if let Some(m) = monitor {
        let area = m.work_area();
        let _ = window.set_position(area.position);
        let _ = window.set_size(area.size);
    }
}

/// Layout mode: the see-through windows take the mouse, can be moved and resized, and the meeting
/// window shows even without a meeting so it can be placed.
pub fn set_layout(app: &AppHandle, on: bool) {
    let state = app.state::<App>();
    if state.window.layout.swap(on, Relaxed) == on {
        return;
    }
    for label in [TASKS, MEETING] {
        if let Some(w) = app.get_webview_window(label) {
            let _ = w.set_ignore_cursor_events(!on);
            let _ = w.set_resizable(on);
        }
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
    // show() does not take the keyboard: the window is not focusable.
    let _ = if shown { w.show() } else { w.hide() };
}
