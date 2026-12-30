// SPDX-License-Identifier: AGPL-3.0-only
//! Which programs play sound.

use super::endpoints;
use super::programs::{self, App};
use crate::Result;
use crate::settings::AppSession;
use crate::sound::Session;
use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};
use windows::Win32::Media::Audio::{
    AudioSessionStateActive, AudioSessionStateExpired, IAudioSessionControl2, IAudioSessionManager2, IMMDevice,
    eRender,
};
use windows::Win32::System::Com::{CLSCTX_ALL, CoTaskMemFree};
use windows::Win32::Foundation::S_OK;
use windows::core::{Interface, PWSTR};

/// What stays the same for a program while the app runs.
#[derive(Clone, Default)]
struct Known {
    app: Option<App>,
    description: Option<String>,
    icon: Option<String>,
}

fn known(path: &str, process: &std::os::windows::io::OwnedHandle) -> Known {
    static KNOWN: Mutex<Option<HashMap<String, Known>>> = Mutex::new(None);
    let mut all = KNOWN.lock().unwrap_or_else(PoisonError::into_inner);
    all.get_or_insert_default().entry(path.to_lowercase()).or_insert_with(|| {
        let app = programs::store_app(process);
        let icon = app.as_ref().and_then(|app| app.icon.clone()).or_else(|| programs::icon(path));
        Known { app, description: programs::description(path), icon }
    }).clone()
}

fn taken(text: windows::core::Result<PWSTR>) -> Option<String> {
    let text = text.ok().filter(|text| !text.is_null())?;
    // SAFETY: Windows hands over the text, which ends with a zero.
    let copy = unsafe { text.to_string() };
    // SAFETY: it is not used after this.
    unsafe { CoTaskMemFree(Some(text.0.cast())) };
    copy.ok().filter(|text| !text.trim().is_empty())
}

fn file_name(path: &str) -> &str {
    path.rsplit('\\').next().unwrap_or(path)
}

fn session(control: &IAudioSessionControl2, endpoint: &str) -> Option<Session> {
    // SAFETY: plain calls of a valid object, here and below.
    let process_id = unsafe { control.GetProcessId() }.ok().filter(|id| *id > 0)?;
    if unsafe { control.IsSystemSoundsSession() } == S_OK {
        return None;
    }
    let process = programs::open(process_id);
    let path = process.as_ref().and_then(programs::path);
    let known = process.as_ref().zip(path.as_ref()).map(|(process, path)| known(path, process)).unwrap_or_default();
    let executable = path.as_deref().map(|path| file_name(path).to_owned());
    let own_name = || programs::resource_text(&taken(unsafe { control.GetDisplayName() })?);
    let stem = || Some(executable.as_deref()?.rsplit_once('.')?.0.to_owned());
    let state = unsafe { control.GetState() }.ok()?;
    Some(Session {
        process_id: process_id.into(),
        display_name: known.app.and_then(|app| app.name)
            .or_else(own_name)
            .or(known.description)
            .or_else(|| programs::window_title(process_id))
            .or_else(stem)
            .unwrap_or_else(|| format!("Process {process_id}")),
        executable_name: executable,
        process_path: path,
        icon_path: None,
        icon_data_url: known.icon,
        session_identifier: taken(unsafe { control.GetSessionIdentifier() }),
        session_instance_identifier: taken(unsafe { control.GetSessionInstanceIdentifier() }),
        state: match state {
            state if state == AudioSessionStateActive => "active",
            state if state == AudioSessionStateExpired => "expired",
            _ => "inactive",
        },
        endpoint_name: endpoint.into(),
        is_selected: false,
    })
}

fn sessions_on(device: &IMMDevice, name: &str) -> Result<Vec<Session>> {
    // SAFETY: plain calls of valid objects.
    unsafe {
        let manager: IAudioSessionManager2 = device.Activate(CLSCTX_ALL, None)?;
        let list = manager.GetSessionEnumerator()?;
        let controls = (0..list.GetCount()?).filter_map(|index| list.GetSession(index).ok()?.cast().ok());
        Ok(controls.filter_map(|control| session(&control, name)).collect())
    }
}

/// One for each program, the ones that play now first.
fn tidy(sessions: Vec<Session>) -> Vec<Session> {
    let mut programs: HashMap<String, Session> = HashMap::new();
    for session in sessions {
        let key = session.process_path.as_ref().map_or_else(|| session.process_id.to_string(), |path| path.to_lowercase());
        let better = programs.get(&key).is_none_or(|other| other.state != "active" && session.state == "active");
        if better {
            programs.insert(key, session);
        }
    }
    let mut programs: Vec<_> = programs.into_values().collect();
    programs.sort_by_cached_key(|session| {
        (session.state != "active", session.display_name.to_lowercase(), session.process_id)
    });
    programs
}

pub fn sessions() -> Result<Vec<Session>> {
    let mut sessions = Vec::new();
    for (device, name) in endpoints::devices(&endpoints::enumerator()?, eRender)? {
        match sessions_on(&device, &name) {
            Ok(found) => sessions.extend(found),
            Err(error) => log::info!("The programs that play on {name} are unknown: {error}"),
        }
    }
    Ok(tidy(sessions))
}

/// The process of a program that was chosen earlier and may have restarted.
pub(super) fn find_process(app: &AppSession) -> Option<u32> {
    let same = |wanted: &Option<String>, actual: Option<&str>| {
        wanted.as_deref().filter(|wanted| !wanted.is_empty())
            .zip(actual).map(|(wanted, actual)| wanted.eq_ignore_ascii_case(actual))
    };
    let is_it = |path: Option<&str>, name: Option<&str>| {
        let path_matches = same(&app.process_path, path);
        path_matches != Some(false) && same(&app.executable_name, name) != Some(false)
    };
    let chosen = u32::try_from(app.process_id).ok().filter(|id| *id > 0);
    let still_there = chosen.filter(|id| {
        let path = programs::open(*id).map(|process| programs::path(&process));
        path.is_some_and(|path| is_it(path.as_deref(), path.as_deref().map(file_name)))
    });
    let unnamed = |text: &Option<String>| text.as_deref().is_none_or(str::is_empty);
    if still_there.is_some() || unnamed(&app.process_path) && unnamed(&app.executable_name) {
        return still_there;
    }
    // A program can have several processes; the one with sound is right.
    let playing = sessions().unwrap_or_default().into_iter().find(|session| {
        same(&app.process_path, session.process_path.as_deref()) == Some(true)
            || same(&app.executable_name, session.executable_name.as_deref()) == Some(true)
    });
    playing.and_then(|session| u32::try_from(session.process_id).ok()).or_else(|| {
        programs::list().ok()?.into_iter().find(|(id, name)| {
            let name_fits = unnamed(&app.executable_name) || same(&app.executable_name, Some(name)) == Some(true);
            let path = || programs::open(*id).as_ref().and_then(programs::path);
            name_fits && (unnamed(&app.process_path) && !unnamed(&app.executable_name)
                || same(&app.process_path, path().as_deref()) == Some(true))
        }).map(|(id, _)| id)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_this_process_again() {
        let path = std::env::current_exe().unwrap().to_string_lossy().into_owned();
        let app = |process_id: u64, path: &str| AppSession {
            process_id,
            display_name: None,
            executable_name: Some(file_name(path).into()),
            process_path: Some(path.into()),
            session_identifier: None,
            session_instance_identifier: None,
        };
        let own = std::process::id();
        assert_eq!(find_process(&app(own.into(), &path)), Some(own));
        assert_eq!(find_process(&app(3, &path)), Some(own));
        assert_eq!(find_process(&app(own.into(), r"C:\other.exe")), None);
    }

    #[test]
    fn one_entry_for_each_program() {
        let session = |id: u64, path: Option<&str>, name: &str, state: &'static str| Session {
            process_id: id,
            display_name: name.into(),
            executable_name: None,
            process_path: path.map(str::to_owned),
            icon_path: None,
            icon_data_url: None,
            session_identifier: None,
            session_instance_identifier: None,
            state,
            endpoint_name: "Speakers".into(),
            is_selected: false,
        };
        let sessions = tidy(vec![
            session(1, Some(r"C:\Game.exe"), "Game", "inactive"), session(2, Some(r"c:\game.exe"), "Game", "active"),
            session(3, None, "b", "inactive"), session(4, None, "A", "inactive"),
        ]);
        assert_eq!(sessions.iter().map(|session| session.process_id).collect::<Vec<_>>(), [2, 4, 3]);
    }
}
