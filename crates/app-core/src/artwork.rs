// SPDX-License-Identifier: AGPL-3.0-only
//! Covers of the user's games, from SteamGridDB or the game launchers. They
//! are decoration: without one, a game shows its initials.

use crate::Result;
use crate::http::Get;
use crate::settings_store::write_json;
use base64::Engine;
use base64::prelude::BASE64_STANDARD;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Number, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const API: &str = "https://www.steamgriddb.com/api/v2";
/// Bottles' proxy, which needs no key and answers with one cover's address.
const KEYLESS: &str = "https://steamgrid.usebottles.com/api/search/";
const MAX_REPLY_BYTES: usize = 1_048_576;
const MAX_IMAGE_BYTES: usize = 4_194_304;
const INDEX: &str = "artwork-index.json";
const SIZE: &str = "600x900";
const MAX_RESULTS: usize = 20;
const NO_KEY: &str = "Add your SteamGridDB API key first";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Game {
    pub id: Number,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Entry {
    pub file_name: String,
    pub game_id: Number,
    pub game_name: String,
}

pub struct Artwork {
    folder: PathBuf,
    /// Held while the index changes.
    changing: Mutex<()>,
}

fn mime(file: &str) -> Option<&'static str> {
    Some(match file.rsplit_once('.')?.1.to_ascii_lowercase().as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        _ => return None,
    })
}

/// An image as the interface can show it.
pub fn data_url(path: &Path) -> Option<String> {
    let mime = mime(path.to_str()?)?;
    Some(format!("data:{mime};base64,{}", BASE64_STANDARD.encode(fs::read(path).ok()?)))
}

fn url_extension(url: &str) -> &'static str {
    let url = url.split('?').next().unwrap_or_default();
    match mime(url) {
        Some("image/jpeg") => ".jpg",
        Some("image/webp") => ".webp",
        _ => ".png",
    }
}

/// `encodeURIComponent`
fn encoded(text: &str) -> String {
    text.bytes().map(|byte| match byte {
        b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')' => {
            char::from(byte).to_string()
        }
        _ => format!("%{byte:02X}"),
    }).collect()
}

fn ask(get: Get, key: &str, path: &str) -> Result<Value> {
    if key.is_empty() {
        return Err(NO_KEY.into());
    }
    let reply = get(&format!("{API}{path}"), Some(key), MAX_REPLY_BYTES)?;
    match reply.status {
        200..300 => {}
        401 => return Err("SteamGridDB rejected the API key".into()),
        status => return Err(format!("SteamGridDB request failed with status {status}").into()),
    }
    let mut reply: Value = serde_json::from_slice(&reply.body)?;
    if reply["success"] != true {
        return Err("SteamGridDB request was not successful".into());
    }
    Ok(reply["data"].take())
}

pub fn search(get: Get, key: &str, term: &str) -> Result<Vec<Game>> {
    let term = crate::js::trim(term);
    if term.is_empty() && !key.is_empty() {
        return Ok(vec![]);
    }
    let found = ask(get, key, &format!("/search/autocomplete/{}", encoded(term)))?;
    let games = found.as_array().into_iter().flatten().filter_map(|game| Game::deserialize(game).ok());
    Ok(games.take(MAX_RESULTS).collect())
}

impl Artwork {
    pub fn open(folder: PathBuf) -> Result<Self> {
        fs::create_dir_all(&folder)?;
        Ok(Self { folder, changing: Mutex::default() })
    }

    /// The first portrait cover of a game.
    pub fn apply(&self, get: Get, key: &str, id: &str, game: &Game) -> Result<Entry> {
        let covers = ask(get, key, &format!("/grids/game/{}?dimensions={SIZE}&types=static", game.id))?;
        let url = covers.as_array().into_iter().flatten().find_map(|cover| cover["url"].as_str());
        let url = url.ok_or_else(|| format!("No {SIZE} artwork found for {}", game.name))?;
        self.download(get, id, url, game)
    }

    /// The best cover for a name: without a key first, then with the user's.
    pub fn find(&self, get: Get, key: &str, id: &str, term: &str) -> Result<Option<Entry>> {
        match self.find_keyless(get, id, term) {
            Ok(Some(entry)) => return Ok(Some(entry)),
            Ok(None) => {}
            Err(error) => log::info!("No cover without a key for {term:?}: {error}"),
        }
        if key.is_empty() {
            return Ok(None);
        }
        let games = search(get, key, term)?;
        games.first().map(|game| self.apply(get, key, id, game)).transpose()
    }

    fn find_keyless(&self, get: Get, id: &str, term: &str) -> Result<Option<Entry>> {
        let term = crate::js::trim(term);
        if term.is_empty() {
            return Ok(None);
        }
        let reply = get(&format!("{KEYLESS}{}", encoded(term)), None, MAX_REPLY_BYTES)?;
        let url = serde_json::from_slice::<String>(&reply.body).ok().filter(|_| reply.is_ok());
        let url = url.filter(|url| url.starts_with("https://"));
        url.map(|url| self.apply_url(get, id, &url, term)).transpose()
    }

    /// A cover whose address the launcher knows.
    pub fn apply_url(&self, get: Get, id: &str, url: &str, game_name: &str) -> Result<Entry> {
        self.download(get, id, url, &Game { id: 0.into(), name: game_name.into() })
    }

    /// A cover from the launcher's files.
    pub fn apply_file(&self, id: &str, file: &Path, game_name: &str) -> Result<Entry> {
        if fs::metadata(file)?.len() > MAX_IMAGE_BYTES as u64 {
            return Err(format!("Artwork exceeds {MAX_IMAGE_BYTES} bytes").into());
        }
        let name = file.to_string_lossy();
        let extension = mime(&name).and(name.rsplit_once('.'))
            .map_or_else(|| ".jpg".into(), |(_, extension)| format!(".{}", extension.to_ascii_lowercase()));
        self.store(id, &fs::read(file)?, &extension, &Game { id: 0.into(), name: game_name.into() })
    }

    fn download(&self, get: Get, id: &str, url: &str, game: &Game) -> Result<Entry> {
        if !url.starts_with("https://") {
            return Err("Artwork must be served over HTTPS".into());
        }
        let reply = get(url, None, MAX_IMAGE_BYTES)?;
        if !reply.is_ok() {
            return Err(format!("Artwork download failed with status {}", reply.status).into());
        }
        self.store(id, &reply.body, url_extension(url), game)
    }

    fn store(&self, id: &str, image: &[u8], extension: &str, game: &Game) -> Result<Entry> {
        let _changing = self.changing.lock();
        self.forget(id);
        let safe = |c: char| if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') { c } else { '_' };
        let base: String = id.chars().map(safe).collect();
        let entry = Entry {
            file_name: format!("{base}{extension}"),
            game_id: game.id.clone(),
            game_name: game.name.clone(),
        };
        fs::write(self.folder.join(&entry.file_name), image)?;
        let mut index = self.index();
        index.insert(id.into(), serde_json::to_value(&entry)?);
        self.save(&index);
        Ok(entry)
    }

    pub fn remove(&self, id: &str) {
        let _changing = self.changing.lock();
        self.forget(id);
    }

    fn forget(&self, id: &str) {
        let mut index = self.index();
        let entry = index.shift_remove(id).and_then(|entry| Entry::deserialize(entry).ok());
        if let Some(entry) = entry {
            self.save(&index);
            // A file left behind only takes space.
            let _ = fs::remove_file(self.folder.join(entry.file_name));
        }
    }

    /// Every cover, by trigger profile.
    pub fn data_urls(&self) -> Map<String, Value> {
        self.index().into_iter().filter_map(|(id, entry)| {
            let file = Entry::deserialize(entry).ok()?.file_name;
            Some((id, data_url(&self.folder.join(file))?.into()))
        }).collect()
    }

    fn index(&self) -> Map<String, Value> {
        let index = fs::read(self.folder.join(INDEX)).ok();
        let index: Option<Map<String, Value>> = index.and_then(|index| serde_json::from_slice(&index).ok());
        index.unwrap_or_default().into_iter().filter_map(|(id, entry)| {
            let entry = Entry::deserialize(entry).ok()?;
            // Never a file outside the folder.
            let inside = !entry.file_name.contains(['/', '\\']) && entry.file_name != "..";
            inside.then(|| (id, serde_json::to_value(entry).unwrap_or_default()))
        }).collect()
    }

    fn save(&self, index: &Map<String, Value>) {
        if let Err(error) = write_json(&self.folder.join(INDEX), index) {
            log::warn!("Saving the list of covers failed: {error}");
        }
    }
}
