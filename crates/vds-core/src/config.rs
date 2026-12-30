// SPDX-License-Identifier: MIT
//! The database of controllers vdsd bridges (/var/lib/vds/vdsd.db).

use crate::{Error, Result, err, jsonl};
use std::fs::{self, File};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

pub const MAX_PORTS: u32 = 4;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Profile {
    #[default]
    Unspecified,
    Ds5,
    Dse,
}

impl Profile {
    pub fn parse(text: &str) -> Result<Self> {
        match text {
            "" => Ok(Self::Unspecified),
            "ds5" => Ok(Self::Ds5),
            "dse" => Ok(Self::Dse),
            _ => err(format!("unknown profile: {text}")),
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Unspecified => "",
            Self::Ds5 => "ds5",
            Self::Dse => "dse",
        }
    }
}

/// Up to `max` leading hex digits, or `None` without any.
fn leading_hex(text: &str, max: usize) -> Option<u32> {
    let digits = text.bytes().take(max).take_while(u8::is_ascii_hexdigit).count();
    u32::from_str_radix(&text[..digits], 16).ok()
}

impl Profile {
    /// The DualSense model behind a modalias from BlueZ (`usb:v054Cp0CE6d0100`)
    /// or the kernel (`hid:b0005g0001v0000054Cp00000CE6`).
    pub fn from_modalias(modalias: &str) -> Option<Self> {
        let (_, vendor) = modalias.split_once('v')?;
        let (_, product) = vendor.split_once('p')?;
        let digits = if modalias.contains("usb:") { 4 } else { 8 };
        match (leading_hex(vendor, digits)? as u16, leading_hex(product, digits)? as u16) {
            (0x054c, 0x0ce6) => Some(Self::Ds5),
            (0x054c, 0x0df2) => Some(Self::Dse),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ControllerConfig {
    pub address: String,
    pub profile: Profile,
    /// Empty allows every port.
    pub ports: Vec<u32>,
}

impl ControllerConfig {
    pub fn allows_port(&self, port: u32) -> bool {
        self.ports.is_empty() || self.ports.contains(&port)
    }

    /// The first allowed port that is available and not occupied.
    pub fn select_port(&self, available: &[u32], occupied: &[u32]) -> Option<u32> {
        (0..MAX_PORTS).find(|port| {
            self.allows_port(*port) && available.contains(port) && !occupied.contains(port)
        })
    }
}

/// A paired controller the user can attach.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ControllerTarget {
    pub address: String,
    pub name: String,
    pub profile: Profile,
    pub online: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ConfigDb {
    pub controllers: Vec<ControllerConfig>,
}

/// Lowercase `aa:bb:cc:dd:ee:ff`.
pub fn normalize_address(address: &str) -> Result<String> {
    let valid = address.len() == 17
        && address.bytes().enumerate().all(|(i, byte)| {
            if i % 3 == 2 { byte == b':' } else { byte.is_ascii_hexdigit() }
        });
    if valid { Ok(address.to_ascii_lowercase()) } else { err(format!("invalid Bluetooth address: {address}")) }
}

fn validate_ports(ports: &mut [u32]) -> Result<()> {
    ports.sort_unstable();
    if let Some(pair) = ports.windows(2).find(|pair| pair[0] == pair[1]) {
        return err(format!("duplicate port: {}", pair[0]));
    }
    match ports.iter().find(|port| **port >= MAX_PORTS) {
        Some(port) => err(format!("port must be in range 0..{}: {port}", MAX_PORTS - 1)),
        None => Ok(()),
    }
}

/// Parses `0,1,3`; empty text allows every port.
pub fn parse_ports(text: &str) -> Result<Vec<u32>> {
    if text.is_empty() {
        return Ok(Vec::new());
    }
    let parts: Vec<&str> = text.split(',').collect();
    if parts.contains(&"") {
        return err("empty port in ports list");
    }
    let mut ports = parts
        .into_iter()
        .map(|part| {
            if !part.bytes().all(|byte| byte.is_ascii_digit()) {
                return err(format!("port must be a number: {part}"));
            }
            part.parse().map_err(|_| Error(format!("port number overflow: {part}")))
        })
        .collect::<Result<Vec<u32>>>()?;
    validate_ports(&mut ports)?;
    Ok(ports)
}

pub fn format_ports(ports: &[u32]) -> String {
    ports.iter().map(u32::to_string).collect::<Vec<_>>().join(",")
}

const PORT_PREFIX: &str = if cfg!(windows) { r"\\.\vds" } else { "/dev/vds" };

pub fn port_path(port: u32) -> String {
    format!("{PORT_PREFIX}{port}")
}

pub fn port_from_path(path: &str) -> Option<u32> {
    let digits = path.strip_prefix(PORT_PREFIX)?;
    if !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok().filter(|port| *port < MAX_PORTS)
}

impl ConfigDb {
    /// `address` must be a valid address in any case.
    pub fn find(&self, address: &str) -> Result<Option<&ControllerConfig>> {
        let address = normalize_address(address)?;
        Ok(self.controllers.iter().find(|config| config.address == address))
    }

    pub fn upsert(&mut self, mut config: ControllerConfig) -> Result<()> {
        config.address = normalize_address(&config.address)?;
        validate_ports(&mut config.ports)?;
        match self.controllers.iter_mut().find(|existing| existing.address == config.address) {
            Some(existing) => *existing = config,
            None => self.controllers.push(config),
        }
        Ok(())
    }

    pub fn remove(&mut self, address: &str) -> Result<bool> {
        let address = normalize_address(address)?;
        let before = self.controllers.len();
        self.controllers.retain(|config| config.address != address);
        Ok(self.controllers.len() != before)
    }

    /// Every controller needs at least one allowed port among `devices`.
    pub fn validate_assignments(&self, devices: &[String]) -> Result<()> {
        if self.controllers.is_empty() {
            return Ok(());
        }
        if devices.is_empty() {
            return err("virtual port provider unavailable");
        }
        let available: Vec<u32> = devices.iter().filter_map(|path| port_from_path(path)).collect();
        match self.controllers.iter().find(|config| {
            !config.ports.is_empty() && !config.ports.iter().any(|port| available.contains(port))
        }) {
            Some(config) => err(format!("no allowed virtual port for {}", config.address)),
            None => Ok(()),
        }
    }

    pub fn parse(text: &str) -> Result<Self> {
        let mut db = Self::default();
        for (index, line) in text.split('\n').enumerate() {
            let line = line.strip_suffix('\r').unwrap_or(line);
            if line.is_empty() {
                continue;
            }
            let number = index + 1;
            let context = format!("config record at line {number}");
            let fields = jsonl::parse_object(line, &context)?;
            jsonl::reject_unknown(&fields, &["address", "profile", "ports"], &context)?;
            let mut config = ControllerConfig {
                address: normalize_address(jsonl::require_string(&fields, "address", &context)?)?,
                profile: Profile::parse(jsonl::require_string(&fields, "profile", &context)?)?,
                ports: jsonl::require_array(&fields, "ports", &context)?.to_vec(),
            };
            validate_ports(&mut config.ports)?;
            if db.controllers.iter().any(|existing| existing.address == config.address) {
                return err(format!("duplicate controller address at line {number}"));
            }
            db.controllers.push(config);
        }
        Ok(db)
    }

    pub fn serialize(&self) -> String {
        self.controllers
            .iter()
            .map(|config| {
                jsonl::Object::default()
                    .string("address", &config.address)
                    .string("profile", config.profile.name())
                    .array("ports", &config.ports)
                    .line()
            })
            .collect()
    }

    pub fn load(path: &Path) -> Result<Self> {
        let _lock = lock(path)?;
        Self::parse(&read(path)?)
    }

    /// Reads, changes and writes the database under one lock.
    pub fn update(path: &Path, change: impl FnOnce(&mut Self) -> Result<()>) -> Result<Self> {
        let _lock = lock(path)?;
        let mut db = Self::parse(&read(path)?)?;
        change(&mut db)?;
        write_atomic(path, &db.serialize())?;
        Ok(db)
    }
}

fn io<T>(result: std::io::Result<T>, what: &str, path: &Path) -> Result<T> {
    result.map_err(|error| Error(format!("failed to {what} {}: {error}", path.display())))
}

fn directory(path: &Path) -> PathBuf {
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.to_path_buf(),
        _ => PathBuf::from("."),
    }
}

/// vdsctl users in the file's group may read and write it.
#[cfg(unix)]
fn set_mode(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o660))
}

#[cfg(not(unix))]
fn set_mode(_: &Path) -> std::io::Result<()> {
    Ok(())
}

/// Held until the returned file is dropped.
#[cfg(unix)]
fn lock(path: &Path) -> Result<File> {
    let directory = directory(path);
    io(fs::create_dir_all(&directory), "create DB directory", &directory)?;
    let file = io(File::open(&directory), "open DB directory", &directory)?;
    io(file.lock(), "lock DB directory", &directory)?;
    match set_mode(path) {
        Err(error) if error.kind() != ErrorKind::NotFound => io(Err(error), "chmod", path)?,
        _ => {}
    }
    Ok(file)
}

/// Windows cannot lock a directory, so it locks a file beside the database.
#[cfg(not(unix))]
fn lock(path: &Path) -> Result<File> {
    let directory = directory(path);
    io(fs::create_dir_all(&directory), "create DB directory", &directory)?;
    let lock_path = path.with_added_extension("lock");
    let file = io(File::create(&lock_path), "open", &lock_path)?;
    io(file.lock(), "lock", &lock_path)?;
    Ok(file)
}

fn read(path: &Path) -> Result<String> {
    match fs::read(path) {
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(String::new()),
        result => Ok(String::from_utf8_lossy(&io(result, "read", path)?).into_owned()),
    }
}

fn write_atomic(path: &Path, text: &str) -> Result<()> {
    let tmp = path.with_added_extension("tmp");
    let mut file = io(File::create(&tmp), "open", &tmp)?;
    io(set_mode(&tmp), "chmod", &tmp)?;
    io(file.write_all(text.as_bytes()), "write", &tmp)?;
    io(file.sync_all(), "fsync", &tmp)?;
    drop(file);
    io(fs::rename(&tmp, path), "rename", &tmp)?;
    #[cfg(unix)]
    {
        let directory = directory(path);
        io(File::open(&directory).and_then(|dir| dir.sync_all()), "fsync DB directory", &directory)?;
    }
    Ok(())
}
