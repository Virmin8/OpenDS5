// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (C) 2026 Jihong Min <hurryman2212@gmail.com>
//! The main loop: one thread moves everything between the controllers, the
//! virtual USB ports and the control socket.

use super::clients::ControlSocket;
use super::host_watch::{HostWatch, Inotify};
use super::l2cap::{Channel, LINK_ERROR, Link, Listener};
use super::mode::BluetoothMode;
use super::rssi::RssiPoller;
use super::sleep::SleepWatcher;
use super::system::{System, VirtualUsb};
use super::poll_all;
use crate::options::Options;
use std::fs::File;
use std::io;
use std::os::fd::{AsRawFd, BorrowedFd, OwnedFd};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::{Duration, Instant};
use vds_core::bridge::{Bluetooth, BridgeSettings, Env, Port};
use vds_core::companion::Runtime;
use vds_core::config::{self, ConfigDb, ControllerConfig, port_path};
use vds_core::control::{self, Control, ControllerStatus, PortStatus};
use vds_core::jsonl::Object;
use vds_core::log::{FileLogger, Level, Logger, Scope};
use vds_core::{Error, Result};
use vds_protocol::frame::MAX_PAYLOAD;
use vds_protocol::persona::HostPersona;
use vds_usbip::profile::{DS5, DSE, Profile};

/// Frames or packets taken from one source before the others get a turn.
const MAX_PER_WAKE: usize = 64;
const PREEMPT_WAIT: Duration = Duration::from_secs(2);
const PREEMPT_POLL: Duration = Duration::from_millis(100);
/// Retrying the listener, asking BlueZ and looking for hidraw nodes.
const SLOW_POLL: Duration = Duration::from_secs(2);
const MAX_SLEEP: Duration = Duration::from_secs(60);

/// Set by signal handlers.
#[derive(Default)]
pub struct Signals {
    pub stop: AtomicBool,
    pub reopen_log: AtomicBool,
}

struct Slot<U> {
    port: Port,
    usb: U,
    watch: Option<HostWatch>,
}

/// A registered controller.
#[derive(Default)]
struct Controller {
    config: ControllerConfig,
    /// Index of its port while it uses one.
    slot: Option<usize>,
    model: Option<&'static Profile>,
    link: Option<Link>,
    /// Channels accepted so far, until both are there.
    pending: [Option<OwnedFd>; 2],
    /// Plugged into the virtual port.
    connected: bool,
}

impl Controller {
    fn uses_port(&self) -> bool {
        self.link.is_some() || self.connected || self.pending.iter().any(Option::is_some)
    }

    /// Closes the channels and gives the port up.
    fn release(&mut self) -> Option<usize> {
        self.link = None;
        self.pending = [None, None];
        self.connected = false;
        self.slot.take()
    }
}

#[derive(Clone, Copy)]
enum Source {
    Control,
    Client(u32),
    Sleep,
    HostWatch,
    Accept(Channel),
    Port(usize),
    Link(usize, Channel),
}

pub struct Daemon<S: System> {
    system: S,
    options: Options,
    logger: Arc<FileLogger>,
    control: ControlSocket,
    slots: Vec<Slot<S::Usb>>,
    controllers: Vec<Controller>,
    listener: Option<S::Listener>,
    listen_error_logged: bool,
    mode: BluetoothMode,
    next_slow_poll: Instant,
    sleep: Option<SleepWatcher>,
    system_sleeping: bool,
    inotify: Option<Inotify>,
    companion: Runtime,
    applied_version: u64,
    settings: BridgeSettings,
    trace_flags: u32,
    reload_requested: bool,
    /// A controller came or went since the companion state was applied.
    links_changed: bool,
    rssi: RssiPoller,
    touchpads: Vec<File>,
}

/// What the bridge needs, borrowed beside the ports and controllers.
macro_rules! env {
    ($daemon:ident) => {
        Env {
            settings: &mut $daemon.settings,
            trace_flags: $daemon.trace_flags,
            logger: &*$daemon.logger,
            clock: &Instant::now,
        }
    };
}

fn model_name(model: &Profile) -> &'static str {
    if std::ptr::eq(model, &DSE) { "dualsense-edge" } else { "dualsense" }
}

fn persona_name(persona: HostPersona) -> &'static str {
    match persona {
        HostPersona::DualSense => "dualsense",
        HostPersona::Ds4 => "ds4",
        HostPersona::Xbox360 => "xbox360",
    }
}

fn error<T>(text: impl Into<String>) -> Result<T> {
    Err(Error(text.into()))
}

impl<S: System> Daemon<S> {
    pub fn new(system: S, options: Options, logger: Arc<FileLogger>) -> Result<Self> {
        let log = |scope, level, text: &str| logger.log(scope, level, text);
        let show = |path: &PathBuf| path.display().to_string();
        log(Scope::Daemon, Level::Info, &format!(
            "started socket={} log={} db={}",
            show(&options.socket), show(&options.log_path), show(&options.db_path)
        ));
        if options.mic {
            log(Scope::InputAudio, Level::Info, "controller microphone enabled (--mic)");
        }
        log(Scope::Output, Level::Info,
            &format!("speaker boost {:.6} dB", options.speaker_boost_db));
        let slots = (0..options.max_ports)
            .map(|index| {
                let usb = system.open_port(index, logger.clone())?;
                Ok(Slot { port: Port::new(port_path(index))?, usb, watch: None })
            })
            .collect::<Result<Vec<_>>>()?;
        log(Scope::Port, Level::Info,
            &format!("virtual ports via vhci_hcd (USB/IP) count={}", slots.len()));

        let control = ControlSocket::open(&options.socket)?;
        let sleep = system.sleep_watcher().inspect_err(|error| {
            log(Scope::Power, Level::Warn, &format!("PC sleep disconnect unavailable: {error}"));
        });
        let mode = BluetoothMode::load(&options.db_path, system.input_plugin_enabled());
        log(Scope::Bluetooth, Level::Info, &format!(
            "Bluetooth mode={} auto={} idle_seconds={}",
            if mode.normal { "normal" } else { "vds" }, mode.auto_name(), mode.idle_seconds
        ));
        let now = Instant::now();
        let mut companion = Runtime::new(now);
        companion.settings.speaker_boost_db = options.speaker_boost_db.round() as u8;
        Ok(Self {
            settings: BridgeSettings {
                speaker_boost_db: options.speaker_boost_db,
                mic_forced: options.mic,
                mic_allowed: options.mic,
                ..Default::default()
            },
            system,
            options,
            logger,
            control,
            slots,
            controllers: Vec::new(),
            listener: None,
            listen_error_logged: false,
            mode,
            next_slow_poll: now,
            sleep: sleep.ok(),
            system_sleeping: false,
            inotify: Inotify::new().ok(),
            companion,
            applied_version: 0,
            trace_flags: 0,
            reload_requested: true,
            links_changed: false,
            rssi: RssiPoller::new(S::rssi),
            touchpads: Vec::new(),
        })
    }

    fn log(&self, scope: Scope, level: Level, text: impl AsRef<str>) {
        self.logger.log(scope, level, text.as_ref());
    }

    /// Runs until a signal stops it, then unplugs every virtual controller.
    pub fn run(&mut self, signals: &Signals) -> Result<()> {
        while !signals.stop.load(Relaxed) {
            if signals.reopen_log.swap(false, Relaxed) {
                match self.logger.reopen() {
                    Ok(()) => self.log(Scope::Daemon, Level::Info, "reopened log file"),
                    Err(error) => {
                        self.log(Scope::Daemon, Level::Error, format!("log reopen failed: {error}"));
                    }
                }
            }
            self.turn()?;
        }
        self.log(Scope::Daemon, Level::Info, "stopping");
        for index in 0..self.controllers.len() {
            if self.controllers[index].connected {
                self.release(index);
            }
        }
        Ok(())
    }

    /// One wakeup of the main loop.
    fn turn(&mut self) -> Result<()> {
        if std::mem::take(&mut self.reload_requested)
            && let Err(error) = self.reload()
        {
            self.log(Scope::Config, Level::Error, format!("reload failed: {error}"));
        }
        let now = Instant::now();
        let slow_poll = now >= self.next_slow_poll;
        if slow_poll {
            self.next_slow_poll = now + SLOW_POLL;
            self.refresh_host_watches();
        }
        self.update_mode(slow_poll);
        self.control.expire(&*self.logger);
        self.hold_sleep();
        // Everyone still here gets the current companion state below only if
        // it changed; new controllers always do.
        self.links_changed = false;

        let Some(ready) = self.wait()? else { return Ok(()) };
        if self.companion_due() {
            self.apply_companion()?;
        }
        for (source, fd, events) in ready {
            self.handle(source, fd, events)?;
        }
        if self.companion.actuation.version != self.applied_version || self.links_changed {
            self.apply_companion()?;
        }
        self.flush_outputs()
    }

    /// Waits for the next event or deadline; `None` when a signal came.
    fn wait(&self) -> Result<Option<Vec<(Source, i32, libc::c_short)>>> {
        let mut sources = Vec::new();
        let mut fds = Vec::new();
        let mut add = |source, fd: BorrowedFd, events| {
            sources.push(source);
            fds.push(libc::pollfd { fd: fd.as_raw_fd(), events, revents: 0 });
        };
        add(Source::Control, self.control.fd(), libc::POLLIN);
        for (id, fd, events) in self.control.waiting() {
            add(Source::Client(id), fd, events);
        }
        if let Some(sleep) = &self.sleep {
            add(Source::Sleep, sleep.fd(), libc::POLLIN);
        }
        if let Some(inotify) = &self.inotify {
            add(Source::HostWatch, inotify.fd(), libc::POLLIN);
        }
        for channel in Channel::BOTH {
            if let Some(listener) = &self.listener {
                add(Source::Accept(channel), listener.fd(channel), libc::POLLIN);
            }
        }
        for (index, slot) in self.slots.iter().enumerate() {
            add(Source::Port(index), slot.usb.frames_fd(), libc::POLLIN);
        }
        for (index, controller) in self.controllers.iter().enumerate() {
            for channel in Channel::BOTH {
                if let Some(link) = &controller.link {
                    add(Source::Link(index, channel), link.fd(channel), libc::POLLIN);
                }
            }
        }

        let now = Instant::now();
        let ports = self.controllers.iter().filter(|controller| controller.link.is_some());
        let deadline = ports
            .filter_map(|controller| self.slots[controller.slot?].port.next_wakeup(now))
            .chain(self.control.next_deadline())
            .chain(self.companion.next_actuation_deadline())
            .chain([self.next_slow_poll, now + MAX_SLEEP])
            .min()
            .unwrap_or(now);
        match poll_all(&mut fds, deadline.saturating_duration_since(now)) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::Interrupted => return Ok(None),
            Err(poll_error) => return error(format!("poll failed: {poll_error}")),
        }
        let ready = sources.into_iter().zip(fds).filter(|(_, poll)| poll.revents != 0);
        Ok(Some(ready.map(|(source, poll)| (source, poll.fd, poll.revents)).collect()))
    }

    fn handle(&mut self, source: Source, fd: i32, events: libc::c_short) -> Result<()> {
        let readable = events & libc::POLLIN != 0;
        let failed = events & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0;
        match source {
            Source::Control => {
                if failed {
                    return error("control socket error");
                }
                self.control.accept(&*self.logger)?;
            }
            Source::Client(id) => self.serve_client(id),
            Source::Sleep => self.handle_sleep(),
            Source::HostWatch => self.handle_host_watch(),
            Source::Accept(channel) => {
                if failed {
                    // The adapter went away; listen again at the next slow poll.
                    self.listener = None;
                    self.listen_error_logged = true;
                    self.log(Scope::Bluetooth, Level::Warn, "Bluetooth listener closed; retrying");
                } else {
                    self.accept(channel)?;
                }
            }
            Source::Port(index) => {
                if failed {
                    return error(format!("{} failed", self.slots[index].port.path));
                }
                self.handle_usb(index)?;
            }
            Source::Link(index, channel) => {
                // An earlier event may have closed or replaced this link.
                let current = |daemon: &Self| {
                    let link = daemon.controllers[index].link.as_ref();
                    link.is_some_and(|link| link.fd(channel).as_raw_fd() == fd)
                };
                if readable && current(self) {
                    for _ in 0..MAX_PER_WAKE {
                        let result = match channel {
                            Channel::Control => self.handle_feature(index),
                            Channel::Interrupt => self.handle_input(index),
                        };
                        if !self.check_link(index, result)?.unwrap_or(false) {
                            break;
                        }
                    }
                }
                if failed && current(self) {
                    self.drop_link(index, &format!("{LINK_ERROR} {} channel error", channel.name()));
                }
            }
        }
        Ok(())
    }

    /// Drops the controller when `result` is a link error (`None`); any
    /// other error ends the daemon.
    fn check_link<T>(&mut self, index: usize, result: Result<T>) -> Result<Option<T>> {
        match result {
            Ok(value) => Ok(Some(value)),
            Err(error) if error.0.starts_with(LINK_ERROR) => {
                self.drop_link(index, &error.0);
                Ok(None)
            }
            Err(error) => Err(error),
        }
    }

    fn controller_on(&self, slot: usize) -> Option<usize> {
        self.controllers
            .iter()
            .position(|controller| controller.slot == Some(slot) && controller.uses_port())
    }

    fn handle_usb(&mut self, index: usize) -> Result<()> {
        let mut buffer = [0; MAX_PAYLOAD + 2];
        for _ in 0..MAX_PER_WAKE {
            let user = self.controller_on(index);
            let slot = &mut self.slots[index];
            let Some((kind, payload)) = slot.usb.next_frame(&mut buffer) else { break };
            let link = user.and_then(|user| self.controllers[user].link.as_mut());
            let link = link.map(|link| link as &mut dyn Bluetooth);
            let result = slot.port.handle_usb_frame(kind, payload, link, &mut slot.usb, &env!(self));
            match user {
                Some(user) => {
                    if self.check_link(user, result)?.is_none() {
                        break;
                    }
                }
                None => result?,
            }
        }
        Ok(())
    }

    /// Handles one packet; false when there is none.
    fn handle_input(&mut self, index: usize) -> Result<bool> {
        let controller = &mut self.controllers[index];
        let (Some(slot), Some(link)) = (controller.slot, &mut controller.link) else {
            return Ok(false);
        };
        let read_time = Instant::now();
        let Some(packet) = link.read_input()? else { return Ok(false) };
        let slot = &mut self.slots[slot];
        let result = slot.port.handle_bt_input(
            &packet, read_time, link, &mut slot.usb, &mut self.companion, &mut env!(self),
        )?;
        if result.idle_timeout {
            // Like Turn Off: the link closing then cleans up.
            let address = controller.config.address.clone();
            if let Err(error) = self.system.disconnect(&address) {
                self.log(Scope::Bluetooth, Level::Warn,
                    format!("idle turn off failed address={address} error={error}"));
            }
        }
        Ok(true)
    }

    fn handle_feature(&mut self, index: usize) -> Result<bool> {
        let controller = &mut self.controllers[index];
        let (Some(slot), Some(link)) = (controller.slot, &controller.link) else {
            return Ok(false);
        };
        let Some(report) = link.read_feature()? else { return Ok(false) };
        let slot = &mut self.slots[slot];
        slot.port.handle_feature_reply(&report, &mut slot.usb, &env!(self))?;
        Ok(true)
    }

    /// Unplugs the virtual controller of a slot.
    fn unplug(&mut self, index: usize) {
        let slot = &mut self.slots[index];
        slot.port.on_disconnect();
        if let (Some(watch), Some(inotify)) = (slot.watch.take(), &self.inotify) {
            watch.stop(inotify);
        }
        slot.usb.disconnect();
        self.log(Scope::Usb, Level::Info,
            format!("{} virtual USB disconnected", self.slots[index].port.path));
    }

    /// Closes a controller's channels and unplugs it.
    fn release(&mut self, index: usize) {
        let connected = self.controllers[index].connected;
        if let Some(slot) = self.controllers[index].release().filter(|_| connected) {
            self.unplug(slot);
        }
    }

    fn drop_link(&mut self, index: usize, reason: &str) {
        let controller = &self.controllers[index];
        if controller.link.is_none() && !controller.connected {
            return;
        }
        let device = controller.slot.map_or("", |slot| &self.slots[slot].port.path);
        self.log(Scope::Bluetooth, Level::Warn, format!(
            "backend disconnected address={} device={device} reason={reason}",
            controller.config.address
        ));
        self.release(index);
        self.links_changed = true;
    }

    /// Takes the controller over from BlueZ's input plugin.
    fn preempt_default_owner(&self, address: &str) {
        if self.mode.normal || !self.system.hid_device_present(address) {
            return;
        }
        let log = |level, text: &str| {
            self.log(Scope::Bluetooth, level, format!("{text} address={address}"));
        };
        log(Level::Warn, "preempting default Bluetooth HID owner");
        match self.system.disconnect(address) {
            Ok(true) => {}
            Ok(false) => log(Level::Warn, "BlueZ device not found for disconnect"),
            Err(error) => log(Level::Warn, &format!("BlueZ disconnect failed error={error}")),
        }
        let deadline = Instant::now() + PREEMPT_WAIT;
        while Instant::now() < deadline {
            if !self.system.hid_device_present(address) {
                return log(Level::Info, "default stack released");
            }
            std::thread::sleep(PREEMPT_POLL);
        }
        log(Level::Warn, "default Bluetooth HID owner still present");
    }

    fn detect_model(&self, config: &ControllerConfig) -> Result<&'static Profile> {
        let address = &config.address;
        let model = match config.profile {
            config::Profile::Unspecified => {
                let Some(modalias) = self.system.modalias(address)? else {
                    return error(format!("failed to query BlueZ modalias for {address}"));
                };
                config::Profile::from_modalias(&modalias)
            }
            model => Some(model),
        };
        match model {
            Some(config::Profile::Ds5) => Ok(&DS5),
            Some(config::Profile::Dse) => Ok(&DSE),
            _ => error(format!("failed to detect Bluetooth device ID for {address}")),
        }
    }

    /// Accepts every waiting channel, and starts a controller once both of
    /// its channels are there.
    fn accept(&mut self, channel: Channel) -> Result<()> {
        while let Some(listener) = &self.listener
            && let Some((address, fd)) = listener.accept(channel)?
        {
            let reject = |daemon: &Self, scope, reason: &str| {
                daemon.log(scope, Level::Warn,
                    format!("rejected raw HID channel address={address} reason={reason}"));
            };
            let wanted = |controller: &Controller| controller.config.address == address;
            let Some(index) = self.controllers.iter().position(wanted) else {
                reject(self, Scope::Bluetooth, "unregistered address");
                continue;
            };
            if self.controllers[index].link.is_some() {
                reject(self, Scope::Bluetooth, "already connected");
                continue;
            }
            if self.controllers[index].slot.is_none() {
                let ports: Vec<u32> = (0..self.slots.len() as u32).collect();
                let others = self.controllers.iter().filter(|other| other.uses_port());
                let occupied: Vec<u32> =
                    others.filter_map(|other| Some(other.slot? as u32)).collect();
                let config = &self.controllers[index].config;
                let Some(port) = config.select_port(&ports, &occupied) else {
                    reject(self, Scope::Port, "no available virtual port");
                    continue;
                };
                self.log(Scope::Config, Level::Info, format!(
                    "controller assigned address={address} device={} profile=\"{}\"",
                    self.slots[port as usize].port.path, config.profile.name()
                ));
                self.controllers[index].slot = Some(port as usize);
            }
            let pending = &mut self.controllers[index].pending;
            pending[channel as usize] = Some(fd);
            let complete = pending.iter().all(Option::is_some);
            self.log(Scope::Bluetooth, Level::Info,
                format!("accepted raw HID {} channel address={address}", channel.name()));
            if complete {
                if let Err(error) = self.start(index) {
                    self.controllers[index].release();
                    self.log(Scope::Bluetooth, Level::Error,
                        format!("connect failed address={address} error={error}"));
                }
                self.links_changed = true;
            }
        }
        Ok(())
    }

    /// Prepares a controller whose channels are both open and plugs it in.
    fn start(&mut self, index: usize) -> Result<()> {
        let model = self.detect_model(&self.controllers[index].config)?;
        self.preempt_default_owner(&self.controllers[index].config.address);
        let controller = &mut self.controllers[index];
        let (Some(slot), [Some(control), Some(interrupt)]) =
            (controller.slot, std::mem::take(&mut controller.pending))
        else {
            return error("channel closed");
        };
        let mut link = Link::new(control, interrupt);
        let Slot { port, usb, .. } = &mut self.slots[slot];
        let persona = self.settings.host_persona;
        port.reset()?;
        port.set_persona(persona)?;
        usb.disconnect();
        usb.set_profile(Profile::for_persona(persona, model))?;
        let env = &env!(self);
        link.prime_features(|report| port.cache_feature(report, usb, false, env))?;
        let log = |scope, text: String| self.logger.log(scope, Level::Info, &text);
        log(Scope::Hid, format!("{} primed initial Bluetooth feature cache", port.path));
        link.send(&port.output_state.build_bt_init_report())?;
        port.mark_state_sent();
        log(Scope::Hid, format!("{} sent initial Bluetooth state report", port.path));
        usb.connect()?;
        // Opens the mic now if it is on, so it is ready before a recording.
        if let Err(error) = port.sync_mic(Some(&mut link), &env!(self)) {
            usb.disconnect();
            return Err(error);
        }
        controller.link = Some(link);
        controller.model = Some(model);
        controller.connected = true;
        log(Scope::Bluetooth, format!(
            "raw L2CAP backend connected address={} device={} profile={}",
            controller.config.address, port.path, model_name(model)
        ));
        Ok(())
    }

    /// Loads the database, keeping controllers that may stay connected.
    fn reload(&mut self) -> Result<()> {
        let db = ConfigDb::load(&self.options.db_path)?;
        self.log(Scope::Config, Level::Info,
            format!("loaded controller config count={}", db.controllers.len()));
        let mut next = Vec::new();
        for config in db.controllers {
            let address = config.address.clone();
            if !(0..self.slots.len() as u32).any(|port| config.allows_port(port)) {
                self.log(Scope::Config, Level::Warn, format!(
                    "controller binding unavailable address={address} reason=no allowed virtual \
                     port present ports=[{}]", config::format_ports(&config.ports)
                ));
            }
            self.preempt_default_owner(&address);
            self.log(Scope::Config, Level::Info, format!(
                "controller registered address={address} profile=\"{}\"", config.profile.name()
            ));
            let same = |old: &Controller| {
                old.config.address == address
                    && old.config.profile == config.profile
                    && old.slot.is_none_or(|slot| config.allows_port(slot as u32))
            };
            let old = self.controllers.iter().position(same);
            let old = old.map(|index| self.controllers.swap_remove(index)).unwrap_or_default();
            next.push(Controller { config, ..old });
        }
        for index in 0..self.controllers.len() {
            if self.controllers[index].link.is_some() {
                self.log(Scope::Bluetooth, Level::Info, format!(
                    "raw backend removed address={}", self.controllers[index].config.address
                ));
            }
            self.release(index);
        }
        self.controllers = next;
        Ok(())
    }

    /// Switches the Bluetooth mode when asked to or, with auto switching,
    /// when it is time to; and keeps the listener open in vds mode.
    fn update_mode(&mut self, slow_poll: bool) {
        match self.mode.requested_normal.take() {
            Some(normal) if normal != self.mode.normal => self.switch_mode(normal),
            _ => {}
        }
        if !self.mode.normal && self.listener.is_none() && (slow_poll || !self.listen_error_logged) {
            match self.system.listen() {
                Ok(listener) => {
                    self.listener = Some(listener);
                    self.listen_error_logged = false;
                    self.log(Scope::Bluetooth, Level::Info,
                        "listening for controller-initiated raw HID channels");
                }
                Err(error) => {
                    if !std::mem::replace(&mut self.listen_error_logged, true) {
                        self.log(Scope::Bluetooth, Level::Warn,
                            format!("cannot listen for controllers yet: {error}"));
                    }
                }
            }
        }
        if !self.mode.auto {
            self.mode.idle_since = None;
        } else if self.mode.normal {
            if slow_poll {
                match self.registered_controller_online() {
                    Ok(false) => {}
                    Ok(true) => {
                        self.log(Scope::Bluetooth, Level::Info, "registered controller connected \
                            to BlueZ; auto switching to vds mode");
                        self.switch_mode(false);
                    }
                    Err(error) => self.log(Scope::Bluetooth, Level::Warn,
                        format!("BlueZ controller poll failed: {error}")),
                }
            }
        } else if self.controllers.iter().any(Controller::uses_port) {
            self.mode.idle_since = None;
        } else {
            let now = Instant::now();
            let idle_since = *self.mode.idle_since.get_or_insert(now);
            if now - idle_since >= self.mode.idle_timeout() {
                self.log(Scope::Bluetooth, Level::Info, format!(
                    "no controller connected for {}s; auto switching to normal mode",
                    self.mode.idle_seconds
                ));
                self.switch_mode(true);
            }
        }
    }

    fn registered_controller_online(&self) -> Result<bool> {
        let targets = self.system.targets()?;
        let registered = |address: &str| {
            self.controllers.iter().any(|controller| controller.config.address == address)
        };
        Ok(targets.iter().any(|target| target.online && registered(&target.address)))
    }

    /// Restarts bluetoothd with its input plugin on (`normal`) or off.
    fn switch_mode(&mut self, normal: bool) {
        let (name, plugin) = if normal { ("normal", "on") } else { ("vds", "off") };
        self.log(Scope::Bluetooth, Level::Info,
            format!("switching to {name} Bluetooth mode (BlueZ input plugin {plugin})"));
        if normal {
            for index in 0..self.controllers.len() {
                self.drop_link(index, "Bluetooth switched to normal mode");
                self.controllers[index].release();
            }
            self.listener = None;
        }
        self.mode.last_error.clear();
        if let Err(error) = self.system.set_input_plugin(normal) {
            self.log(Scope::Bluetooth, Level::Error,
                format!("switch to {name} mode failed: {error}"));
            self.mode.last_error = error.0;
        }
        self.mode.normal = self.system.input_plugin_enabled();
        self.mode.idle_since = None;
        self.listen_error_logged = false;
        // Give BlueZ a moment before asking it about controllers.
        self.next_slow_poll = Instant::now() + SLOW_POLL;
    }

    /// Delays suspending only while PC Sleep Disconnect needs it.
    fn hold_sleep(&mut self) {
        let Some(sleep) = &mut self.sleep else { return };
        let wanted =
            self.companion.settings.usb_suspend_disconnect_enabled && !self.system_sleeping;
        if wanted != sleep.held()
            && let Err(error) = sleep.hold(wanted)
        {
            self.sleep = None;
            self.log(Scope::Power, Level::Warn, format!("sleep inhibitor unavailable: {error}"));
        }
    }

    fn handle_sleep(&mut self) {
        let Some(sleep) = &mut self.sleep else { return };
        let events = match sleep.events() {
            Ok(events) => events,
            Err(error) => {
                self.sleep = None;
                return self.log(Scope::Power, Level::Warn,
                    format!("PC sleep disconnect unavailable: {error}"));
            }
        };
        for going_to_sleep in events {
            self.system_sleeping = going_to_sleep;
            if !going_to_sleep {
                self.log(Scope::Power, Level::Info, "system resumed");
            } else if self.companion.settings.usb_suspend_disconnect_enabled {
                self.log(Scope::Power, Level::Info,
                    "system going to sleep; turning controller off");
                self.power_off_controllers();
            }
        }
        // Lets the PC sleep, now that the controller is off.
        self.hold_sleep();
    }

    /// Starts watching the hidraw node of controllers that have one by now.
    fn refresh_host_watches(&mut self) {
        let Some(inotify) = &self.inotify else { return };
        for index in 0..self.slots.len() {
            let connected = self.controller_on(index).is_some_and(|i| self.controllers[i].connected);
            let slot = &mut self.slots[index];
            if !connected || slot.watch.is_some() {
                continue;
            }
            slot.watch = slot.usb.hidraw_node().and_then(|node| HostWatch::start(inotify, node));
            if let Some(watch) = &slot.watch {
                self.logger.log(Scope::Host, Level::Info, &format!(
                    "{} watching {} for native game sessions", slot.port.path, watch.node()
                ));
            }
        }
    }

    fn handle_host_watch(&mut self) {
        let events = self.inotify.as_ref().map(Inotify::events).unwrap_or_default();
        for index in 0..self.slots.len() {
            let Slot { port, watch, .. } = &mut self.slots[index];
            let Some(current) = watch else { continue };
            let Some((_, gone)) = events.iter().find(|(id, _)| *id == current.watch) else {
                continue;
            };
            if *gone {
                *watch = None; // refresh_host_watches() finds the new node
                continue;
            }
            if !current.update(port, &*self.logger) {
                continue;
            }
            let user = self.controllers.iter_mut().find(|other| other.slot == Some(index));
            let Some(link) = user.and_then(|user| user.link.as_mut()) else { continue };
            if let Err(error) = port.forward_state(link, &env!(self), "native game closed") {
                let text = format!("{} restore send failed: {error}", port.path);
                self.log(Scope::Host, Level::Warn, text);
            }
        }
    }

    /// Disconnects every controller. A DualSense then switches itself off;
    /// PS turns it back on and it reconnects.
    fn power_off_controllers(&mut self) {
        for index in 0..self.controllers.len() {
            let controller = &self.controllers[index];
            if controller.link.is_none() && !controller.connected {
                continue;
            }
            let address = controller.config.address.clone();
            self.drop_link(index, "turned off from the companion app");
            let result = self.system.disconnect(&address);
            let warn = |reason: String| {
                self.log(Scope::Bluetooth, Level::Warn,
                    format!("turn off: {reason} address={address}"));
            };
            match result {
                Ok(true) => {}
                Ok(false) => warn("BlueZ device not found".into()),
                Err(error) => warn(format!("BlueZ disconnect failed error={error}")),
            }
            self.log(Scope::Bluetooth, Level::Info,
                format!("controller turned off address={address}"));
        }
    }

    fn companion_due(&self) -> bool {
        self.companion.actuation.version != self.applied_version
            || self.companion.next_actuation_deadline().is_some_and(|at| Instant::now() >= at)
    }

    /// Brings every controller in line with the companion app's settings and
    /// momentary effects.
    fn apply_companion(&mut self) -> Result<()> {
        self.companion.expire_actuation(Instant::now());
        self.applied_version = self.companion.actuation.version;
        if std::mem::take(&mut self.companion.actuation.power_off_pending) {
            self.power_off_controllers();
        }
        let overrides = self.settings.apply_companion(&self.companion);
        let mut any_connected = false;
        for index in 0..self.controllers.len() {
            if !self.controllers[index].connected {
                continue;
            }
            any_connected = true;
            self.switch_persona(index);
            let controller = &mut self.controllers[index];
            let (Some(slot), Some(link)) = (controller.slot, &mut controller.link) else {
                continue;
            };
            let result = self.slots[slot].port.apply_companion(
                &self.companion.settings, overrides.clone(), link, &env!(self),
            );
            self.check_link(index, result)?;
        }
        if self.companion.settings.touchpad_pointer_enabled || !any_connected {
            if !self.touchpads.is_empty() {
                self.touchpads.clear();
                self.log(Scope::Companion, Level::Info, "touchpad pointer released");
            }
        } else if self.touchpads.is_empty() {
            self.touchpads = self.system.grab_touchpads(&*self.logger);
        }
        Ok(())
    }

    /// Replugs the virtual controller as the chosen one when it differs. The
    /// Bluetooth link stays up.
    fn switch_persona(&mut self, index: usize) {
        let persona = self.settings.host_persona;
        let controller = &self.controllers[index];
        let model = controller.model.unwrap_or(&DS5);
        let Some(slot) = controller.slot else { return };
        let Slot { port, usb, .. } = &mut self.slots[slot];
        if port.persona == persona {
            return;
        }
        let mut replug = || {
            usb.disconnect();
            usb.set_profile(Profile::for_persona(persona, model))?;
            port.set_persona(persona)?;
            usb.connect()
        };
        let result = replug();
        let (path, name) = (port.path.clone(), persona_name(persona));
        match result {
            Ok(()) => self.log(Scope::Companion, Level::Info, format!("{path} host persona {name}")),
            Err(error) => self.log(Scope::Companion, Level::Error,
                format!("{path} host persona switch failed: {error}")),
        }
    }

    /// Sends what is due: a deferred state report first, then audio.
    fn flush_outputs(&mut self) -> Result<()> {
        for index in 0..self.controllers.len() {
            let controller = &mut self.controllers[index];
            let (Some(slot), Some(link)) = (controller.slot, &mut controller.link) else {
                continue;
            };
            let port = &mut self.slots[slot].port;
            let env = &env!(self);
            let mut flush = || {
                if port.flush_pending_state(link, env)? {
                    port.retry_mic_open(link, env)?;
                    port.enqueue_waveout(env)?;
                    port.flush_audio(link, env)?;
                }
                Ok(())
            };
            let result = flush();
            self.check_link(index, result)?;
        }
        Ok(())
    }

    fn serve_client(&mut self, id: u32) {
        let answer = |request: &str| {
            let first = self.controllers.iter().find(|c| c.link.is_some() && c.connected);
            self.companion.audio_status = first
                .and_then(|controller| Some(self.slots[controller.slot?].port.audio_status()))
                .unwrap_or_default();
            let connected = self.controllers.iter().filter(|controller| controller.connected);
            self.rssi.watch(connected.map(|c| c.config.address.clone()).collect());
            let log_path = &self.options.log_path;
            let logger = &*self.logger;
            match control::parse_command(request) {
                Some((command, _)) if command == "audio" => {
                    audio_reply(&self.controllers, &mut self.slots, &self.settings)
                }
                Some((command, fields)) if command == "bluetooth" => {
                    self.mode.handle_request(&fields, self.listener.is_some(), logger)
                }
                Some((command, fields)) if command == "log" => {
                    control::handle_log_request(&fields, log_path, &mut self.trace_flags, logger)
                }
                Some((command, _)) if command == "version" => control::version_reply(crate::VERSION),
                _ => Control {
                    db_path: &self.options.db_path,
                    controllers: &controller_statuses(&self.controllers, &self.slots, &self.rssi),
                    ports: &port_statuses(&self.controllers, &self.slots),
                    list_targets: &|| self.system.targets(),
                    trace_flags: &mut self.trace_flags,
                    reload_requested: &mut self.reload_requested,
                    companion: &mut self.companion,
                    logger,
                    now: Instant::now(),
                }
                .handle(request),
            }
        };
        self.control.serve(id, answer);
    }
}

fn controller_statuses<U>(
    controllers: &[Controller], slots: &[Slot<U>], rssi: &RssiPoller,
) -> Vec<ControllerStatus> {
    let status = |controller: &Controller| {
        let address = controller.config.address.clone();
        match controller.slot.filter(|_| controller.connected) {
            Some(slot) => ControllerStatus {
                connected: true,
                path: slots[slot].port.path.clone(),
                battery_status: slots[slot].port.battery_status,
                rssi: rssi.rssi(&address),
                address,
            },
            None => ControllerStatus { address, ..Default::default() },
        }
    };
    controllers.iter().map(status).collect()
}

fn port_statuses<U>(controllers: &[Controller], slots: &[Slot<U>]) -> Vec<PortStatus> {
    let status = |(index, slot): (usize, &Slot<U>)| {
        let user = controllers.iter().find(|c| c.slot == Some(index) && c.uses_port());
        PortStatus {
            port: index as u32,
            path: slot.port.path.clone(),
            occupied: user.is_some(),
            address: user.map_or(String::new(), |user| user.config.address.clone()),
            device_address: String::new(),
        }
    };
    slots.iter().enumerate().map(status).collect()
}

/// `audio` request: delivery statistics per connected port, for the app's
/// Diagnostics view.
fn audio_reply<U>(
    controllers: &[Controller], slots: &mut [Slot<U>], settings: &BridgeSettings,
) -> String {
    let now = Instant::now();
    let connected = |index| controllers.iter().any(|c| c.connected && c.slot == Some(index));
    let ports = slots.iter_mut().enumerate().filter(|(index, _)| connected(*index));
    let ports = ports.map(|(_, slot)| slot.port.audio_stats_json(now, settings));
    Object::default().bool("OK", true).string("error", "").array("ports", ports).line()
}
