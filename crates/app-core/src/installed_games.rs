// SPDX-License-Identifier: AGPL-3.0-only
//! Installed games, from the files of Steam, Heroic, Lutris and the Epic
//! Games Launcher. What cannot be read is left out.

use crate::{Result, js};
use regex_lite::Regex;
use serde::Serialize;
use serde_json::{Map, Value};
use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// Unreal Engine puts programs four folders down.
const SCAN_DEPTH: usize = 4;
const SMALL_PROGRAM: u64 = 4 * 1024 * 1024;
#[cfg(unix)]
const SMALL_NATIVE_PROGRAM: u64 = 65_536;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Source {
    Steam,
    Heroic,
    Lutris,
    Epic,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Cover {
    File { path: PathBuf },
    Url { url: String },
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InstalledGame {
    pub source: Source,
    pub name: String,
    /// The launcher's id.
    pub source_id: String,
    pub install_dir: Option<PathBuf>,
    /// File names of programs, the likeliest first.
    pub process_candidates: Vec<String>,
    pub artwork: Option<Cover>,
}

/// The launchers' folders.
#[derive(Clone, Debug, Default)]
pub struct Roots {
    pub steam: Vec<PathBuf>,
    pub heroic: Vec<PathBuf>,
    /// Epic's games, installed by Heroic.
    pub legendary: Vec<PathBuf>,
    pub lutris: Vec<PathBuf>,
    pub epic: Vec<PathBuf>,
}

impl Roots {
    pub fn linux(home: &Path) -> Self {
        let join = |folders: &[&str]| folders.iter().map(|folder| home.join(folder)).collect();
        Self {
            steam: join(&[
                ".steam/steam",
                ".local/share/Steam",
                ".var/app/com.valvesoftware.Steam/.local/share/Steam",
            ]),
            heroic: join(&[".config/heroic", ".var/app/com.heroicgameslauncher.hgl/config/heroic"]),
            legendary: join(&[
                ".config/heroic/legendaryConfig/legendary",
                ".config/legendary",
                ".var/app/com.heroicgameslauncher.hgl/config/heroic/legendaryConfig/legendary",
                ".var/app/com.heroicgameslauncher.hgl/config/legendary",
            ]),
            lutris: join(&[".local/share/lutris", ".var/app/net.lutris.Lutris/data/lutris"]),
            epic: vec![],
        }
    }

    /// `steam` is the folder from the registry.
    pub fn windows(home: &Path, app_data: &Path, program_data: &Path, program_files: &Path, steam: Option<PathBuf>) -> Self {
        let usual = program_files.join("Steam");
        let same = |path: &PathBuf| {
            path.to_string_lossy().replace('/', r"\").eq_ignore_ascii_case(&usual.to_string_lossy())
        };
        let steam = steam.filter(|steam| !steam.as_os_str().is_empty() && !same(steam));
        Self {
            steam: steam.into_iter().chain([usual.clone()]).collect(),
            heroic: vec![app_data.join("heroic")],
            legendary: vec![app_data.join("heroic/legendaryConfig/legendary"), home.join(".config/legendary")],
            lutris: vec![],
            epic: vec![program_data.join("Epic/EpicGamesLauncher/Data/Manifests")],
        }
    }
}

/// Without trademark signs and extra spaces.
pub fn normalize_title(title: &str) -> String {
    let title = title.replace(['™', '®', '©'], "").replace('\u{feff}', " ");
    title.split(|c: char| c.is_whitespace() && c != '\u{85}').filter(|word| !word.is_empty())
        .collect::<Vec<_>>().join(" ")
}

/// A title for a program the user picked: the closest folder that is not one
/// of a build, or the file's name.
pub fn suggest_title(program: &str) -> String {
    const BUILD_FOLDERS: [&str; 24] = [
        "bin", "bin32", "bin64", "x64", "x86", "win32", "win64", "windows", "windowsnoeditor", "binaries",
        "shipping", "retail", "release", "game", "client", "launcher", "exe", "build", "dist", "program",
        "linux", "linuxnoeditor", "wingdk", "windowsclient",
    ];
    const LIBRARIES: [&str; 6] =
        ["steamapps", "common", "games", "program files", "program files (x86)", "home"];
    let mut parts: Vec<&str> = program.split(['/', '\\']).filter(|part| !part.is_empty()).collect();
    let file = parts.pop().unwrap_or_default();
    for folder in parts.into_iter().rev() {
        let lower = folder.to_lowercase();
        let is_drive = matches!(lower.as_bytes(), [b'a'..=b'z', b':']);
        if is_drive || LIBRARIES.contains(&lower.as_str()) {
            break;
        }
        if !BUILD_FOLDERS.contains(&lower.as_str()) {
            return normalize_title(folder);
        }
    }
    let lower = file.to_ascii_lowercase();
    let extension = [".exe", ".x86_64", ".x86", ".sh", ".bin"].into_iter().find(|end| lower.ends_with(end));
    normalize_title(&file[..file.len() - extension.map_or(0, str::len)])
}

/// Whether a program is a helper beside a game: an installer, a crash
/// reporter and so on.
pub fn is_likely_junk(program: &str) -> bool {
    const STARTS: [&str; 13] = [
        "unins", "dotnet", "upload_", "capturepro", "unitycrash", "eosbootstrapper", "benchmark", "gpuburner",
        "launcherpatcher", "bugreport", "errorreporter", "cleanup", "quicksfv",
    ];
    const PARTS: [&str; 11] = [
        "setup", "redist", "crashreport", "cefsubprocess", "prereq", "webengineprocess", "diagnose",
        "crashhandler", "crashpad", "epiconlineservices", "installer",
    ];
    let program = program.to_lowercase();
    let is_7zip = program.strip_prefix("7z").is_some_and(|rest| {
        let rest = rest.strip_prefix('a').unwrap_or(rest);
        !rest.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_')
    });
    is_7zip || STARTS.iter().any(|start| program.starts_with(start)) || PARTS.iter().any(|part| program.contains(part))
}

/// Steam lists Proton and its other tools like games.
fn is_steam_tool(name: &str) -> bool {
    const TOOLS: [&str; 3] = ["steam linux runtime", "steamworks common", "steam controller configs"];
    let name = name.to_lowercase();
    let is_proton = name.strip_prefix("proton")
        .is_some_and(|rest| !rest.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_'));
    is_proton || TOOLS.iter().any(|tool| name.starts_with(tool))
}

/// File names in a folder, sorted so that results do not change by chance.
fn list(folder: &Path) -> Vec<String> {
    let entries = fs::read_dir(folder).into_iter().flatten().flatten();
    let mut names: Vec<_> = entries.map(|entry| entry.file_name().to_string_lossy().into_owned()).collect();
    names.sort();
    names
}

fn has_exe_extension(name: &str) -> bool {
    name.to_ascii_lowercase().ends_with(".exe")
}

#[cfg(unix)]
fn is_native_program(name: &str, path: &Path, metadata: &fs::Metadata) -> bool {
    use std::io::Read;
    use std::os::unix::fs::PermissionsExt;
    let is_elf = || {
        let mut magic = [0; 4];
        fs::File::open(path).and_then(|mut file| file.read_exact(&mut magic)).is_ok() && magic == *b"\x7fELF"
    };
    !name.contains('.')
        && metadata.permissions().mode() & 0o111 != 0
        && metadata.len() > SMALL_NATIVE_PROGRAM
        && is_elf()
}

#[cfg(windows)]
fn is_native_program(_name: &str, _path: &Path, _metadata: &fs::Metadata) -> bool {
    false
}

fn find_programs(folder: &Path, depth: usize, programs: &mut Vec<(String, u64)>) {
    for name in list(folder) {
        let path = folder.join(&name);
        let Ok(metadata) = fs::metadata(&path) else { continue };
        if metadata.is_dir() {
            if depth > 0 {
                find_programs(&path, depth - 1, programs);
            }
        } else if metadata.is_file() && (has_exe_extension(&name) || is_native_program(&name, &path, &metadata)) {
            programs.push((name, metadata.len()));
        }
    }
}

fn similar(program: &str, folder: &str) -> bool {
    let program = if has_exe_extension(program) { &program[..program.len() - 4] } else { program };
    let letters = |text: &str| text.to_lowercase().replace(|c: char| !c.is_ascii_alphanumeric(), "");
    let (program, folder) = (letters(program), letters(folder));
    !program.is_empty() && !folder.is_empty() && (program.contains(&folder) || folder.contains(&program))
}

/// The programs of a game, the likeliest first. The user can choose others.
pub fn rank_programs(folder: &Path) -> Vec<String> {
    let mut programs = Vec::new();
    find_programs(folder, SCAN_DEPTH, &mut programs);
    let folder = folder.file_name().unwrap_or_default().to_string_lossy();
    let largest = programs.iter().map(|(_, size)| *size).max();
    let score = |name: &str, size: u64| {
        2 * i32::from(similar(name, &folder)) + 2 * i32::from(Some(size) == largest)
            - 3 * i32::from(is_likely_junk(name))
            - i32::from(size < SMALL_PROGRAM)
    };
    let mut scored: Vec<_> = programs.iter().map(|(name, size)| (Reverse((score(name, *size), *size)), name)).collect();
    scored.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| js::locale_compare(a.1, b.1)));
    let mut seen = HashSet::new();
    scored.into_iter().map(|(_, name)| name.clone()).filter(|name| seen.insert(name.clone())).collect()
}

/// What the launcher starts comes first.
fn candidates(program: Option<String>, folder: Option<&Path>) -> Vec<String> {
    let mut ranked = folder.map(rank_programs).unwrap_or_default();
    if let Some(program) = program {
        ranked.retain(|name| name.to_lowercase() != program.to_lowercase());
        ranked.insert(0, program);
    }
    ranked
}

fn read(path: &Path) -> Result<String> {
    Ok(String::from_utf8_lossy(&fs::read(path)?).into_owned())
}

fn read_json(path: &Path) -> Option<Value> {
    serde_json::from_slice(&fs::read(path).ok()?).ok()
}

fn text(value: &Value) -> Option<String> {
    value.as_str().map(str::to_owned)
}

fn file_name(path: &str) -> String {
    path.trim_end_matches(['/', '\\']).rsplit(['/', '\\']).next().unwrap_or_default().to_owned()
}

fn unescaped(text: &str) -> String {
    let mut result = String::new();
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        result.extend(if c == '\\' { chars.next() } else { Some(c) });
    }
    result
}

/// Valve's `"key" "value"` pairs, without their nesting; keys in lowercase.
fn vdf_pairs(text: &str) -> Vec<(String, String)> {
    static PAIR: OnceLock<Regex> = OnceLock::new();
    let pair = PAIR.get_or_init(|| {
        Regex::new(r#""((?:[^"\\]|\\.)*)"\s+"((?:[^"\\]|\\.)*)""#).expect("a valid pattern")
    });
    pair.captures_iter(text).map(|pair| (unescaped(&pair[1]).to_lowercase(), unescaped(&pair[2]))).collect()
}

fn first_file(paths: impl IntoIterator<Item = PathBuf>) -> Option<Cover> {
    paths.into_iter().find(|path| path.exists()).map(|path| Cover::File { path })
}

fn steam_cover(root: &Path, id: &str) -> Option<Cover> {
    // Steam moved them twice.
    let cache = root.join("appcache/librarycache");
    let folder = cache.join(id);
    let covers = |folder: PathBuf| ["library_600x900.jpg", "library_capsule.jpg"].map(|name| folder.join(name));
    first_file([cache.join(format!("{id}_library_600x900.jpg"))])
        .or_else(|| first_file(covers(folder.clone())))
        .or_else(|| list(&folder).into_iter().find_map(|nested| first_file(covers(folder.join(nested)))))
}

fn steam_game(root: &Path, library: &Path, manifest: &str) -> Option<InstalledGame> {
    const INSTALLED: i64 = 4;
    let fields: HashMap<_, _> = vdf_pairs(&read(&library.join(manifest)).ok()?).into_iter().collect();
    let field = |name: &str| fields.get(name).filter(|value| !value.is_empty());
    let (id, name) = (field("appid")?, field("name")?);
    let flags = field("stateflags").and_then(|flags| js::to_number(Some(&flags.as_str().into())))?;
    if is_steam_tool(name) || flags as i64 & INSTALLED == 0 {
        return None;
    }
    let install_dir = field("installdir").map(|folder| library.join("common").join(folder.trim_start_matches('/')));
    Some(InstalledGame {
        source: Source::Steam,
        name: normalize_title(name),
        source_id: id.clone(),
        process_candidates: candidates(None, install_dir.as_deref()),
        install_dir,
        artwork: steam_cover(root, id),
    })
}

fn steam(root: &Path) -> Result<Vec<InstalledGame>> {
    let libraries = root.join("steamapps/libraryfolders.vdf");
    if !libraries.exists() {
        return Ok(vec![]);
    }
    let paths = vdf_pairs(&read(&libraries)?).into_iter().filter(|(key, _)| key == "path");
    let mut seen = HashSet::new();
    let libraries = paths.map(|(_, path)| PathBuf::from(path)).chain([root.to_owned()]);
    let libraries: Vec<_> = libraries.filter(|path| seen.insert(path.clone())).collect();
    let is_manifest = |name: &String| {
        let id = name.strip_prefix("appmanifest_").and_then(|name| name.strip_suffix(".acf"));
        id.is_some_and(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()))
    };
    Ok(libraries.iter().map(|library| library.join("steamapps")).flat_map(|library| {
        let manifests = list(&library).into_iter().filter(is_manifest);
        manifests.filter_map(|manifest| steam_game(root, &library, &manifest)).collect::<Vec<_>>()
    }).collect())
}

/// Entries of a list in Heroic's files, by id.
fn heroic_library(file: &Path, list: &str) -> HashMap<String, Value> {
    let mut library = read_json(file).unwrap_or_default();
    let Value::Array(games) = library[list].take() else { return HashMap::new() };
    games.into_iter().filter_map(|game| Some((text(&game["app_name"])?, game))).collect()
}

fn heroic_game(id: String, title: Option<String>, install_dir: Option<PathBuf>, program: Option<String>, about: &Value) -> InstalledGame {
    let cover = text(&about["art_cover"]).filter(|url| url.starts_with("https://"));
    InstalledGame {
        source: Source::Heroic,
        name: normalize_title(&title.unwrap_or_else(|| id.clone())),
        source_id: id,
        process_candidates: candidates(program, install_dir.as_deref()),
        install_dir,
        artwork: cover.map(|url| Cover::Url { url }),
    }
}

fn heroic(root: &Path, legendary: &[PathBuf]) -> Vec<InstalledGame> {
    if !root.exists() {
        return vec![];
    }
    let mut games = Vec::new();
    let path = |value: &Value| text(value).map(PathBuf::from);

    let mut epic: Map<String, Value> = Map::new();
    for folder in legendary {
        if let Some(Value::Object(installed)) = read_json(&folder.join("installed.json")) {
            for (id, install) in installed.into_iter().filter(|(_, install)| install.is_object()) {
                epic.entry(id).or_insert(install);
            }
        }
    }
    let library = heroic_library(&root.join("store_cache/legendary_library.json"), "library");
    for (id, install) in epic {
        let about = library.get(&id).unwrap_or(&Value::Null);
        let title = text(&about["title"]).or_else(|| text(&install["title"]));
        let program = install["executable"].as_str().map(file_name);
        games.push(heroic_game(id, title, path(&install["install_path"]), program, about));
    }

    let library = heroic_library(&root.join("store_cache/gog_library.json"), "games");
    let installed = read_json(&root.join("gog_store/installed.json")).unwrap_or_default();
    for install in installed["installed"].as_array().into_iter().flatten() {
        let Some(id) = text(&install["appName"]) else { continue };
        let about = library.get(&id).unwrap_or(&Value::Null);
        games.push(heroic_game(id, text(&about["title"]), path(&install["install_path"]), None, about));
    }

    // Games the user added.
    let own = read_json(&root.join("sideload_apps/library.json")).unwrap_or_default();
    for about in own["games"].as_array().into_iter().flatten() {
        if let (Some(id), Some(title)) = (text(&about["app_name"]), text(&about["title"])) {
            let program = about["install"]["executable"].as_str().map(file_name);
            games.push(heroic_game(id, Some(title), None, program, about));
        }
    }
    games
}

struct LutrisGame {
    name: String,
    slug: String,
}

/// The installed games in Lutris' database, by the name of their settings.
#[cfg(unix)]
fn lutris_titles(database: &Path) -> rusqlite::Result<HashMap<String, LutrisGame>> {
    use rusqlite::{Connection, OpenFlags};
    let database = Connection::open_with_flags(database, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let mut query = database.prepare(
        "SELECT name, slug, configpath FROM games WHERE installed = 1 AND configpath IS NOT NULL",
    )?;
    let rows = query.query_map([], |row| {
        let text = |index| Ok::<_, rusqlite::Error>(row.get_ref(index)?.as_str().ok().map(str::to_owned));
        Ok((text(0)?, text(1)?, text(2)?))
    })?;
    let mut games = HashMap::new();
    for row in rows {
        if let (Some(name), slug, Some(settings)) = row? {
            let slug = slug.unwrap_or_else(|| settings.clone());
            games.insert(settings, LutrisGame { name, slug });
        }
    }
    Ok(games)
}

#[cfg(windows)]
fn lutris_titles(_database: &Path) -> Result<HashMap<String, LutrisGame>> {
    Ok(HashMap::new())
}

/// `exe` in the section `game` of a game's settings.
fn lutris_program(settings: &str) -> Option<String> {
    let mut lines = settings.lines().skip_while(|line| line.trim_end() != "game:").skip(1)
        .take_while(|line| !line.starts_with(|c: char| !c.is_whitespace()));
    let program = lines.find_map(|line| {
        Some(line.trim().strip_prefix("exe:")?.trim()).filter(|program| !program.is_empty())
    })?;
    let unquoted = ['\'', '"'].into_iter()
        .find_map(|quote| program.strip_prefix(quote)?.strip_suffix(quote))
        .unwrap_or(program);
    (!unquoted.is_empty()).then(|| unquoted.to_owned())
}

/// "final-fantasy-vii-1790796165" becomes "Final Fantasy Vii".
fn lutris_title(settings: &str) -> String {
    let title = settings.rsplit_once('-')
        .filter(|(_, time)| time.len() >= 6 && time.bytes().all(|b| b.is_ascii_digit()))
        .map_or(settings, |(title, _)| title);
    let words = title.split('-').filter(|word| !word.is_empty()).map(|word| {
        let mut chars = word.chars();
        chars.next().into_iter().flat_map(char::to_uppercase).chain(chars).collect::<String>()
    });
    words.collect::<Vec<_>>().join(" ")
}

fn lutris(root: &Path) -> Vec<InstalledGame> {
    // Without the database the settings alone still name the games.
    let mut titles = lutris_titles(&root.join("pga.db")).unwrap_or_default();
    let has_titles = !titles.is_empty();
    let folder = root.join("games");
    list(&folder).iter().filter_map(|file| {
        let settings = file.strip_suffix(".yml")?;
        let game = titles.remove(settings);
        // Lutris leaves the settings of removed games behind.
        if has_titles && game.is_none() {
            return None;
        }
        let game = game.unwrap_or_else(|| LutrisGame { name: lutris_title(settings), slug: settings.into() });
        let program = lutris_program(&read(&folder.join(file)).ok()?);
        let install_dir = program.as_ref().and_then(|program| Path::new(program).parent()).map(Path::to_owned);
        let covers = ["coverart", "banners"].into_iter()
            .flat_map(|folder| ["jpg", "png"].map(|end| root.join(folder).join(format!("{}.{end}", game.slug))));
        Some(InstalledGame {
            source: Source::Lutris,
            name: normalize_title(&game.name),
            process_candidates: candidates(program.as_deref().map(file_name), install_dir.as_deref()),
            install_dir,
            artwork: first_file(covers),
            source_id: game.slug,
        })
    }).collect()
}

fn epic_game(root: &Path, file: &str) -> Option<InstalledGame> {
    let game = read_json(&root.join(file))?;
    let name = text(&game["DisplayName"])?;
    // Unreal Engine and its plugins are listed too.
    let categories = game["AppCategories"].as_array().filter(|categories| !categories.is_empty());
    if categories.is_some_and(|categories| !categories.iter().any(|category| category == "games"))
        || game["bIsIncompleteInstall"] == true
    {
        return None;
    }
    let install_dir = text(&game["InstallLocation"]).map(PathBuf::from);
    let program = game["LaunchExecutable"].as_str().filter(|program| !program.is_empty()).map(file_name);
    Some(InstalledGame {
        source: Source::Epic,
        name: normalize_title(&name),
        source_id: text(&game["AppName"]).unwrap_or_else(|| file.into()),
        process_candidates: candidates(program, install_dir.as_deref()),
        install_dir,
        artwork: None,
    })
}

fn epic(root: &Path) -> Vec<InstalledGame> {
    let manifests = list(root).into_iter().filter(|file| file.to_ascii_lowercase().ends_with(".item"));
    manifests.filter_map(|file| epic_game(root, &file)).collect()
}

/// Every installed game once, though launchers may share folders.
pub fn scan(roots: &Roots) -> Vec<InstalledGame> {
    let steam = roots.steam.iter().flat_map(|root| {
        steam(root).unwrap_or_else(|error| {
            log::warn!("Reading Steam's games in {} failed: {error}", root.display());
            vec![]
        })
    });
    let heroic = roots.heroic.iter().flat_map(|root| heroic(root, &roots.legendary));
    let games = steam.chain(heroic)
        .chain(roots.lutris.iter().flat_map(|root| lutris(root)))
        .chain(roots.epic.iter().flat_map(|root| epic(root)));
    let mut seen = HashSet::new();
    games.filter(|game| seen.insert(game.name.to_lowercase())).collect()
}
