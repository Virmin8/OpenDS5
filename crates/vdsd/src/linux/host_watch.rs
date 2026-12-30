// SPDX-License-Identifier: MIT
//! Restores the controller after a native game. Such a game opens the virtual
//! controller's hidraw node and changes lights and triggers for its session.
//! vdsd watches who has the node open and puts the state from before back
//! once the game closes it.

use super::check;
use std::collections::HashSet;
use std::ffi::CString;
use std::fs::{self, File};
use std::io::{self, Read};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd};
use std::path::Path;
use vds_core::bridge::Port;
use vds_core::log::{Level, Logger, Scope};
use vds_protocol::state::HostState;

/// `/dev/hidrawN` of the device whose sysfs path contains `marker`.
pub fn port_hidraw(marker: &str) -> Option<String> {
    fs::read_dir("/sys/class/hidraw").ok()?.flatten().find_map(|entry| {
        let device = fs::canonicalize(entry.path().join("device")).ok()?;
        device.to_str()?.contains(marker).then(|| format!("/dev/{}", entry.file_name().display()))
    })
}

/// Processes other than this one that have `node` open.
fn openers(node: &str) -> HashSet<u32> {
    let has_node_open = |process: &Path| {
        fs::read_dir(process.join("fd")).is_ok_and(|mut files| {
            files.any(|file| {
                file.and_then(|file| fs::read_link(file.path()))
                    .is_ok_and(|target| target == Path::new(node))
            })
        })
    };
    let Ok(processes) = fs::read_dir("/proc") else { return HashSet::new() };
    processes
        .flatten()
        .filter_map(|process| Some((process.file_name().to_str()?.parse().ok()?, process.path())))
        .filter(|(pid, path)| *pid != std::process::id() && has_node_open(path))
        .map(|(pid, _)| pid)
        .collect()
}

fn process_name(pid: u32) -> String {
    let name = fs::read_to_string(format!("/proc/{pid}/comm")).unwrap_or_default();
    if name.trim_end().is_empty() { "?".into() } else { name.trim_end().into() }
}

/// Opens and closes of the watched nodes.
pub struct Inotify(File);

impl Inotify {
    pub fn new() -> io::Result<Self> {
        // SAFETY: the new descriptor is owned at once.
        let fd = unsafe {
            OwnedFd::from_raw_fd(check(libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC))?)
        };
        Ok(Self(fd.into()))
    }

    pub fn fd(&self) -> BorrowedFd<'_> {
        self.0.as_fd()
    }

    fn add(&self, node: &str) -> Option<i32> {
        let node = CString::new(node).ok()?;
        let events = libc::IN_OPEN | libc::IN_CLOSE;
        // SAFETY: a valid C string.
        check(unsafe { libc::inotify_add_watch(self.0.as_raw_fd(), node.as_ptr(), events) }).ok()
    }

    /// Watches with new events, and whether the node is gone.
    pub fn events(&self) -> Vec<(i32, bool)> {
        const HEADER: usize = size_of::<libc::inotify_event>();
        let mut events: Vec<(i32, bool)> = Vec::new();
        let mut buffer = [0u8; 4096];
        while let Ok(size @ 1..) = (&self.0).read(&mut buffer) {
            let mut rest = &buffer[..size];
            // wd, mask, cookie, name length, name
            while let Some((header, name)) = rest.split_first_chunk::<HEADER>() {
                let field = |at: usize| u32::from_ne_bytes([0, 1, 2, 3].map(|i| header[at + i]));
                let watch = field(0) as i32;
                let gone = field(4) & libc::IN_IGNORED != 0;
                match events.iter_mut().find(|(known, _)| *known == watch) {
                    Some(event) => event.1 |= gone,
                    None => events.push((watch, gone)),
                }
                rest = name.get(field(12) as usize..).unwrap_or_default();
            }
        }
        events
    }
}

/// The programs using one port's hidraw node.
pub struct HostWatch {
    node: String,
    pub watch: i32,
    /// Had it open from the start (Steam, say); they are not games.
    baseline: HashSet<u32>,
    /// In opening order, each with the output state from just before. When
    /// the latest closes, its snapshot is restored.
    sessions: Vec<(u32, HostState)>,
}

impl HostWatch {
    pub fn start(inotify: &Inotify, node: String) -> Option<Self> {
        let watch = inotify.add(&node)?;
        let baseline = openers(&node);
        Some(Self { node, watch, baseline, sessions: Vec::new() })
    }

    pub fn stop(self, inotify: &Inotify) {
        // SAFETY: a plain system call; a watch that is already gone is fine.
        unsafe { libc::inotify_rm_watch(inotify.0.as_raw_fd(), self.watch) };
    }

    pub fn node(&self) -> &str {
        &self.node
    }

    /// Looks again at who has the node open; true when the output state was
    /// restored and should go to the controller.
    pub fn update(&mut self, port: &mut Port, logger: &dyn Logger) -> bool {
        self.apply(&openers(&self.node), port, logger)
    }

    fn apply(&mut self, openers: &HashSet<u32>, port: &mut Port, logger: &dyn Logger) -> bool {
        let path = port.path.clone();
        let log = |text: String| logger.log(Scope::Host, Level::Info, &format!("{path} {text}"));
        self.baseline.retain(|pid| openers.contains(pid));
        let mut restored = false;
        for index in (0..self.sessions.len()).rev() {
            if openers.contains(&self.sessions[index].0) {
                continue;
            }
            let (pid, before) = self.sessions.remove(index);
            log(format!("pid {pid} closed the controller"));
            // An earlier program hands its older snapshot to the next one.
            match self.sessions.get_mut(index) {
                Some((_, next)) => *next = before,
                None => {
                    port.output_state.restore_host_state(before);
                    restored = true;
                }
            }
        }
        for &pid in openers {
            if !self.baseline.contains(&pid) && !self.sessions.iter().any(|(known, _)| *known == pid) {
                self.sessions.push((pid, port.output_state.host_state()));
                log(format!("{} (pid {pid}) opened the controller", process_name(pid)));
            }
        }
        if restored {
            log("restored lights and output state after a native game closed the controller".into());
        }
        restored
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::{Command, Stdio};
    use vds_core::log::NoLog;

    /// A host report that sets the light bar.
    fn light(port: &mut Port, color: [u8; 3]) {
        let mut report = [0; 48];
        report[..3].copy_from_slice(&[0x02, 0x04, 0x04]);
        report[45..].copy_from_slice(&color);
        assert!(port.output_state.apply_usb_output_report(&report));
    }

    #[test]
    fn sessions_restore_in_order() {
        let mut port = Port::new("port").unwrap();
        let mut watch = HostWatch {
            node: String::new(), watch: 1, baseline: HashSet::from([1]), sessions: Vec::new(),
        };
        let mut open = |pids: &[u32], port: &mut Port| {
            watch.apply(&pids.iter().copied().collect(), port, &NoLog)
        };
        let color = |port: &Port| port.output_state.state()[44..47].to_vec();
        light(&mut port, [1; 3]);
        assert!(!open(&[1, 2], &mut port));
        light(&mut port, [2; 3]);
        assert!(!open(&[1, 2, 3], &mut port));
        light(&mut port, [3; 3]);
        // The earlier one closes: nothing changes yet, its snapshot moves on.
        assert!(!open(&[1, 3], &mut port));
        assert_eq!(color(&port), [3; 3]);
        assert!(open(&[1], &mut port));
        assert_eq!(color(&port), [1; 3]);
        // The baseline program closing and reopening makes it a session.
        assert!(!open(&[], &mut port));
        assert!(!open(&[1], &mut port));
        light(&mut port, [4; 3]);
        assert!(open(&[], &mut port));
        assert_eq!(color(&port), [1; 3]);
    }

    #[test]
    fn finds_openers_and_events() {
        let path = std::env::temp_dir().join(format!("vdsd-node-{}", std::process::id()));
        let node = path.to_str().unwrap();
        let held = File::create(&path).unwrap();
        let inotify = Inotify::new().unwrap();
        let watch = HostWatch::start(&inotify, node.into()).unwrap();
        assert!(watch.baseline.is_empty() && inotify.events().is_empty());
        let mut child = Command::new("sleep").arg("60").stdin(File::open(&path).unwrap())
            .stdout(Stdio::null()).spawn().unwrap();
        assert_eq!(openers(node), HashSet::from([child.id()]));
        assert_eq!(inotify.events(), [(watch.watch, false)]);
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(openers(node).is_empty());
        drop(held);
        fs::remove_file(&path).unwrap();
        assert_eq!(inotify.events(), [(watch.watch, true)]);
    }
}
