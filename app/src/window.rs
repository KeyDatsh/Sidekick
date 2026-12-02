//! The overlay window: hidden from screen capture unless the user allows it, click-through while inactive;
//! while active it can be moved by any empty spot and resized by its edges. Inactive, it can be smaller:
//! `inactive_scale` percent of the active size, pinned to the screen corner it is nearest to.
//! The saved `position` and `size` are always the active window's.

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

/// Share of the screen area the window takes until the user resizes it.
const SCREEN_SHARE: f64 = 1.0 / 8.0;
/// Smallest size the user can resize it to, logical pixels.
const MIN_SIZE: (f64, f64) = (420.0, 260.0);

#[derive(Default)]
pub struct WindowState {
    pub active: AtomicBool,
    /// Window that had focus before activation, restored on deactivation.
    previous: AtomicIsize,
}

fn hwnd(window: &WebviewWindow) -> tauri::Result<HWND> {
    Ok(HWND(window.hwnd()?.0 as _))
}

/// Excludes the window from every kind of capture, or, if the user asked for it in the settings,
/// lets screen sharing show it. The window must never be shown before this succeeds.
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

pub fn create(app: &AppHandle) -> Result<WebviewWindow, Box<dyn std::error::Error>> {
    let window = WebviewWindowBuilder::new(app, "main", WebviewUrl::App("index.html".into()))
        .title("Sidekick")
        .decorations(false)
        // Resizable only while active, see `set_active`.
        .resizable(false)
        .maximizable(false)
        .shadow(false)
        .skip_taskbar(true)
        .always_on_top(true)
        .focused(false)
        // Without WS_EX_NOACTIVATE from the start, show() steals the keyboard from the user's app.
        .focusable(false)
        .visible(false)
        .transparent(true)
        // No Acrylic: Windows draws it as solid grey while the window has no focus, and the
        // overlay never has it while inactive, so the opacity setting could not show through.
        .background_color(Color(0, 0, 0, 0))
        .build()?;

    let monitor = window.primary_monitor()?.ok_or("no monitor")?;
    let (area, scale) = (monitor.size(), SCREEN_SHARE.sqrt());
    let default = PhysicalSize::new(
        (area.width as f64 * scale) as u32,
        (area.height as f64 * scale) as u32,
    );
    let size = saved_size(app, area).unwrap_or(default);
    window.set_size(size)?;
    let corner = PhysicalPosition::new(
        monitor.position().x + area.width as i32 - size.width as i32 - 24,
        monitor.position().y + area.height as i32 - size.height as i32 - 72,
    );
    window.set_position(saved_position(app, &window).unwrap_or(corner))?;
    if saved_size(app, area).is_none() {
        app.state::<App>().db().set_setting("size", &format!("{},{}", size.width, size.height))?;
    }
    // It starts inactive; activating it brings the active size back.
    fit_size(app, &window, false);

    let visible = app.state::<App>().db().setting("show_in_capture").ok().flatten().as_deref() == Some("1");
    set_capture_visible(&window, visible)?;
    window.set_ignore_cursor_events(true)?;
    window.show()?;

    let handle = app.clone();
    window.on_window_event(move |event| {
        let app = handle.state::<App>();
        match event {
            WindowEvent::Moved(p) => {
                // Saved as where the active window's corner is, whichever size is showing.
                let p = if app.window.active.load(Relaxed) {
                    *p
                } else {
                    match (window_for(&handle), active_size(&handle)) {
                        (Some(w), Some(to)) => w.outer_size().map(|from| pinned(&w, *p, from, to)).unwrap_or(*p),
                        _ => *p,
                    }
                };
                let _ = app.db().set_setting("position", &format!("{},{}", p.x, p.y));
            }
            // Only the user resizes it, and only while active.
            WindowEvent::Resized(s) if app.window.active.load(Relaxed) && s.width > 0 && s.height > 0 => {
                let _ = app.db().set_setting("size", &format!("{},{}", s.width, s.height));
            }
            _ => {}
        }
    });
    Ok(window)
}

/// The size the user left it at, if it still fits the screen.
fn saved_size(app: &AppHandle, area: &PhysicalSize<u32>) -> Option<PhysicalSize<u32>> {
    let text = app.state::<App>().db().setting("size").ok()??;
    let (w, h) = text.split_once(',')?;
    let (w, h): (u32, u32) = (w.parse().ok()?, h.parse().ok()?);
    (w <= area.width && h <= area.height).then_some(PhysicalSize::new(w, h))
}

fn window_for(app: &AppHandle) -> Option<WebviewWindow> {
    app.get_webview_window("main")
}

fn active_size(app: &AppHandle) -> Option<PhysicalSize<u32>> {
    let text = app.state::<App>().db().setting("size").ok()??;
    let (w, h) = text.split_once(',')?;
    Some(PhysicalSize::new(w.parse().ok()?, h.parse().ok()?))
}

/// Inactive size, percent of the active one.
fn inactive_scale(app: &AppHandle) -> u32 {
    let saved = app.state::<App>().db().setting("inactive_scale").ok().flatten();
    saved.and_then(|s| s.parse().ok()).unwrap_or(100).clamp(30, 100)
}

/// Where a window at `pos` of size `from` goes when it becomes `to`: the corner nearest the
/// screen's corner stays put, so a window in the bottom right shrinks into that corner.
fn pinned(window: &WebviewWindow, pos: PhysicalPosition<i32>, from: PhysicalSize<u32>, to: PhysicalSize<u32>) -> PhysicalPosition<i32> {
    let Some(monitor) = window.current_monitor().ok().flatten() else { return pos };
    let (m, area) = (monitor.position(), monitor.size());
    let right = pos.x + from.width as i32 / 2 > m.x + area.width as i32 / 2;
    let bottom = pos.y + from.height as i32 / 2 > m.y + area.height as i32 / 2;
    PhysicalPosition::new(
        if right { pos.x + from.width as i32 - to.width as i32 } else { pos.x },
        if bottom { pos.y + from.height as i32 - to.height as i32 } else { pos.y },
    )
}

/// Gives the window its active or inactive size.
fn fit_size(app: &AppHandle, window: &WebviewWindow, active: bool) {
    let Some(full) = active_size(app) else { return };
    let target = if active {
        full
    } else {
        let scale = inactive_scale(app);
        PhysicalSize::new((full.width * scale / 100).max(200), (full.height * scale / 100).max(120))
    };
    let (Ok(pos), Ok(size)) = (window.outer_position(), window.outer_size()) else { return };
    // The smallest size the user may drag it to applies only while active.
    let _ = window.set_min_size(active.then_some(tauri::Size::Logical(tauri::LogicalSize::new(MIN_SIZE.0, MIN_SIZE.1))));
    if size != target {
        let to = pinned(window, pos, size, target);
        let _ = window.set_size(target);
        let _ = window.set_position(to);
    }
}

/// The saved position, unless that monitor is no longer there.
fn saved_position(app: &AppHandle, window: &WebviewWindow) -> Option<PhysicalPosition<i32>> {
    let text = app.state::<App>().db().setting("position").ok()??;
    let (x, y) = text.split_once(',')?;
    let (x, y): (i32, i32) = (x.parse().ok()?, y.parse().ok()?);
    let visible = window.available_monitors().ok()?.iter().any(|m| {
        let (p, s) = (m.position(), m.size());
        (p.x - 100..p.x + s.width as i32 - 100).contains(&x) && (p.y..p.y + s.height as i32 - 100).contains(&y)
    });
    visible.then_some(PhysicalPosition::new(x, y))
}

pub fn is_active(app: &AppHandle) -> bool {
    app.state::<App>().window.active.load(Relaxed)
}

/// `view` tells the page what to open; None keeps what was there.
pub fn set_active(app: &AppHandle, active: bool, view: Option<&str>) {
    let Some(window) = app.get_webview_window("main") else { return };
    let state = app.state::<App>();
    let was_active = state.window.active.swap(active, Relaxed);
    if active && !was_active {
        let previous = unsafe { GetForegroundWindow() };
        state.window.previous.store(previous.0 as isize, Relaxed);
    }
    let _ = window.set_ignore_cursor_events(!active);
    let _ = window.set_focusable(active);
    let _ = window.set_resizable(active);
    if active != was_active {
        fit_size(app, &window, active);
    }
    if active {
        let _ = window.set_focus();
    } else if was_active {
        // Give the keyboard back only if we still have it: the user may have clicked elsewhere.
        let ours = hwnd(&window).is_ok_and(|h| unsafe { GetForegroundWindow() } == h);
        let previous = state.window.previous.swap(0, Relaxed);
        if ours && previous != 0 {
            let _ = unsafe { SetForegroundWindow(HWND(previous as _)) };
        }
    }
    let _ = window.emit("active", serde_json::json!({ "active": active, "view": view }));
}
