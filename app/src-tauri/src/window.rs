// SPDX-License-Identifier: AGPL-3.0-only
//! The main window: its size, scale and place, and what it is shown while
//! it is hidden in the tray.

use crate::app::{App, Handle};
use app_core::Result;
use app_core::window_state::{self, Rect, WindowState};
use std::sync::atomic::Ordering;
use std::time::Duration;
use tauri::webview::{Color, PageLoadEvent};
use tauri::{
    Emitter, LogicalPosition, LogicalSize, Manager, Monitor, WebviewUrl, WebviewWindow, WebviewWindowBuilder,
    WindowEvent,
};

pub const MAIN: &str = "main";
pub const SETUP: &str = "setup";
const BACKGROUND: Color = Color(0x0b, 0x10, 0x17, 0xff);
/// At 100% scale.
const MINIMUM: (f64, f64) = (1120.0, 630.0);
const SAVE_DELAY: Duration = Duration::from_millis(500);

fn minimum(scale_percent: f64) -> (f64, f64) {
    ((MINIMUM.0 * scale_percent / 100.0).round(), (MINIMUM.1 * scale_percent / 100.0).round())
}

/// Where windows can be, in the units the interface uses.
fn work_area(monitor: &Monitor) -> Rect {
    let (area, scale) = (monitor.work_area(), monitor.scale_factor());
    Rect {
        x: f64::from(area.position.x) / scale,
        y: f64::from(area.position.y) / scale,
        width: f64::from(area.size.width) / scale,
        height: f64::from(area.size.height) / scale,
    }
}

fn builder<'a>(app: &'a Handle, label: &str, page: &str) -> WebviewWindowBuilder<'a, tauri::Wry, Handle> {
    let shared = app.state::<App>();
    let builder = WebviewWindowBuilder::new(app, label, WebviewUrl::App(page.into()))
        .decorations(false)
        .background_color(BACKGROUND)
        .visible(false)
        .data_directory(shared.user_data.join("webview"))
        .initialization_script(shared.page_script());
    // Links open in the browser, never inside the app.
    builder.on_navigation(|url| {
        matches!(url.scheme(), "tauri" | "about" | "blob") || matches!(url.host_str(), Some("tauri.localhost" | "localhost"))
    })
}

fn bounds(window: &WebviewWindow) -> Result<Rect> {
    let scale = window.scale_factor()?;
    let position = window.outer_position()?.to_logical::<f64>(scale);
    let size = window.inner_size()?.to_logical::<f64>(scale);
    Ok(Rect { x: position.x, y: position.y, width: size.width, height: size.height })
}

pub fn open_main(app: &Handle, shown: bool) -> Result<()> {
    let shared = app.state::<App>();
    let scale = shared.scale();
    let minimum = minimum(scale);
    let saved = window_state::load(&shared.user_data);
    let area = app.primary_monitor()?.as_ref().map(work_area);
    let mut window = builder(app, MAIN, "index.html").title("OpenDS5").min_inner_size(minimum.0, minimum.1);
    let area_size = area.map_or((f64::MAX, f64::MAX), |area| (area.width, area.height));
    let (width, height) = window_state::default_size(scale, area_size, minimum);
    window = window.inner_size(width, height).center();
    if let Some(state) = &saved {
        let monitors = app.available_monitors()?;
        let areas: Vec<_> = monitors.iter().map(work_area).collect();
        // Back to the display it was on, if that is still there.
        let area = areas.iter().find(|area| state.bounds.touches(area)).copied().or(area);
        let bounds = area.map_or(state.bounds, |area| state.bounds.fit(area, minimum));
        window = window.inner_size(bounds.width, bounds.height).position(bounds.x, bounds.y);
        *shared.normal_bounds.lock().unwrap() = Some(bounds);
    }
    let maximized = saved.is_some_and(|state| state.maximized);
    let handle = app.clone();
    let window = window.on_page_load(move |window, load| {
        if load.event() == PageLoadEvent::Finished && !handle.state::<App>().loaded.swap(true, Ordering::Relaxed) {
            if let Err(error) = window.set_zoom(scale / 100.0) {
                log::warn!("Scaling the interface failed: {error}");
            }
            handle.state::<App>().maximize_when_shown.store(maximized, Ordering::Relaxed);
            if shown {
                show_main(&handle);
            }
        }
    }).build()?;
    let handle = app.clone();
    window.on_window_event(move |event| on_event(&handle, event));
    Ok(())
}

pub fn open_setup(app: &Handle) -> Result<()> {
    let window = builder(app, SETUP, "index.html?setup=1").title("OpenDS5 Setup")
        .inner_size(720.0, 520.0).resizable(false).center().visible(true).build()?;
    let handle = app.clone();
    window.on_window_event(move |event| {
        if matches!(event, WindowEvent::Destroyed) {
            handle.state::<App>().setup_closed(&handle);
        }
    });
    Ok(())
}

fn on_event(app: &Handle, event: &WindowEvent) {
    let shared = app.state::<App>();
    match event {
        WindowEvent::CloseRequested { api, .. } => {
            api.prevent_close();
            save_state(app);
            hide_main(app);
        }
        WindowEvent::Resized(_) | WindowEvent::Moved(_) => {
            if let Some(window) = app.get_webview_window(MAIN) {
                let maximized = window.is_maximized().unwrap_or(false);
                if shared.maximized.swap(maximized, Ordering::Relaxed) != maximized {
                    shared.emit(app, "window:maximizedChanged", maximized);
                }
            }
            save_state_soon(app);
        }
        _ => {}
    }
}

/// Once the window rests.
fn save_state_soon(app: &Handle) {
    let shared = app.state::<App>();
    let change = shared.window_changes.fetch_add(1, Ordering::Relaxed) + 1;
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let _ = tauri::async_runtime::spawn_blocking(|| std::thread::sleep(SAVE_DELAY)).await;
        if app.state::<App>().window_changes.load(Ordering::Relaxed) == change {
            save_state(&app);
        }
    });
}

fn save_state(app: &Handle) {
    let shared = app.state::<App>();
    let Some(window) = app.get_webview_window(MAIN) else { return };
    let maximized = window.is_maximized().unwrap_or(false);
    let mut normal = shared.normal_bounds.lock().unwrap();
    if !maximized && window.is_visible().unwrap_or(false) && let Ok(bounds) = bounds(&window) {
        *normal = Some(bounds);
    }
    let Some(bounds) = *normal else { return };
    if let Err(error) = window_state::save(&shared.user_data, &WindowState { bounds, maximized }) {
        log::warn!("Saving the window's place failed: {error}");
    }
}

pub fn show_main(app: &Handle) {
    let shared = app.state::<App>();
    let Some(window) = app.get_webview_window(MAIN) else { return };
    let show = || -> tauri::Result<()> {
        if window.is_minimized()? {
            window.unminimize()?;
        }
        if let Ok(bounds) = bounds(&window) {
            let monitors = window.available_monitors()?;
            if !monitors.is_empty() && !monitors.iter().any(|monitor| bounds.touches(&work_area(monitor))) {
                window.center()?;
            }
        }
        window.show()?;
        if shared.maximize_when_shown.swap(false, Ordering::Relaxed) {
            window.maximize()?;
        }
        window.set_focus()
    };
    if let Err(error) = show() {
        log::warn!("Showing the window failed: {error}");
    }
    shared.set_visible(app, true);
}

pub fn hide_main(app: &Handle) {
    if let Some(window) = app.get_webview_window(MAIN) {
        let _ = window.hide();
    }
    app.state::<App>().set_visible(app, false);
}

/// After the user chose another scale for the interface.
pub fn apply_scale(app: &Handle, scale_percent: f64) {
    let Some(window) = app.get_webview_window(MAIN) else { return };
    let minimum = minimum(scale_percent);
    let apply = || -> Result<()> {
        window.set_zoom(scale_percent / 100.0)?;
        window.set_min_size(Some(LogicalSize::new(minimum.0, minimum.1)))?;
        let Some(monitor) = window.current_monitor()? else { return Ok(()) };
        if window.is_maximized()? {
            return Ok(());
        }
        let area = work_area(&monitor);
        let size = bounds(&window)?.fit(area, minimum);
        window.set_size(LogicalSize::new(size.width, size.height))?;
        window.set_position(LogicalPosition::new(
            (area.x + (area.width - size.width) / 2.0).max(area.x),
            (area.y + (area.height - size.height) / 2.0).max(area.y),
        ))?;
        Ok(())
    };
    if let Err(error) = apply() {
        log::warn!("Scaling the interface failed: {error}");
    }
}

pub fn emit(app: &Handle, label: &str, event: &str, payload: impl serde::Serialize + Clone) {
    if let Err(error) = app.emit_to(label, event, payload) {
        log::warn!("Telling the interface about {event} failed: {error}");
    }
}
