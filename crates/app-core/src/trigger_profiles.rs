// SPDX-License-Identifier: AGPL-3.0-only
//! Adaptive trigger profiles: per-game effects for L2 and R2, optionally with
//! several states (weapons, say) that buttons switch between. The files come
//! from users and the profile library, so nothing in them is trusted.

use crate::js;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Number, Value};

pub const DEFAULT_PROFILE_ID: &str = "default";
pub const ZONES: usize = 10;
const MAX_STATES: usize = 12;
const MAX_STATE_NAME: usize = 32;
const MAX_RULES: usize = 16;
const MIN_SECTORS: usize = 2;
const MAX_SECTORS: usize = 12;
const MIN_SECTOR_SPAN: i64 = 10;
const META_MAX: usize = 500;

/// The buttons that switch rules may name.
pub const KNOWN_BUTTONS: [&str; 15] = [
    "cross", "circle", "triangle", "square", "l1", "r1", "l3", "r3", "create", "options", "ps",
    "dpad-up", "dpad-down", "dpad-left", "dpad-right",
];

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "kebab-case", rename_all_fields = "camelCase")]
pub enum Effect {
    Off,
    Feedback { start_percent: u8, force_percent: u8 },
    Weapon { start_percent: u8, wall_percent: u8, force_percent: u8 },
    Vibration {
        start_percent: u8,
        force_percent: u8,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        frequency_hz: Option<u8>,
    },
    MultiFeedback { zones: [u8; ZONES] },
    Slope { start_percent: u8, end_percent: u8, start_force_percent: u8, end_force_percent: u8 },
    MultiVibration { frequency_hz: u8, zones: [u8; ZONES] },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Modifier {
    /// Kept as written: newer versions may know more conditions.
    pub when: Map<String, Value>,
    pub effect: Effect,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Slot {
    pub base: Option<Effect>,
    pub modifiers: Vec<Modifier>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SlotPair {
    pub l2: Slot,
    pub r2: Slot,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct State {
    pub name: String,
    pub triggers: SlotPair,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SwitchAction {
    Cycle,
    Select,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SwitchRule {
    pub button: String,
    pub action: SwitchAction,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    /// Must be held too.
    #[serde(default, rename = "while", skip_serializing_if = "Option::is_none")]
    pub with: Option<String>,
}

/// Mirrors a game's weapon wheel: while `button` is held the left stick picks
/// a sector, and letting go selects its state. Sectors run clockwise from
/// 12 o'clock.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StickWheel {
    pub button: String,
    pub threshold_percent: i64,
    pub angle_offset_deg: i64,
    pub sectors: Vec<Option<String>>,
    /// Width of each sector; equal without it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sector_spans_deg: Option<Vec<i64>>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Switching {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_state: Option<String>,
    pub rules: Vec<SwitchRule>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stick_wheel: Option<StickWheel>,
    /// Toggle the menu guard, which ignores the rules while a menu is open.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub menu_buttons: Option<Vec<String>>,
    /// Lifts the guard after this long; games close menus unseen.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub menu_timeout_ms: Option<Number>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Match {
    pub process_names: Vec<String>,
    pub window_titles: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Source {
    Library,
    Import,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Tier {
    Verified,
    Community,
}

/// Where a profile ported from a game mod comes from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Origin {
    Port { from: String },
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Meta {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub game: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<Source>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tier: Option<Tier>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub origin: Option<Origin>,
    /// The library file this was installed from.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub library_file: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TriggerProfile {
    pub version: u8,
    pub id: String,
    pub name: String,
    #[serde(rename = "match")]
    pub matches: Match,
    /// The same as the first state's when there are states.
    pub triggers: SlotPair,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub states: Option<Vec<State>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub switching: Option<Switching>,
    pub updated_at_ms: Number,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub meta: Option<Meta>,
}

type Object = Map<String, Value>;
type Checked<T> = Result<T, String>;

fn object<'a>(value: Option<&'a Value>, path: &str) -> Checked<&'a Object> {
    value.and_then(Value::as_object).ok_or_else(|| format!("{path} must be an object"))
}

/// Fails on the first key that is not allowed.
fn only_keys(raw: &Object, allowed: &[&str], error: impl Fn(&str) -> String) -> Checked<()> {
    match raw.keys().find(|key| !allowed.contains(&key.as_str())) {
        Some(key) => Err(error(key)),
        None => Ok(()),
    }
}

fn percent(value: &Value) -> Option<u8> {
    js::integer(value).and_then(|n| u8::try_from(n).ok()).filter(|n| *n <= 100)
}

fn strings(value: Option<&Value>) -> Option<Vec<String>> {
    value?.as_array()?.iter().map(|item| item.as_str().map(String::from)).collect()
}

fn effect(raw: Option<&Value>, path: &str) -> Checked<Effect> {
    let raw = object(raw, path)?;
    let mode = raw.get("mode");
    let allowed: &[&str] = match mode.and_then(Value::as_str).unwrap_or_default() {
        "off" => &["mode"],
        // Old files also carry an unused wallPercent here and below.
        "feedback" => &["mode", "startPercent", "forcePercent", "wallPercent"],
        "weapon" => &["mode", "startPercent", "wallPercent", "forcePercent"],
        "vibration" => &["mode", "startPercent", "forcePercent", "frequencyHz", "wallPercent"],
        "multi-feedback" => &["mode", "zones"],
        "slope" => &["mode", "startPercent", "endPercent", "startForcePercent", "endForcePercent"],
        "multi-vibration" => &["mode", "frequencyHz", "zones"],
        _ => {
            return Err(format!("{path}.mode is not a valid effect mode: {}", js::string(mode)));
        }
    };
    let mode = mode.and_then(Value::as_str).unwrap_or_default();
    only_keys(raw, allowed, |key| format!("{path}.{key} is not allowed for mode {mode}"))?;
    let percent_of = |key: &str| {
        let value = raw.get(key).and_then(percent);
        value.ok_or_else(|| format!("{path}.{key} must be an integer 0-100"))
    };
    let zones = || {
        let zones = raw.get("zones").and_then(Value::as_array);
        let zones: Option<Vec<u8>> = zones.and_then(|zones| zones.iter().map(percent).collect());
        zones
            .and_then(|zones| zones.try_into().ok())
            .ok_or_else(|| format!("{path}.zones must be {ZONES} integers 0-100"))
    };
    let frequency = || {
        let value = raw.get("frequencyHz").and_then(js::integer);
        value
            .and_then(|hz| u8::try_from(hz).ok())
            .filter(|hz| *hz > 0)
            .ok_or_else(|| format!("{path}.frequencyHz must be an integer 1-255"))
    };
    Ok(match mode {
        "off" => Effect::Off,
        "feedback" => Effect::Feedback {
            start_percent: percent_of("startPercent")?,
            force_percent: percent_of("forcePercent")?,
        },
        "weapon" => Effect::Weapon {
            start_percent: percent_of("startPercent")?,
            wall_percent: percent_of("wallPercent")?,
            force_percent: percent_of("forcePercent")?,
        },
        "vibration" => Effect::Vibration {
            start_percent: percent_of("startPercent")?,
            force_percent: percent_of("forcePercent")?,
            frequency_hz: raw.contains_key("frequencyHz").then(frequency).transpose()?,
        },
        "multi-feedback" => Effect::MultiFeedback { zones: zones()? },
        "slope" => {
            let start_percent = percent_of("startPercent")?;
            let end_percent = percent_of("endPercent")?;
            let start_force_percent = percent_of("startForcePercent")?;
            let end_force_percent = percent_of("endForcePercent")?;
            if end_percent <= start_percent {
                return Err(format!("{path}.endPercent must be greater than startPercent"));
            }
            Effect::Slope { start_percent, end_percent, start_force_percent, end_force_percent }
        }
        _ => Effect::MultiVibration { frequency_hz: frequency()?, zones: zones()? },
    })
}

fn modifier(raw: &Value, path: &str) -> Checked<Modifier> {
    let when_path = format!("{path}.when");
    let raw = object(Some(raw), &when_path)?;
    let when = object(raw.get("when"), &when_path)?;
    let text = |key: &str| when.get(key).and_then(Value::as_str);
    match text("source") {
        Some("audio") => {}
        Some("input") => {
            let known = ["trigger-held-over", "trigger-full-pull", "button-held", "rapid-fire"];
            if !text("condition").is_some_and(|condition| known.contains(&condition)) {
                return Err(format!("{when_path}.condition is not a known input condition"));
            }
        }
        _ => return Err(format!("{when_path}.source is invalid")),
    }
    Ok(Modifier { when: when.clone(), effect: effect(raw.get("effect"), &format!("{path}.effect"))? })
}

fn slot(raw: Option<&Value>, path: &str) -> Checked<Slot> {
    let raw = object(raw, path)?;
    let base = match raw.get("base") {
        Some(Value::Null) => None,
        base => Some(effect(base, &format!("{path}.base"))?),
    };
    let modifiers = raw.get("modifiers").and_then(Value::as_array);
    let modifiers = modifiers.ok_or_else(|| format!("{path}.modifiers must be an array"))?;
    let modifiers = modifiers.iter().enumerate();
    let modifiers = modifiers.map(|(i, raw)| modifier(raw, &format!("{path}.modifiers[{i}]")));
    Ok(Slot { base, modifiers: modifiers.collect::<Checked<_>>()? })
}

fn slot_pair(raw: &Object, path: &str) -> Checked<SlotPair> {
    Ok(SlotPair {
        l2: slot(raw.get("l2"), &format!("{path}.l2"))?,
        r2: slot(raw.get("r2"), &format!("{path}.r2"))?,
    })
}

fn states(raw: &Value) -> Checked<Vec<State>> {
    let raw = raw.as_array().ok_or("states must be an array")?;
    if raw.is_empty() {
        return Err("states must not be empty".into());
    }
    if raw.len() > MAX_STATES {
        return Err(format!("states must have at most {MAX_STATES} entries"));
    }
    let mut states: Vec<State> = Vec::new();
    for (index, entry) in raw.iter().enumerate() {
        let path = format!("states[{index}]");
        let entry = object(Some(entry), &path)?;
        only_keys(entry, &["name", "triggers"], |key| {
            format!("{path}.{key} is not an allowed state field")
        })?;
        let name = entry.get("name").and_then(Value::as_str);
        let name = name.filter(|name| (1..=MAX_STATE_NAME).contains(&js::length(name)));
        let name = name
            .ok_or_else(|| format!("{path}.name must be a string of 1-{MAX_STATE_NAME} characters"))?;
        if states.iter().any(|state| state.name == name) {
            return Err(format!("{path}.name duplicates state name: {name}"));
        }
        let path = format!("{path}.triggers");
        let triggers = object(entry.get("triggers"), &path)?;
        only_keys(triggers, &["l2", "r2"], |key| format!("{path}.{key} is not a trigger slot"))?;
        states.push(State { name: name.into(), triggers: slot_pair(triggers, &path)? });
    }
    Ok(states)
}

fn known_button(value: Option<&Value>) -> Option<String> {
    let button = value?.as_str()?;
    KNOWN_BUTTONS.contains(&button).then(|| button.into())
}

fn switching(raw: &Value, states: &[State]) -> Checked<Switching> {
    let raw = object(Some(raw), "switching")?;
    let allowed = ["defaultState", "rules", "menuButtons", "menuTimeoutMs", "stickWheel"];
    only_keys(raw, &allowed, |key| format!("switching.{key} is not an allowed switching field"))?;
    let state_name = |value: &Value| {
        let name = value.as_str()?;
        states.iter().any(|state| state.name == name).then(|| name.to_string())
    };
    let default_state = raw.get("defaultState").map(|name| {
        state_name(name).ok_or("switching.defaultState must name an existing state")
    });
    let default_state = default_state.transpose()?;
    let raw_rules = raw.get("rules").and_then(Value::as_array);
    let raw_rules = raw_rules.ok_or("switching.rules must be an array")?;
    if raw_rules.len() > MAX_RULES {
        return Err(format!("switching.rules must have at most {MAX_RULES} entries"));
    }
    let mut rules = Vec::new();
    for (index, entry) in raw_rules.iter().enumerate() {
        let path = format!("switching.rules[{index}]");
        let entry = object(Some(entry), &path)?;
        only_keys(entry, &["button", "action", "state", "while"], |key| {
            format!("{path}.{key} is not an allowed rule field")
        })?;
        let button = known_button(entry.get("button"));
        let button = button.ok_or_else(|| format!("{path}.button must be a known button"))?;
        let (action, state) = match entry.get("action").and_then(Value::as_str) {
            Some("select") => {
                let state = entry.get("state").and_then(state_name);
                let error = || format!("{path}.state must name an existing state");
                (SwitchAction::Select, Some(state.ok_or_else(error)?))
            }
            Some("cycle") if entry.contains_key("state") => {
                return Err(format!("{path}.state is only allowed for select rules"));
            }
            Some("cycle") => (SwitchAction::Cycle, None),
            _ => return Err(format!("{path}.action must be 'cycle' or 'select'")),
        };
        let with = match entry.get("while") {
            None => None,
            held => {
                let error = || format!("{path}.while must be a known button");
                Some(known_button(held).ok_or_else(error)?)
            }
        };
        rules.push(SwitchRule { button, action, state, with });
    }
    let menu_buttons = raw.get("menuButtons").map(|buttons| {
        let buttons = buttons.as_array().map(|buttons| {
            buttons.iter().map(|button| known_button(Some(button))).collect::<Option<Vec<_>>>()
        });
        buttons.flatten().ok_or("switching.menuButtons must be an array of known buttons")
    });
    let menu_buttons = menu_buttons.transpose()?;
    let menu_timeout_ms = raw.get("menuTimeoutMs").map(|ms| {
        js::number(ms)
            .filter(|ms| ms.as_f64().is_some_and(|ms| ms >= 0.0 && ms.fract() == 0.0))
            .ok_or("switching.menuTimeoutMs must be a non-negative integer")
    });
    let menu_timeout_ms = menu_timeout_ms.transpose()?;
    let stick_wheel = raw.get("stickWheel").map(|wheel| stick_wheel(wheel, &state_name));
    let stick_wheel = stick_wheel.transpose()?;
    if let (Some(wheel), Some(buttons)) = (&stick_wheel, &menu_buttons)
        && buttons.contains(&wheel.button)
    {
        return Err("switching.stickWheel.button must not also appear in menuButtons".into());
    }
    Ok(Switching { default_state, rules, stick_wheel, menu_buttons, menu_timeout_ms })
}

fn stick_wheel(raw: &Value, state_name: &dyn Fn(&Value) -> Option<String>) -> Checked<StickWheel> {
    let path = "switching.stickWheel";
    let raw = object(Some(raw), path)?;
    let allowed = ["button", "thresholdPercent", "angleOffsetDeg", "sectors", "sectorSpansDeg"];
    only_keys(raw, &allowed, |key| format!("{path}.{key} is not an allowed stickWheel field"))?;
    let button = known_button(raw.get("button"));
    let button = button.ok_or_else(|| format!("{path}.button must be a known button"))?;
    let within = |key: &str, min: i64, max: i64| {
        let value = raw.get(key).and_then(js::integer).filter(|n| (min..=max).contains(n));
        value.ok_or_else(|| format!("{path}.{key} must be an integer {min}-{max}"))
    };
    let threshold_percent = within("thresholdPercent", 1, 100)?;
    let angle_offset_deg = within("angleOffsetDeg", 0, 359)?;
    let raw_sectors = raw.get("sectors").and_then(Value::as_array);
    let raw_sectors = raw_sectors
        .filter(|sectors| (MIN_SECTORS..=MAX_SECTORS).contains(&sectors.len()))
        .ok_or_else(|| format!("{path}.sectors must have {MIN_SECTORS}-{MAX_SECTORS} entries"))?;
    let sector = |(index, entry): (usize, &Value)| match entry {
        Value::Null => Ok(None),
        name => state_name(name).map(Some).ok_or_else(|| {
            format!("{path}.sectors[{index}] must be null or name an existing state")
        }),
    };
    let sectors: Vec<_> = raw_sectors.iter().enumerate().map(sector).collect::<Checked<_>>()?;
    let sector_spans_deg = match raw.get("sectorSpansDeg") {
        None => None,
        Some(spans) => {
            let span = |span| js::integer(span).filter(|span| *span >= MIN_SECTOR_SPAN);
            let spans = spans.as_array().filter(|spans| spans.len() == sectors.len());
            let spans: Option<Vec<i64>> = spans.and_then(|spans| spans.iter().map(span).collect());
            let spans = spans.ok_or_else(|| {
                format!(
                    "{path}.sectorSpansDeg must match sectors in length with integer entries of \
                     at least {MIN_SECTOR_SPAN} degrees"
                )
            })?;
            if spans.iter().map(|span| i128::from(*span)).sum::<i128>() != 360 {
                return Err(format!("{path}.sectorSpansDeg must sum to 360 degrees"));
            }
            Some(spans)
        }
    };
    Ok(StickWheel { button, threshold_percent, angle_offset_deg, sectors, sector_spans_deg })
}

/// A plain file name such as `my-game.json`; it becomes part of a URL.
pub fn is_library_file(name: &str) -> bool {
    name.strip_suffix(".json").is_some_and(|stem| {
        let allowed = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-';
        !stem.is_empty() && stem.bytes().all(allowed)
    })
}

fn meta(raw: &Value) -> Checked<Meta> {
    let raw = object(Some(raw), "meta")?;
    let allowed = ["game", "author", "description", "source", "tier", "origin", "libraryFile"];
    only_keys(raw, &allowed, |key| format!("meta.{key} is not an allowed meta field"))?;
    let text = |key: &str| {
        let Some(value) = raw.get(key) else { return Ok(None) };
        let text = value.as_str().ok_or_else(|| format!("meta.{key} must be a string"))?;
        if js::length(text) > META_MAX {
            return Err(format!("meta.{key} must be at most {META_MAX} characters"));
        }
        Ok(Some(text.to_string()))
    };
    Ok(Meta {
        game: text("game")?,
        author: text("author")?,
        description: text("description")?,
        source: match raw.get("source").map(Value::as_str) {
            None => None,
            Some(Some("library")) => Some(Source::Library),
            Some(Some("import")) => Some(Source::Import),
            _ => return Err("meta.source must be 'library' or 'import'".into()),
        },
        tier: match raw.get("tier").map(Value::as_str) {
            None => None,
            Some(Some("verified")) => Some(Tier::Verified),
            Some(Some("community")) => Some(Tier::Community),
            _ => return Err("meta.tier must be 'verified' or 'community'".into()),
        },
        origin: raw.get("origin").map(origin).transpose()?,
        library_file: match raw.get("libraryFile").map(Value::as_str) {
            None => None,
            Some(Some(file)) if is_library_file(file) => Some(file.into()),
            _ => return Err("meta.libraryFile must be a library file name like my-game.json".into()),
        },
    })
}

fn origin(raw: &Value) -> Checked<Origin> {
    let raw = object(Some(raw), "meta.origin")?;
    only_keys(raw, &["kind", "from"], |key| {
        format!("meta.origin.{key} is not an allowed origin field")
    })?;
    if raw.get("kind").and_then(Value::as_str) != Some("port") {
        return Err("meta.origin.kind must be 'port'".into());
    }
    let from = raw.get("from").and_then(Value::as_str).filter(|from| !from.is_empty());
    let from = from.ok_or("meta.origin.from must be a non-empty string")?;
    if js::length(from) > META_MAX {
        return Err(format!("meta.origin.from must be at most {META_MAX} characters"));
    }
    Ok(Origin::Port { from: from.into() })
}

/// Checks an untrusted profile and keeps only what is known. The error is
/// shown to whoever wrote the profile.
pub fn validate(raw: &Value) -> Result<TriggerProfile, String> {
    let raw = object(Some(raw), "profile")?;
    let allowed = [
        "version", "id", "name", "match", "triggers", "states", "switching", "updatedAtMs", "meta",
    ];
    only_keys(raw, &allowed, |key| format!("unknown field: {key}"))?;
    if raw.get("version").and_then(js::integer) != Some(1) {
        return Err("unsupported profile version".into());
    }
    let text = |key: &str| {
        let text = raw.get(key).and_then(Value::as_str).filter(|text| !text.is_empty());
        text.map(String::from).ok_or_else(|| format!("{key} must be a non-empty string"))
    };
    let (id, name) = (text("id")?, text("name")?);
    let matches = raw.get("match").and_then(Value::as_object).and_then(|raw| {
        Some(Match {
            process_names: strings(raw.get("processNames"))?,
            window_titles: strings(raw.get("windowTitles"))?,
        })
    });
    let matches =
        matches.ok_or("match must contain processNames and windowTitles string arrays")?;
    // Unlike in states, other keys here are ignored.
    let triggers = slot_pair(object(raw.get("triggers"), "triggers")?, "triggers")?;
    let states = raw.get("states").map(states).transpose()?;
    let switching = match (raw.get("switching"), &states) {
        (None, _) => None,
        (Some(_), None) => return Err("switching requires states".into()),
        (Some(raw), Some(states)) => Some(switching(raw, states)?),
    };
    let updated_at_ms = raw.get("updatedAtMs").and_then(js::number);
    let updated_at_ms = updated_at_ms.ok_or("updatedAtMs must be a number")?;
    let meta = raw.get("meta").map(meta).transpose()?;
    Ok(TriggerProfile {
        version: 1, id, name, matches, triggers, states, switching, updated_at_ms, meta,
    })
}

/// Lowercase letters and digits, everything else as single dashes.
pub fn slugify(name: &str) -> String {
    let name = name.to_lowercase();
    let words = name.split(|c: char| !c.is_ascii_lowercase() && !c.is_ascii_digit());
    words.filter(|word| !word.is_empty()).collect::<Vec<_>>().join("-")
}

/// An ID for a new profile that none of `existing` has.
pub fn unique_id<'a>(name: &str, existing: impl IntoIterator<Item = &'a str> + Clone) -> String {
    let base = slugify(name);
    let taken = |id: &str| {
        id.is_empty() || id == DEFAULT_PROFILE_ID || existing.clone().into_iter().any(|e| e == id)
    };
    if !taken(&base) {
        return base;
    }
    (2..).map(|n| format!("{base}-{n}")).find(|id| !taken(id)).expect("endless candidates")
}

impl TriggerProfile {
    /// Active when no game is. Has no effects unless the user adds some.
    pub fn default_profile() -> Self {
        Self {
            version: 1,
            id: DEFAULT_PROFILE_ID.into(),
            name: "Default".into(),
            matches: Match::default(),
            triggers: SlotPair::default(),
            states: None,
            switching: None,
            updated_at_ms: 0.into(),
            meta: None,
        }
    }

    /// Effects of each state; a profile without states has a single one.
    pub fn state_triggers(&self) -> Vec<&SlotPair> {
        match self.states.as_deref() {
            Some(states @ [_, ..]) => states.iter().map(|state| &state.triggers).collect(),
            _ => vec![&self.triggers],
        }
    }

    pub fn state_index(&self, name: &str) -> Option<usize> {
        self.states.as_ref()?.iter().position(|state| state.name == name)
    }

    pub fn default_state_index(&self) -> usize {
        let default = self.switching.as_ref().and_then(|switching| switching.default_state.as_ref());
        default.and_then(|name| self.state_index(name)).unwrap_or(0)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MatchedBy {
    Pin,
    Process,
    Default,
}

/// What the trigger profile engine is doing, for the interface.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EngineStatus {
    pub enabled: bool,
    pub suspended: bool,
    pub active_profile_id: String,
    pub matched_by: MatchedBy,
    pub matched_name: Option<String>,
    /// `None` when the profile has no states.
    pub active_state_name: Option<String>,
}

/// One line about what a profile does, taken from the profile itself.
pub fn describe(profile: &TriggerProfile) -> String {
    let count = |n: usize, one: &str| format!("{n} {one}{}", if n == 1 { "" } else { "s" });
    let mut parts = Vec::new();
    let pairs: Vec<&SlotPair> = match &profile.states {
        Some(states) if states.len() > 1 => {
            parts.push(format!("{} states", states.len()));
            if let Some(switching) = &profile.switching {
                parts.extend(switching.stick_wheel.as_ref().map(|_| "analog wheel".into()));
                if !switching.rules.is_empty() {
                    parts.push(count(switching.rules.len(), "switch rule"));
                }
            }
            states.iter().map(|state| &state.triggers).collect()
        }
        _ => {
            for (name, slot) in [("L2", &profile.triggers.l2), ("R2", &profile.triggers.r2)] {
                let label = match slot.base {
                    None | Some(Effect::Off) => continue,
                    Some(Effect::Feedback { .. }) => "feedback",
                    Some(Effect::Weapon { .. }) => "weapon",
                    Some(Effect::Vibration { .. }) => "vibration",
                    Some(Effect::MultiFeedback { .. }) => "multi-zone",
                    Some(Effect::Slope { .. }) => "slope",
                    Some(Effect::MultiVibration { .. }) => "multi-zone vibration",
                };
                parts.push(format!("{name} {label}"));
            }
            vec![&profile.triggers]
        }
    };
    let modifiers = pairs.iter().map(|pair| pair.l2.modifiers.len() + pair.r2.modifiers.len()).sum();
    if modifiers > 0 {
        parts.push(count(modifiers, "modifier"));
    }
    if parts.is_empty() { "No trigger effects".into() } else { parts.join(" · ") }
}
