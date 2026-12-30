// SPDX-License-Identifier: AGPL-3.0-only
//! The icon in the system tray.

use crate::app::{App, Handle};
use app_core::tray::{self, Action, Entry, Mark};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use tauri::Manager;

#[derive(Clone, PartialEq)]
pub struct Icon {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// The app's mark, `size` pixels wide.
pub fn mark(size: u32) -> Icon {
    static MARK: OnceLock<Icon> = OnceLock::new();
    static SCALED: Mutex<Option<HashMap<u32, Icon>>> = Mutex::new(None);
    let full = MARK.get_or_init(|| {
        let image = tauri::include_image!("../../assets/controllers/opends5_mark.png");
        Icon { width: image.width(), height: image.height(), rgba: image.rgba().to_vec() }
    });
    let mut scaled = SCALED.lock().unwrap();
    scaled.get_or_insert_default().entry(size).or_insert_with(|| shrink(full, size)).clone()
}

/// Averages the pixels each new one covers, weighted by their opacity.
fn shrink(image: &Icon, size: u32) -> Icon {
    let mut rgba = Vec::with_capacity((size * size * 4) as usize);
    for y in 0..size {
        for x in 0..size {
            let span = |at: u32, length: u32| at * length / size..((at + 1) * length / size).max(at * length / size + 1);
            let (mut sum, mut opacity, mut count) = ([0u64; 3], 0u64, 0u64);
            for row in span(y, image.height) {
                for column in span(x, image.width) {
                    let at = ((row * image.width + column) * 4) as usize;
                    let alpha = u64::from(image.rgba[at + 3]);
                    for (sum, part) in sum.iter_mut().zip(&image.rgba[at..at + 3]) {
                        *sum += u64::from(*part) * alpha;
                    }
                    opacity += alpha;
                    count += 1;
                }
            }
            rgba.extend(sum.map(|part| part.checked_div(opacity).unwrap_or(0) as u8));
            rgba.push((opacity / count) as u8);
        }
    }
    Icon { width: size, height: size, rgba }
}

/// What the tray shows; only changes reach the desktop.
#[derive(Clone, PartialEq)]
pub struct Shown {
    tooltip: String,
    battery: Option<(u8, bool)>,
    menu: Vec<Entry>,
}

impl Shown {
    pub fn new(snapshot: &Value, vdsd: bool) -> Self {
        Self { tooltip: tray::tooltip(snapshot), battery: tray::battery(snapshot), menu: tray::menu(snapshot, vdsd) }
    }

    fn icons(&self, light: bool) -> Vec<Icon> {
        let size = tray::ICON_SIZE as u32;
        if let Some((percent, charging)) = self.battery {
            return vec![Icon { width: size, height: size, rgba: tray::battery_icon(percent, charging, light) }];
        }
        [16, 22, 32, 48].map(|size| {
            let mut icon = mark(size);
            if light {
                tray::darken(&mut icon.rgba);
            }
            icon
        }).into()
    }
}

fn run(app: &Handle, action: Action) {
    match action {
        Action::Open => crate::window::show_main(app),
        Action::Quit => crate::app::quit(app),
        Action::Bridge(name, args) => app.state::<App>().backend.send(move |core| {
            if let Err(error) = core.call(name, &args) {
                log::warn!("{name} from the tray failed: {error}");
            }
        }),
    }
}

#[cfg(target_os = "linux")]
pub use linux::Tray;

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use ksni::blocking::{Handle as Service, TrayMethods};
    use ksni::menu::{CheckmarkItem, RadioGroup, RadioItem, StandardItem, SubMenu};
    use ksni::{MenuItem, ToolTip};

    struct Item {
        app: Handle,
        shown: Shown,
    }

    fn entry(entry: &Entry) -> MenuItem<Item> {
        let Entry { label, enabled, mark, action, children } = entry.clone();
        if label.is_empty() {
            return MenuItem::Separator;
        }
        // Underscores would mark a shortcut.
        let label = label.replace('_', "__");
        if !children.is_empty() {
            return SubMenu { label, enabled, submenu: submenu(&children), ..Default::default() }.into();
        }
        let activate = Box::new(move |item: &mut Item| {
            if let Some(action) = action.clone() {
                run(&item.app, action);
            }
        });
        match mark {
            Mark::Check(checked) => CheckmarkItem { label, enabled, checked, activate, ..Default::default() }.into(),
            _ => StandardItem { label, enabled, activate, ..Default::default() }.into(),
        }
    }

    fn submenu(entries: &[Entry]) -> Vec<MenuItem<Item>> {
        if !entries.iter().all(|entry| matches!(entry.mark, Mark::Radio(_))) {
            return entries.iter().map(entry).collect();
        }
        let actions: Vec<_> = entries.iter().map(|entry| entry.action.clone()).collect();
        vec![RadioGroup {
            selected: entries.iter().position(|entry| entry.mark == Mark::Radio(true)).unwrap_or(usize::MAX),
            select: Box::new(move |item: &mut Item, index| {
                if let Some(action) = actions.get(index).cloned().flatten() {
                    run(&item.app, action);
                }
            }),
            options: entries.iter().map(|entry| RadioItem {
                label: entry.label.replace('_', "__"),
                enabled: entry.enabled,
                ..Default::default()
            }).collect(),
        }.into()]
    }

    impl ksni::Tray for Item {
        fn id(&self) -> String {
            "opends5".into()
        }

        fn title(&self) -> String {
            "OpenDS5".into()
        }

        fn tool_tip(&self) -> ToolTip {
            ToolTip { title: self.shown.tooltip.clone(), ..Default::default() }
        }

        fn icon_pixmap(&self) -> Vec<ksni::Icon> {
            self.shown.icons(false).into_iter().map(|icon| ksni::Icon {
                width: icon.width as i32,
                height: icon.height as i32,
                data: icon.rgba.as_chunks::<4>().0.iter().flat_map(|[r, g, b, a]| [*a, *r, *g, *b]).collect(),
            }).collect()
        }

        fn menu(&self) -> Vec<MenuItem<Self>> {
            self.shown.menu.iter().map(entry).collect()
        }

        fn activate(&mut self, _x: i32, _y: i32) {
            crate::window::show_main(&self.app);
        }
    }

    pub struct Tray(Service<Item>);

    impl Tray {
        pub fn new(app: &Handle, shown: Shown) -> app_core::Result<Self> {
            let item = Item { app: app.clone(), shown };
            // Also waits for desktops that start their tray later.
            Ok(Self(item.assume_sni_available(true).spawn()?))
        }

        pub fn show(&self, shown: Shown) {
            self.0.update(|item| item.shown = shown);
        }
    }
}

#[cfg(windows)]
pub use windows::Tray;

#[cfg(windows)]
mod windows {
    use super::*;
    use app_core::windows::programs::light_taskbar;
    use std::sync::Arc;
    use std::sync::mpsc::{RecvTimeoutError, Sender, channel};
    use std::thread;
    use std::time::Duration;
    use tauri::image::Image;
    use tauri::menu::{CheckMenuItem, IsMenuItem, Menu, MenuItem, PredefinedMenuItem, Submenu};
    use tauri::tray::{MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};
    use tauri::Wry;

    /// The taskbar's colors can change at any time.
    const THEME_CHECK: Duration = Duration::from_secs(3);
    const SIZE: u32 = 32;

    type Actions = Arc<Mutex<Vec<Action>>>;

    fn items(app: &Handle, entries: &[Entry], actions: &mut Vec<Action>) -> tauri::Result<Vec<Box<dyn IsMenuItem<Wry>>>> {
        entries.iter().map(|entry| -> tauri::Result<Box<dyn IsMenuItem<Wry>>> {
            if entry.label.is_empty() {
                return Ok(Box::new(PredefinedMenuItem::separator(app)?));
            }
            // A single one would mark a shortcut.
            let label = entry.label.replace('&', "&&");
            if !entry.children.is_empty() {
                let children = items(app, &entry.children, actions)?;
                let children: Vec<_> = children.iter().map(|item| &**item).collect();
                return Ok(Box::new(Submenu::with_items(app, label, entry.enabled, &children)?));
            }
            // The entry's place in `actions`, or something else without one.
            let mut id = format!("nothing {}", actions.len());
            if let Some(action) = &entry.action {
                id = actions.len().to_string();
                actions.push(action.clone());
            }
            let enabled = entry.enabled;
            Ok(match entry.mark {
                Mark::Check(checked) | Mark::Radio(checked) => {
                    Box::new(CheckMenuItem::with_id(app, id, label, enabled, checked, None::<&str>)?)
                }
                _ => Box::new(MenuItem::with_id(app, id, label, enabled, None::<&str>)?),
            })
        }).collect()
    }

    fn apply(app: &Handle, tray: &TrayIcon, shown: &Shown, light: bool, actions: &Actions) -> tauri::Result<()> {
        let icons = shown.icons(light);
        if let Some(icon) = icons.iter().find(|icon| icon.width == SIZE).or(icons.last()) {
            tray.set_icon(Some(Image::new(&icon.rgba, icon.width, icon.height)))?;
        }
        tray.set_tooltip(Some(&shown.tooltip))?;
        let mut new = Vec::new();
        let items = items(app, &shown.menu, &mut new)?;
        let items: Vec<_> = items.iter().map(|item| &**item).collect();
        let menu = Menu::with_items(app, &items)?;
        // Together, so that no click means another entry's action.
        let mut actions = actions.lock().unwrap();
        tray.set_menu(Some(menu))?;
        *actions = new;
        Ok(())
    }

    pub struct Tray(Sender<Shown>);

    impl Tray {
        pub fn new(app: &Handle, shown: Shown) -> app_core::Result<Self> {
            let actions = Actions::default();
            let chosen = actions.clone();
            let tray = TrayIconBuilder::new()
                .show_menu_on_left_click(false)
                .on_menu_event(move |app, event| {
                    let action = event.id().as_ref().parse().ok()
                        .and_then(|index: usize| chosen.try_lock().ok()?.get(index).cloned());
                    if let Some(action) = action {
                        run(app, action);
                    }
                })
                .on_tray_icon_event(|tray, event| {
                    let TrayIconEvent::Click { button, button_state, .. } = event else { return };
                    if button == MouseButton::Left && button_state == MouseButtonState::Up {
                        crate::window::show_main(tray.app_handle());
                    }
                });
            let mut light = light_taskbar();
            let tray = tray.icon(Image::new_owned(mark(SIZE).rgba, SIZE, SIZE)).build(app)?;
            let (sender, news) = channel();
            let app = app.clone();
            // Changes wait for the window's thread, which the caller must not.
            thread::spawn(move || {
                let mut shown = shown;
                loop {
                    if let Err(error) = apply(&app, &tray, &shown, light, &actions) {
                        log::warn!("The tray icon was not updated: {error}");
                    }
                    loop {
                        match news.recv_timeout(THEME_CHECK) {
                            Ok(new) => {
                                shown = news.try_iter().last().unwrap_or(new);
                                break;
                            }
                            Err(RecvTimeoutError::Disconnected) => return,
                            Err(RecvTimeoutError::Timeout) if light_taskbar() != light => {
                                light = !light;
                                break;
                            }
                            Err(RecvTimeoutError::Timeout) => {}
                        }
                    }
                }
            });
            Ok(Self(sender))
        }

        pub fn show(&self, shown: Shown) {
            // The thread only ends with the app.
            let _ = self.0.send(shown);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shrinks() {
        let pixels = [[255, 0, 0, 255], [0, 0, 0, 0], [255, 0, 0, 255], [0, 0, 0, 0]];
        let image = Icon { width: 2, height: 2, rgba: pixels.concat() };
        assert_eq!(shrink(&image, 1).rgba, [255, 0, 0, 127]);
        assert_eq!(mark(32).rgba.len(), 32 * 32 * 4);
    }
}
