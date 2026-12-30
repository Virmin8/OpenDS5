// SPDX-License-Identifier: AGPL-3.0-only
//! Notifications on the desktop.

use crate::app::Handle;
use std::thread;

/// `opens` shows the window when the notification is clicked.
pub fn show(app: &Handle, title: &str, body: &str, opens: bool) {
    let (app, title, body) = (app.clone(), title.to_owned(), body.to_owned());
    // The desktop can be slow to answer.
    thread::spawn(move || {
        if let Err(error) = send(&title, &body, opens.then_some(&app)) {
            log::warn!("The notification was not shown: {error}");
        }
    });
}

#[cfg(target_os = "linux")]
fn send(title: &str, body: &str, opens: Option<&Handle>) -> zbus::Result<()> {
    use std::collections::HashMap;
    use zbus::blocking::{Connection, MessageIterator};
    use zbus::zvariant::Value;
    const NAME: &str = "org.freedesktop.Notifications";
    const PATH: &str = "/org/freedesktop/Notifications";

    let bus = Connection::session()?;
    // Listens first, so that no click is missed.
    let rule = zbus::MatchRule::builder().msg_type(zbus::message::Type::Signal).interface(NAME)?.path(PATH)?.build();
    let signals = opens.map(|_| MessageIterator::for_match_rule(rule, &bus, None)).transpose()?;

    let icon = crate::tray::mark(128);
    let (width, height) = (icon.width as i32, icon.height as i32);
    // Size, bytes per line, opacity, bits per color, colors.
    let image = (width, height, width * 4, true, 8, 4, icon.rgba);
    let hints = HashMap::from([("image-data", Value::new(image)), ("desktop-entry", Value::new("opends5"))]);
    let actions: &[&str] = if opens.is_some() { &["default", "Open"] } else { &[] };
    let reply = bus.call_method(
        Some(NAME), PATH, Some(NAME), "Notify", &("OpenDS5", 0u32, "", title, body, actions, hints, -1i32),
    )?;
    let id: u32 = reply.body().deserialize()?;

    for signal in signals.into_iter().flatten() {
        let signal = signal?;
        let header = signal.header();
        let body = signal.body();
        match header.member().map(|member| member.as_str()) {
            Some("ActionInvoked") if body.deserialize::<(u32, String)>()?.0 == id => {
                opens.into_iter().for_each(crate::window::show_main);
                break;
            }
            Some("NotificationClosed") if body.deserialize::<(u32, u32)>()?.0 == id => break,
            _ => {}
        }
    }
    Ok(())
}

#[cfg(windows)]
fn send(title: &str, body: &str, opens: Option<&Handle>) -> tauri_winrt_notification::Result<()> {
    let mut toast = tauri_winrt_notification::Toast::new(crate::APP_ID).title(title).text1(body);
    if let Some(app) = opens.cloned() {
        toast = toast.on_activated(move |_| {
            crate::window::show_main(&app);
            Ok(())
        });
    }
    toast.show()
}
