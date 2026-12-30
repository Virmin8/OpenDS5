// SPDX-License-Identifier: AGPL-3.0-only
//! Keys that chords can press, as Windows virtual key codes.

use crate::settings::MediaAction;

const NAMED: [(&str, u8); 43] = [
    ("BACKSPACE", 0x08), ("TAB", 0x09), ("ENTER", 0x0d), ("RETURN", 0x0d), ("SHIFT", 0x10),
    ("CTRL", 0x11), ("CONTROL", 0x11), ("ALT", 0x12), ("PAUSE", 0x13), ("CAPSLOCK", 0x14),
    ("ESC", 0x1b), ("ESCAPE", 0x1b), ("SPACE", 0x20), ("PAGEUP", 0x21), ("PAGEDOWN", 0x22),
    ("END", 0x23), ("HOME", 0x24), ("LEFT", 0x25), ("UP", 0x26), ("RIGHT", 0x27), ("DOWN", 0x28),
    ("PRINTSCREEN", 0x2c), ("PRTSC", 0x2c), ("PRTSCN", 0x2c), ("SNAPSHOT", 0x2c),
    ("INSERT", 0x2d), ("DELETE", 0x2e), ("WIN", 0x5b), ("WINDOWS", 0x5b), ("META", 0x5b),
    ("COMMAND", 0x5b), ("MENU", 0x5d), ("NUMLOCK", 0x90), ("SCROLLLOCK", 0x91),
    ("PLAYPAUSE", 0xb3), ("MEDIAPLAYPAUSE", 0xb3), ("NEXTTRACK", 0xb0), ("MEDIANEXTTRACK", 0xb0),
    ("PREVIOUSTRACK", 0xb1), ("MEDIAPREVIOUSTRACK", 0xb1), ("VOLUMEMUTE", 0xad),
    ("VOLUMEUP", 0xaf), ("VOLUMEDOWN", 0xae),
];

/// The key's code; the interface writes names like "Page Up".
pub fn code(name: &str) -> Option<u8> {
    let name: String = name.chars()
        .filter(|c| !c.is_whitespace() && *c != '-')
        .flat_map(char::to_uppercase)
        .collect();
    if let Some((_, code)) = NAMED.iter().find(|(key, _)| *key == name) {
        return Some(*code);
    }
    let number = |text: &str| text.parse::<u8>().ok().filter(|n| n.to_string() == text);
    match name.as_bytes() {
        [key @ (b'A'..=b'Z' | b'0'..=b'9')] => Some(*key),
        [b'F', ..] => number(&name[1..]).filter(|n| (1..=24).contains(n)).map(|n| 0x6f + n),
        _ => number(name.strip_prefix("NUMPAD")?).filter(|n| *n <= 9).map(|n| 0x60 + n),
    }
}

pub fn media_code(action: MediaAction) -> u8 {
    match action {
        MediaAction::PlayPause => 0xb3,
        MediaAction::NextTrack => 0xb0,
        MediaAction::PreviousTrack => 0xb1,
        MediaAction::Mute => 0xad,
        MediaAction::VolumeUp => 0xaf,
        MediaAction::VolumeDown => 0xae,
    }
}

/// The command that presses the keys on Linux: `wtype`, or the player and
/// volume tools for a media key.
pub fn linux_command(codes: &[u8]) -> Result<Vec<String>, String> {
    let command = |words: &str| words.split(' ').map(str::to_owned).collect();
    if let [code] = codes {
        match code {
            0xb3 => return Ok(command("playerctl play-pause")),
            0xb0 => return Ok(command("playerctl next")),
            0xb1 => return Ok(command("playerctl previous")),
            0xad => return Ok(command("wpctl set-mute @DEFAULT_AUDIO_SINK@ toggle")),
            0xaf => return Ok(command("wpctl set-volume -l 1.5 @DEFAULT_AUDIO_SINK@ 5%+")),
            0xae => return Ok(command("wpctl set-volume @DEFAULT_AUDIO_SINK@ 5%-")),
            _ => {}
        }
    }
    let mut words = vec!["wtype".to_owned()];
    for &code in codes {
        match modifier(code) {
            Some(modifier) => words.extend(["-M".into(), modifier.into()]),
            None => words.extend(["-k".into(), keysym(code).ok_or_else(|| {
                format!("No Linux keysym mapping for virtual key 0x{code:x}.")
            })?]),
        }
    }
    for modifier in codes.iter().rev().filter_map(|code| modifier(*code)) {
        words.extend(["-m".into(), modifier.into()]);
    }
    Ok(words)
}

fn modifier(code: u8) -> Option<&'static str> {
    Some(match code {
        0x10 => "shift",
        0x11 => "ctrl",
        0x12 => "alt",
        0x5b => "logo",
        _ => return None,
    })
}

fn keysym(code: u8) -> Option<String> {
    let name = match code {
        0x08 => "BackSpace",
        0x09 => "Tab",
        0x0d => "Return",
        0x13 => "Pause",
        0x14 => "Caps_Lock",
        0x1b => "Escape",
        0x20 => "space",
        0x21 => "Prior",
        0x22 => "Next",
        0x23 => "End",
        0x24 => "Home",
        0x25 => "Left",
        0x26 => "Up",
        0x27 => "Right",
        0x28 => "Down",
        0x2c => "Print",
        0x2d => "Insert",
        0x2e => "Delete",
        0x5d => "Menu",
        0x90 => "Num_Lock",
        0x91 => "Scroll_Lock",
        b'0'..=b'9' | b'A'..=b'Z' => return Some(char::from(code).to_ascii_lowercase().into()),
        // The original has no names for these and drops the chord.
        0x60..=0x69 => return Some(format!("KP_{}", code - 0x60)),
        0x70..=0x87 => return Some(format!("F{}", code - 0x6f)),
        _ => return None,
    };
    Some(name.into())
}
