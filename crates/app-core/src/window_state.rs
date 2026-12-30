// SPDX-License-Identifier: AGPL-3.0-only
//! Where the window was, and where it fits on the display now.

use serde_json::{Value, json};
use std::path::Path;

const FILE: &str = "window-state.json";
/// What a first launch opens at, at 100% scale.
const DEFAULT_SIZE: (f64, f64) = (1360.0, 860.0);

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WindowState {
    pub bounds: Rect,
    pub maximized: bool,
}

/// The size of a first launch: never below the minimum, and otherwise never
/// larger than the display.
pub fn default_size(scale_percent: f64, work_area: (f64, f64), minimum: (f64, f64)) -> (f64, f64) {
    let side = |size: f64, area: f64, minimum: f64| {
        crate::js::round(size * scale_percent / 100.0).min(area).max(minimum)
    };
    (side(DEFAULT_SIZE.0, work_area.0, minimum.0), side(DEFAULT_SIZE.1, work_area.1, minimum.1))
}

impl Rect {
    /// Moved and resized to fit the display.
    pub fn fit(self, area: Rect, minimum: (f64, f64)) -> Rect {
        use crate::js::round;
        let width = self.width.max(minimum.0).min(area.width);
        let height = self.height.max(minimum.1).min(area.height);
        Rect {
            x: round(self.x.min(area.x + area.width - width).max(area.x)),
            y: round(self.y.min(area.y + area.height - height).max(area.y)),
            width: round(width),
            height: round(height),
        }
    }

    pub fn touches(&self, area: &Rect) -> bool {
        self.x < area.x + area.width && self.x + self.width > area.x
            && self.y < area.y + area.height && self.y + self.height > area.y
    }
}

/// `None` when nothing usable was saved.
pub fn load(user_data: &Path) -> Option<WindowState> {
    let value: Value = serde_json::from_slice(&std::fs::read(user_data.join(FILE)).ok()?).ok()?;
    let number = |key: &str| value.get(key)?.as_f64();
    Some(WindowState {
        bounds: Rect { x: number("x")?, y: number("y")?, width: number("width")?, height: number("height")? },
        maximized: value.get("maximized") == Some(&Value::Bool(true)),
    })
}

pub fn save(user_data: &Path, state: &WindowState) -> std::io::Result<()> {
    let Rect { x, y, width, height } = state.bounds;
    let [x, y, width, height] = [x, y, width, height].map(|n| n as i64);
    let text = json!({ "x": x, "y": y, "width": width, "height": height, "maximized": state.maximized });
    crate::settings_store::write_file(&user_data.join(FILE), text.to_string().as_bytes())
}
