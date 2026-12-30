// SPDX-License-Identifier: AGPL-3.0-only
//! New versions: looked up on GitHub, downloaded, verified and put in place.

use crate::setup::{Reinstall, decide_reinstall};
use crate::{Result, http};
use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::cmp::Ordering;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

pub const RELEASES_PAGE: &str = "https://github.com/Virmin8/OpenDS5/releases/latest";
const LATEST_RELEASE: &str = "https://api.github.com/repos/Virmin8/OpenDS5/releases/latest";
const CHECK_INTERVAL_MS: u64 = 48 * 60 * 60 * 1_000;
const MAX_TEXT_BYTES: usize = 4_194_304;
const PACKAGES: [&str; 2] = ["opends5-bin-", "opends5-"];
pub const PACMAN_DATABASE: &str = "/var/lib/pacman/local";

/// How this copy of the app was installed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Install {
    AppImage(PathBuf),
    /// By a package manager, which also updates it.
    Package,
    NixOs,
    /// Updates are downloaded into this folder.
    Windows(PathBuf),
    /// Built by hand; only told about new versions.
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Manager {
    NixOs,
    Package,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Retry {
    Download,
    Rebuild,
}

/// What the interface shows.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(tag = "phase", rename_all = "lowercase", rename_all_fields = "camelCase")]
pub enum State {
    #[default]
    Idle,
    Offer { version: String, current_version: String, notes: String, size_bytes: u64 },
    /// Someone else installs it.
    Notify { version: String, url: String, manager: Manager },
    Downloading { version: String, received: u64, total: u64 },
    Verifying { version: String },
    Installing { version: String, step: String, index: u64, total: usize },
    Restart { version: String },
    Failed { version: String, message: String, retry: Retry },
    /// The app may not replace itself.
    ReadOnly { version: String, url: String },
}

impl State {
    /// The version to announce, with what to do about it.
    pub fn announcement(&self) -> Option<(&str, &'static str)> {
        match self {
            Self::Offer { version, .. } => Some((version, "Open OpenDS5 to update.")),
            Self::Notify { version, manager: Manager::Package, .. } => {
                Some((version, "Update it with sudo pacman -Syu or your system updater."))
            }
            Self::Notify { version, .. } | Self::ReadOnly { version, .. } => {
                Some((version, "Open OpenDS5 to see the release."))
            }
            _ => None,
        }
    }
}

#[derive(Clone, Debug)]
struct Asset {
    name: String,
    url: String,
    size: u64,
}

#[derive(Clone, Debug)]
struct Offer {
    version: String,
    notes: String,
    asset: Asset,
    checksum_url: String,
}

/// Compares versions; `1.8.0-beta` comes before `1.8.0`.
pub fn compare_versions(a: &str, b: &str) -> Ordering {
    fn parts(version: &str) -> ([u64; 3], Option<&str>) {
        let mut parts = version.strip_prefix('v').unwrap_or(version).split('-');
        let mut numbers = parts.next().unwrap_or_default().split('.').map(|number| {
            let end = number.find(|c: char| !c.is_ascii_digit()).unwrap_or(number.len());
            number[..end].parse().unwrap_or(0)
        });
        (std::array::from_fn(|_| numbers.next().unwrap_or(0)), parts.next())
    }
    let ((a, a_pre), (b, b_pre)) = (parts(a), parts(b));
    a.cmp(&b).then_with(|| match (a_pre, b_pre) {
        (None, Some(_)) => Ordering::Greater,
        (Some(_), None) => Ordering::Less,
        (a, b) => a.cmp(&b),
    })
}

/// The newer version in GitHub's answer, if there is one for this system.
fn find_offer(release: &Value, current: &str, skipped: &[String], windows: bool) -> Option<Offer> {
    let tag = release["tag_name"].as_str()?;
    let version = tag.strip_prefix('v').unwrap_or(tag).to_owned();
    if release["draft"] == true || release["prerelease"] == true
        || skipped.contains(&version) || compare_versions(&version, current).is_le()
    {
        return None;
    }
    let assets: Vec<_> = release["assets"].as_array()?.iter().filter_map(|asset| Some(Asset {
        name: asset["name"].as_str()?.into(),
        url: asset["browser_download_url"].as_str()?.into(),
        size: asset["size"].as_u64().unwrap_or(0),
    })).collect();
    let is_ours = |name: &str| if windows {
        let name = name.to_ascii_lowercase();
        let version = name.strip_prefix("opends5-companion-setup-").and_then(|name| name.strip_suffix(".exe"));
        version.is_some_and(|version| !version.is_empty())
    } else {
        name.ends_with(".AppImage")
    };
    let asset = assets.iter().find(|asset| is_ours(&asset.name))?.clone();
    let checksum = format!("{}.sha256", asset.name);
    let checksum_url = assets.into_iter().find(|asset| asset.name == checksum)?.url;
    Some(Offer { version, notes: release["body"].as_str().unwrap_or_default().into(), asset, checksum_url })
}

/// Takes a piece of a file, what has arrived so far and the whole size.
pub type Piece<'a> = &'a mut dyn FnMut(&[u8], u64, u64) -> Result<()>;

/// The internet.
pub trait Net: Send + Sync {
    fn text(&self, url: &str) -> Result<String>;
    fn download(&self, url: &str, piece: Piece) -> Result<()>;
}

pub struct Internet;

impl Net for Internet {
    fn text(&self, url: &str) -> Result<String> {
        http::get_text(url, MAX_TEXT_BYTES)
    }

    fn download(&self, url: &str, piece: Piece) -> Result<()> {
        http::download(url, piece)
    }
}

pub struct Updater {
    version: String,
    install: Install,
    net: Box<dyn Net>,
    changed: Box<dyn Fn(&State) + Send + Sync>,
    state: Mutex<State>,
    offer: Mutex<Option<Offer>>,
    /// The verified installer that a restart runs (Windows).
    installer: Mutex<Option<PathBuf>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Beside the app: only within a file system a file can be replaced at once.
fn temporary(app: &Path) -> PathBuf {
    app.with_file_name(format!(".{}.download", app.file_name().unwrap_or_default().to_string_lossy()))
}

fn may_replace(app: &Path) -> bool {
    let probe = app.with_file_name(format!(".opends5-write-test-{}", std::process::id()));
    let writable = File::create_new(&probe).is_ok();
    let _ = fs::remove_file(probe);
    writable
}

fn checksum(text: &str) -> Option<String> {
    let sum = text.split_whitespace().next()?;
    (sum.len() == 64 && sum.bytes().all(|b| b.is_ascii_hexdigit())).then(|| sum.to_ascii_lowercase())
}

/// The running app keeps the old file open, so this is safe meanwhile.
fn replace(new: &Path, app: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(new, fs::Permissions::from_mode(0o755))?;
    }
    Ok(fs::rename(new, app)?)
}

/// Whether it is time to look again; also after the clock was set back.
pub fn is_check_due(last: u64, now: u64) -> bool {
    last == 0 || last > now || now - last >= CHECK_INTERVAL_MS
}

impl Updater {
    pub fn new(version: &str, install: Install, net: Box<dyn Net>, changed: Box<dyn Fn(&State) + Send + Sync>) -> Self {
        Self {
            version: version.into(),
            install,
            net,
            changed,
            state: Mutex::default(),
            offer: Mutex::default(),
            installer: Mutex::default(),
        }
    }

    pub fn state(&self) -> State {
        lock(&self.state).clone()
    }

    pub fn install(&self) -> &Install {
        &self.install
    }

    pub fn installer(&self) -> Option<PathBuf> {
        lock(&self.installer).clone()
    }

    fn set(&self, state: State) {
        lock(&self.state).clone_from(&state);
        (self.changed)(&state);
    }

    /// Looks for a new version. Fails when GitHub does not answer.
    pub fn check(&self, skipped: &[String]) -> Result<State> {
        let url = std::env::var("OPENDS5_UPDATE_RELEASE_URL").unwrap_or_else(|_| LATEST_RELEASE.into());
        let release = self.net.text(&url).and_then(|text| Ok(serde_json::from_str::<Value>(&text)?));
        let windows = matches!(self.install, Install::Windows(_));
        let offer = release.as_ref().ok().and_then(|release| find_offer(release, &self.version, skipped, windows));
        lock(&self.offer).clone_from(&offer);
        self.set(match offer {
            None => State::Idle,
            Some(Offer { version, notes, asset, .. }) => match &self.install {
                Install::NixOs => State::Notify { version, url: asset.url, manager: Manager::NixOs },
                Install::Package => State::Notify { version, url: asset.url, manager: Manager::Package },
                Install::AppImage(app) if !may_replace(app) => State::ReadOnly { version, url: asset.url },
                Install::Other => State::ReadOnly { version, url: asset.url },
                _ => State::Offer { version, current_version: self.version.clone(), notes, size_bytes: asset.size },
            },
        });
        release.map(|_| self.state())
    }

    /// Downloads and installs what `check` found. The driver has to wait for
    /// the new version to run.
    pub fn start(&self) {
        let Some(offer) = lock(&self.offer).clone() else { return };
        let version = offer.version.clone();
        let failed = |message: &str| State::Failed {
            version: version.clone(), message: message.into(), retry: Retry::Download,
        };
        let file = match &self.install {
            Install::AppImage(app) => temporary(app),
            Install::Windows(folder) => folder.join(format!("OpenDS5-Companion-Setup-{version}.exe")),
            _ => return,
        };
        *lock(&self.installer) = None;
        let state = match self.download(&offer, &file) {
            Err(error) => {
                log::warn!("The update's download failed: {error}");
                failed("The download was interrupted.")
            }
            Ok(false) => failed("The download didn't verify."),
            Ok(true) => match &self.install {
                Install::AppImage(app) => match replace(&file, app) {
                    Ok(()) => State::Restart { version: version.clone() },
                    Err(error) => {
                        log::warn!("Installing the update failed: {error}");
                        failed("OpenDS5 downloaded the update but couldn't install it.")
                    }
                },
                _ => {
                    *lock(&self.installer) = Some(file.clone());
                    State::Restart { version: version.clone() }
                }
            },
        };
        if matches!(state, State::Failed { .. }) {
            let _ = fs::remove_file(&file);
        }
        self.set(state);
    }

    /// Returns whether the file is what the release says.
    fn download(&self, offer: &Offer, path: &Path) -> Result<bool> {
        let version = &offer.version;
        let progress = |received, total| self.set(State::Downloading { version: version.clone(), received, total });
        progress(0, offer.asset.size);
        fs::create_dir_all(path.parent().ok_or("no folder")?)?;
        let mut file = File::create(path)?;
        let mut hash = Sha256::new();
        let mut shown = 0;
        self.net.download(&offer.asset.url, &mut |piece, received, total| {
            file.write_all(piece)?;
            hash.update(piece);
            let percent = (received * 100).checked_div(total).unwrap_or(received >> 20);
            if percent != shown {
                shown = percent;
                progress(received, total);
            }
            Ok(())
        })?;
        // Before it replaces anything, for when the power fails.
        file.sync_all()?;
        self.set(State::Verifying { version: version.clone() });
        let expected = checksum(&self.net.text(&offer.checksum_url)?);
        let actual: String = hash.finalize().iter().map(|byte| format!("{byte:02x}")).collect();
        Ok(expected == Some(actual))
    }

    /// The package manager replaced the running app.
    pub fn package_upgraded(&self, version: &str) {
        if matches!(self.state(), State::Idle | State::Notify { .. } | State::ReadOnly { .. } | State::Restart { .. }) {
            self.set(State::Restart { version: version.into() });
        }
    }

    /// Removes what an interrupted download or the last update left.
    pub fn clean_up(&self) {
        // Mostly there is nothing.
        let _ = match &self.install {
            Install::AppImage(app) => fs::remove_file(temporary(app)),
            Install::Windows(folder) if self.installer().is_none() => fs::remove_dir_all(folder),
            _ => Ok(()),
        };
    }

    /// Reinstalls the driver after an update that changed it. `recorded` is
    /// the hash of the installed one's sources; returns the one to record.
    /// `install` runs the installer and reports its progress.
    pub fn update_driver(
        &self,
        recorded: &str,
        bundled: Option<String>,
        installed_version: Option<&str>,
        install: impl FnOnce(&mut dyn FnMut(Value)) -> i32,
    ) -> Option<String> {
        if matches!(self.install, Install::NixOs | Install::Windows(_) | Install::Other) {
            return None;
        }
        let bundled = bundled?;
        match decide_reinstall(&bundled, recorded, installed_version, &self.version) {
            Reinstall::No => return None,
            Reinstall::Note => return Some(bundled),
            Reinstall::Yes => {}
        }
        let version = &self.version;
        let show = |step: &str, index, total| {
            self.set(State::Installing { version: version.clone(), step: step.into(), index, total });
        };
        show("Preparing…", 0, 1);
        let mut steps = Vec::new();
        let exit = install(&mut |event| {
            if event["event"] == "plan" {
                steps = event["steps"].as_array().cloned().unwrap_or_default();
            } else if event["event"] == "step" && event["status"] == "start" {
                let index = event["index"].as_u64().unwrap_or(0);
                let step = steps.get(index as usize).and_then(Value::as_str);
                show(step.unwrap_or("Working…"), index, steps.len().max(1));
            }
        });
        if exit != 0 {
            self.set(State::Failed {
                version: version.clone(),
                message: "OpenDS5 updated, but the controller driver didn't install.".into(),
                retry: Retry::Rebuild,
            });
            return None;
        }
        self.set(State::Idle);
        Some(bundled)
    }
}

/// The version pacman has installed.
pub fn package_version(database: &Path) -> Option<String> {
    fs::read_dir(database).ok()?.flatten().find_map(|entry| {
        let name = entry.file_name();
        let name = name.to_str()?;
        let (version, release) = PACKAGES.iter().find_map(|package| name.strip_prefix(package))?.split_once('-')?;
        (version.starts_with(|c: char| c.is_ascii_digit()) && !release.is_empty() && !release.contains('-')).then(|| version.to_owned())
    })
}

/// Notices when pacman replaces the running app.
pub struct PackageWatch {
    database: PathBuf,
    announced: String,
}

impl PackageWatch {
    pub fn new(database: PathBuf, running: &str) -> Self {
        Self { database, announced: running.into() }
    }

    /// A newer version, once pacman is done with it.
    pub fn check(&mut self) -> Option<String> {
        if self.database.with_file_name("db.lck").exists() {
            return None;
        }
        let installed = package_version(&self.database)?;
        if compare_versions(&installed, &self.announced).is_le() {
            return None;
        }
        self.announced.clone_from(&installed);
        Some(installed)
    }
}

pub fn is_nixos(os_release: &str) -> bool {
    os_release.lines().any(|line| {
        let id = line.get(..3).filter(|key| key.eq_ignore_ascii_case("ID=")).map(|_| line[3..].trim_end());
        id.is_some_and(|id| id.trim_matches(['"', '\'']).eq_ignore_ascii_case("nixos"))
    })
}
