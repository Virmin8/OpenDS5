// SPDX-License-Identifier: AGPL-3.0-only
//! The public library of trigger profiles, with a cache for when it cannot
//! be reached. Its repository also takes the contributions.

use crate::Result;
use crate::profile_store::MAX_FILE_BYTES;
use crate::settings_store::write_json;
use crate::trigger_profiles::{Origin, Tier, is_library_file};
use serde::Serialize;
use serde_json::Value;
use std::path::{Path, PathBuf};

const URL: &str = "https://raw.githubusercontent.com/LordVicky/OpenDS5-Profiles/main/profiles/library/";
const MAX_INDEX_BYTES: usize = 1_048_576;

/// Reads a text over HTTPS, of at most this many bytes.
pub type Fetch<'a> = &'a dyn Fn(&str, usize) -> Result<String>;

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Entry {
    pub file: String,
    pub name: String,
    pub game: String,
    pub author: String,
    pub description: String,
    /// Written by the library's checks from the profile itself.
    pub capabilities: String,
    pub tier: Tier,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub origin: Option<Origin>,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct Features {
    pub triggers: bool,
    pub haptics: bool,
    pub lightbar: bool,
}

/// A game that supports the controller by itself.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct NativeGame {
    pub game: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub features: Option<Features>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct Contents {
    entries: Vec<Entry>,
    native_games: Vec<NativeGame>,
    fetched_at_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Catalog {
    #[serde(flatten)]
    contents: Contents,
    from_cache: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

fn entry(raw: &Value) -> Option<Entry> {
    let text = |key: &str| raw.get(key).and_then(Value::as_str).map(str::to_owned);
    // Anything unclear about the origin or the tier is left out, never guessed.
    let origin = raw.get("origin").filter(|origin| origin["kind"] == "port")
        .and_then(|origin| origin["from"].as_str())
        .filter(|from| !from.is_empty())
        .map(|from| Origin::Port { from: from.into() });
    Some(Entry {
        file: text("file").filter(|file| is_library_file(file))?,
        name: text("name")?,
        game: text("game")?,
        author: text("author")?,
        description: text("description")?,
        capabilities: text("capabilities").unwrap_or_default(),
        tier: if raw["tier"] == "verified" { Tier::Verified } else { Tier::Community },
        origin,
    })
}

fn native_game(raw: &Value) -> Option<NativeGame> {
    let game = raw.get("game")?.as_str().filter(|game| !game.is_empty())?.to_owned();
    let features = raw.get("features").filter(|features| features.is_object() || features.is_array());
    let features = features.map(|features| Features {
        triggers: features["triggers"] == true,
        haptics: features["haptics"] == true,
        lightbar: features["lightbar"] == true,
    });
    Some(NativeGame { game, features })
}

fn entries(raw: &Value) -> Result<Vec<Entry>> {
    let raw = raw.as_array().ok_or("Library index is not an array")?;
    Ok(raw.iter().filter_map(entry).collect())
}

fn native_games(raw: &Value) -> Vec<NativeGame> {
    raw.as_array().into_iter().flatten().filter_map(native_game).collect()
}

fn read_cache(path: &Path) -> Option<Contents> {
    let cache: Value = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
    Some(Contents {
        entries: entries(cache.get("entries")?).ok()?,
        native_games: native_games(&cache["nativeGames"]),
        fetched_at_ms: cache["fetchedAtMs"].as_u64().unwrap_or(0),
    })
}

fn fetch_contents(fetch: Fetch, now: u64) -> Result<Contents> {
    let get = |file: &str| -> Result<Value> {
        Ok(serde_json::from_str(&fetch(&format!("{URL}{file}"), MAX_INDEX_BYTES)?)?)
    };
    let entries = entries(&get("index.json")?)?;
    // Without this list, games only lose their "native" mark.
    let native_games = get("native.json").map(|games| native_games(&games)).unwrap_or_default();
    Ok(Contents { entries, native_games, fetched_at_ms: now })
}

pub fn catalog(folder: &Path, fetch: Fetch, now: u64) -> Catalog {
    let cache: PathBuf = folder.join("library-cache.json");
    match fetch_contents(fetch, now) {
        Ok(contents) => {
            if let Err(error) = write_json(&cache, &contents) {
                log::warn!("Saving the profile library failed: {error}");
            }
            Catalog { contents, from_cache: false, error: None }
        }
        Err(error) => {
            let cached = read_cache(&cache);
            Catalog {
                from_cache: cached.is_some(),
                contents: cached.unwrap_or_default(),
                error: Some(error.to_string()),
            }
        }
    }
}

pub fn profile(file: &str, fetch: Fetch) -> Result<Value> {
    if !is_library_file(file) {
        return Err(format!("Invalid profile file name: {file}").into());
    }
    Ok(serde_json::from_str(&fetch(&format!("{URL}{file}"), MAX_FILE_BYTES)?)?)
}
