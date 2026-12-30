// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (C) 2026 Jihong Min <hurryman2212@gmail.com>
//! The main loop on Windows: one thread owns the controllers, their bridges
//! and the companion state. Everything slow happens on other threads, which
//! send it events. Nothing here calls Windows, so tests run anywhere.

use crate::options::Options;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, SyncSender, channel};
use std::time::{Duration, Instant};
use vds_core::bridge::{Bluetooth, BridgeSettings, Env, Port, Usb};
use vds_core::companion::Runtime;
use vds_core::config::{self, ConfigDb, ControllerConfig, ControllerTarget, port_path};
use vds_core::control::{self, Control, ControllerStatus, PortStatus};
use vds_core::jsonl::Object;
use vds_core::log::{Level, Logger, Scope};
use vds_core::{Error, Result};
use vds_protocol::frame::FrameType;
use vds_usbip::device::Device;
use vds_usbip::model::{FrameSink, Host};
use vds_usbip::profile::{DSE, Profile};

/// Events handled before audio that is due gets its turn.
const MAX_PER_WAKE: usize = 64;
const RETRY_DELAY: Duration = Duration::from_secs(1);
const MAX_SLEEP: Duration = Duration::from_secs(60);
/// Longer than taking a virtual controller away can take.
const STOP_TIMEOUT: Duration = Duration::from_secs(25);
/// Audio chunks collected before sending (~43 ms; Linux uses 2). With 2 the
/// bursts of USB/IP on Windows ran the queue dry, which crackles.
const AUDIO_PRIME_CHUNKS: usize = 4;

/// A DualSense that Windows knows.
#[derive(Clone, Debug)]
pub struct Found {
    pub address: String,
    pub name: String,
    pub model: &'static Profile,
    pub connected: bool,
    /// Of its HID device; empty while it is only paired.
    pub path: String,
    /// What HidHide knows it by.
    pub instance: String,
}

/// What an open controller reports, from its own threads.
pub trait LinkEvents: Send + Sync {
    /// An input report as it came over Bluetooth.
    fn input(&self, packet: Vec<u8>);
    fn feature(&self, report: Vec<u8>);
    fn lost(&self, reason: String);
}

/// The parts of Windows the daemon uses. Dropping a link or plug undoes it.
pub trait System: Send + Sync + 'static {
    type Link: Bluetooth + Send + 'static;
    type Plug: Send + 'static;
    /// Hides the physical controller from games and opens it. Also returns
    /// the feature reports the host will ask for first.
    fn open(&self, found: &Found, events: Arc<dyn LinkEvents>) -> Result<(Self::Link, Vec<Vec<u8>>)>;
    /// Plugs the virtual controller in. `on_lost` tells that it went away.
    fn plug(&self, port: u32, usb: Arc<Device>, on_lost: Box<dyn Fn() + Send + Sync>) -> Result<Self::Plug>;
    /// Ends the Bluetooth connection, which turns the controller off.
    fn disconnect(&self, address: &str) -> Result<bool>;
}

pub enum Event<S: System> {
    /// Every DualSense Windows knows, about once a second.
    Found(Result<Vec<Found>>),
    /// A request, with what `list-targets` and `attach` need to know.
    Control { request: String, targets: Result<Vec<Found>>, reply: SyncSender<String> },
    /// The PC goes to sleep once this was answered.
    Sleep(SyncSender<()>),
    Stop,
    Session(u64, SessionEvent<S>),
}

pub enum SessionEvent<S: System> {
    Opened(Result<(S::Link, Vec<Vec<u8>>)>),
    Plugged(Result<S::Plug>),
    Closed,
    Usb(FrameType, Vec<u8>),
    Input(Vec<u8>, Instant),
    Feature(Vec<u8>),
    Lost(String),
}

/// Sends the events of one session.
struct Reporter<S: System>(u64, Sender<Event<S>>);

impl<S: System> Reporter<S> {
    fn send(&self, event: SessionEvent<S>) -> bool {
        self.1.send(Event::Session(self.0, event)).is_ok()
    }
}

impl<S: System> LinkEvents for Reporter<S> {
    fn input(&self, packet: Vec<u8>) {
        self.send(SessionEvent::Input(packet, Instant::now()));
    }
    fn feature(&self, report: Vec<u8>) {
        self.send(SessionEvent::Feature(report));
    }
    fn lost(&self, reason: String) {
        self.send(SessionEvent::Lost(reason));
    }
}

impl<S: System> FrameSink for Reporter<S> {
    fn frame(&self, kind: FrameType, payload: &[u8]) -> bool {
        self.send(SessionEvent::Usb(kind, payload.to_vec()))
    }
}

struct VirtualUsb(Arc<Device>);

impl Usb for VirtualUsb {
    fn write_frame(&mut self, kind: FrameType, payload: &[u8]) -> Result<bool> {
        self.0.daemon_frame(kind, payload);
        Ok(true)
    }
}

struct Bridge<S: System> {
    port: Port,
    usb: VirtualUsb,
    link: S::Link,
    plug: Option<S::Plug>,
}

enum State<S: System> {
    /// A thread is opening the controller.
    Opening,
    Open(Box<Bridge<S>>),
    /// A thread is putting everything back.
    Closing,
}

/// A controller on a virtual port.
struct Session<S: System> {
    id: u64,
    config: ControllerConfig,
    port: u32,
    model: &'static Profile,
    state: State<S>,
    /// Close it as soon as the thread working on it is done.
    unwanted: bool,
}

impl<S: System> Session<S> {
    fn bridge(&mut self) -> Option<&mut Bridge<S>> {
        match &mut self.state {
            State::Open(bridge) if !self.unwanted => Some(bridge),
            _ => None,
        }
    }

    fn connected(&self) -> Option<&Bridge<S>> {
        match &self.state {
            State::Open(bridge) if !self.unwanted && bridge.plug.is_some() => Some(bridge),
            _ => None,
        }
    }
}

pub struct Daemon<S: System> {
    system: Arc<S>,
    options: Options,
    logger: Arc<dyn Logger>,
    events: Receiver<Event<S>>,
    sender: Sender<Event<S>>,
    configs: Vec<ControllerConfig>,
    found: Vec<Found>,
    sessions: Vec<Session<S>>,
    next_id: u64,
    /// When a controller may be tried again, by address.
    retry: HashMap<String, Instant>,
    /// The last reason logged for not using a controller, by address.
    warned: HashMap<String, String>,
    companion: Runtime,
    applied_version: u64,
    settings: BridgeSettings,
    trace_flags: u32,
    reload_requested: bool,
    links_changed: bool,
}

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

fn reason<T>(result: &Result<T>) -> Option<&str> {
    result.as_ref().err().map(|error| error.0.as_str())
}

impl<S: System> Daemon<S> {
    pub fn new(system: S, options: Options, logger: Arc<dyn Logger>) -> Self {
        let mut companion = Runtime::new(Instant::now());
        companion.settings.speaker_boost_db = options.speaker_boost_db.round() as u8;
        let (sender, events) = channel();
        Self {
            system: Arc::new(system),
            settings: BridgeSettings {
                speaker_boost_db: options.speaker_boost_db,
                mic_forced: options.mic,
                mic_allowed: options.mic,
                ..Default::default()
            },
            options,
            logger,
            events,
            sender,
            configs: Vec::new(),
            found: Vec::new(),
            sessions: Vec::new(),
            next_id: 0,
            retry: HashMap::new(),
            warned: HashMap::new(),
            companion,
            applied_version: 0,
            trace_flags: 0,
            reload_requested: true,
            links_changed: false,
        }
    }

    pub fn sender(&self) -> Sender<Event<S>> {
        self.sender.clone()
    }

    fn log(&self, scope: Scope, level: Level, text: impl AsRef<str>) {
        self.logger.log(scope, level, text.as_ref());
    }

    /// Runs until [`Event::Stop`], then takes every virtual controller away.
    pub fn run(&mut self) {
        while self.turn() {}
        self.log(Scope::Daemon, Level::Info, "stopping");
        self.configs.clear();
        for index in 0..self.sessions.len() {
            self.close(index);
        }
        let deadline = Instant::now() + STOP_TIMEOUT;
        while !self.sessions.is_empty()
            && let Ok(event) = self.events.recv_timeout(deadline.saturating_duration_since(Instant::now()))
        {
            self.handle(event);
        }
    }

    /// One wakeup of the main loop; false to stop.
    fn turn(&mut self) -> bool {
        if std::mem::take(&mut self.reload_requested) {
            self.reload();
        }
        let wait = self.deadline().saturating_duration_since(Instant::now());
        let mut next = match self.events.recv_timeout(wait) {
            Ok(event) => Some(event),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => return false,
        };
        for _ in 0..MAX_PER_WAKE {
            let Some(event) = next else { break };
            if !self.handle(event) {
                return false;
            }
            next = self.events.try_recv().ok();
        }
        if let Some(event) = next
            && !self.handle(event)
        {
            return false;
        }
        let due = |at: Instant| Instant::now() >= at;
        if self.companion.actuation.version != self.applied_version
            || self.companion.next_actuation_deadline().is_some_and(due)
            || std::mem::take(&mut self.links_changed)
        {
            self.apply_companion();
        }
        self.flush_outputs();
        true
    }

    fn deadline(&mut self) -> Instant {
        let now = Instant::now();
        let ports = self.sessions.iter_mut().filter_map(Session::bridge);
        let audio = ports.filter_map(|bridge| bridge.port.next_wakeup(now));
        audio.chain(self.companion.next_actuation_deadline()).chain([now + MAX_SLEEP]).min().unwrap_or(now)
    }

    fn handle(&mut self, event: Event<S>) -> bool {
        match event {
            Event::Found(Ok(found)) => {
                self.warned.remove("");
                self.found = found;
                self.open_wanted();
            }
            Event::Found(Err(error)) => {
                self.found.clear();
                self.warn_once("", &format!("controllers unavailable: {error}"));
            }
            Event::Control { request, targets, reply } => {
                let _ = reply.send(self.answer(&request, targets));
            }
            Event::Sleep(done) => {
                if self.companion.settings.usb_suspend_disconnect_enabled {
                    self.log(Scope::Power, Level::Info, "system going to sleep; turning controller off");
                    for address in self.connected_addresses() {
                        power_off(&*self.system, &*self.logger, &address, "PC sleep");
                    }
                }
                let _ = done.send(());
            }
            Event::Stop => return false,
            Event::Session(id, event) => {
                if let Some(index) = self.sessions.iter().position(|session| session.id == id) {
                    self.handle_session(index, event);
                }
            }
        }
        true
    }

    fn handle_session(&mut self, index: usize, event: SessionEvent<S>) {
        match event {
            SessionEvent::Opened(Ok((link, features))) => {
                if let Err(error) = self.start(index, link, features) {
                    self.fail(index, &error.0);
                    if matches!(self.sessions[index].state, State::Opening) {
                        self.finish(index);
                    }
                }
            }
            SessionEvent::Opened(Err(error)) => {
                self.sessions[index].state = State::Closing;
                self.fail(index, &error.0);
                self.finish(index);
            }
            SessionEvent::Plugged(result) => {
                let error = reason(&result).map(String::from);
                let session = &mut self.sessions[index];
                if let (State::Open(bridge), Ok(plug)) = (&mut session.state, result) {
                    bridge.plug = Some(plug);
                }
                if session.unwanted {
                    self.put_back(index);
                } else if let Some(error) = error {
                    self.fail(index, &error);
                    self.put_back(index);
                } else {
                    let (address, port) = (&session.config.address, session.port);
                    let text = format!("controller connected address={address} port={port}");
                    self.log(Scope::Bluetooth, Level::Info, text);
                }
            }
            SessionEvent::Closed => self.finish(index),
            SessionEvent::Lost(reason) => {
                // Also while it is still being opened.
                if !self.sessions[index].unwanted {
                    self.fail(index, &reason);
                }
            }
            SessionEvent::Usb(kind, payload) => {
                let Some(bridge) = self.sessions[index].bridge() else { return };
                let Bridge { port, usb, link, .. } = bridge;
                let result = port.handle_usb_frame(kind, &payload, Some(link), usb, &env!(self));
                self.check(index, result);
            }
            SessionEvent::Input(packet, read_time) => {
                let Some(bridge) = self.sessions[index].bridge() else { return };
                let Bridge { port, usb, link, .. } = bridge;
                let result = port.handle_bt_input(
                    &packet, read_time, link, usb, &mut self.companion, &mut env!(self),
                );
                if result.as_ref().is_ok_and(|result| result.idle_timeout) {
                    self.power_off(vec![self.sessions[index].config.address.clone()], "idle");
                }
                self.check(index, result);
            }
            SessionEvent::Feature(report) => {
                let Some(bridge) = self.sessions[index].bridge() else { return };
                let result = bridge.port.handle_feature_reply(&report, &mut bridge.usb, &env!(self));
                self.check(index, result);
            }
        }
    }

    fn check<T>(&mut self, index: usize, result: Result<T>) {
        if let Err(error) = result {
            self.fail(index, &error.0);
        }
    }

    /// Gives a controller up for now.
    fn fail(&mut self, index: usize, reason: &str) {
        let address = self.sessions[index].config.address.clone();
        self.retry.insert(address.clone(), Instant::now() + RETRY_DELAY);
        // The same failure every second is one line.
        self.warn_once(&address, &format!("controller stopped address={address} reason={reason}"));
        self.close(index);
    }

    fn warn_once(&mut self, address: &str, text: &str) {
        if self.warned.get(address).is_none_or(|last| last != text) {
            self.log(Scope::Bluetooth, Level::Warn, text);
            self.warned.insert(address.into(), text.into());
        }
    }

    /// Starts putting a session back, now or once its thread is done.
    fn close(&mut self, index: usize) {
        let session = &mut self.sessions[index];
        session.unwanted = true;
        if matches!(&session.state, State::Open(bridge) if bridge.plug.is_some()) {
            self.put_back(index);
        }
    }

    fn put_back(&mut self, index: usize) {
        let session = &mut self.sessions[index];
        session.unwanted = true;
        let State::Open(mut bridge) = std::mem::replace(&mut session.state, State::Closing) else { return };
        bridge.port.on_disconnect();
        let reporter = Reporter(session.id, self.sender.clone());
        std::thread::spawn(move || {
            // The host loses the virtual controller before it could see the
            // physical one.
            drop(bridge.plug.take());
            drop(bridge);
            reporter.send(SessionEvent::Closed);
        });
    }

    /// The port is free again.
    fn finish(&mut self, index: usize) {
        let session = self.sessions.swap_remove(index);
        self.log(Scope::Port, Level::Info,
            format!("controller released address={} port={}", session.config.address, session.port));
        self.open_wanted();
    }

    fn connected_addresses(&self) -> Vec<String> {
        let connected = self.sessions.iter().filter(|session| session.connected().is_some());
        connected.map(|session| session.config.address.clone()).collect()
    }

    fn reload(&mut self) {
        match ConfigDb::load(&self.options.db_path) {
            Err(error) => return self.log(Scope::Config, Level::Error, format!("reload failed: {error}")),
            Ok(db) => self.configs = db.controllers,
        }
        self.log(Scope::Config, Level::Info, format!("loaded controller config count={}", self.configs.len()));
        self.warned.clear();
        self.retry.clear();
        for index in 0..self.sessions.len() {
            let Session { config, port, unwanted, .. } = &self.sessions[index];
            let still_wanted = self.configs.iter().any(|new| {
                new.address == config.address && new.profile == config.profile && new.allows_port(*port)
            });
            if !still_wanted && !unwanted {
                self.log(Scope::Config, Level::Info, format!("controller removed address={}", config.address));
                self.close(index);
            }
        }
        self.open_wanted();
    }

    /// Opens every registered controller that is there and not in use.
    fn open_wanted(&mut self) {
        let now = Instant::now();
        self.retry.retain(|_, at| *at > now);
        for config in self.configs.clone() {
            let address = config.address.clone();
            if self.retry.contains_key(&address)
                || self.sessions.iter().any(|session| session.config.address == address)
            {
                continue;
            }
            let Some(found) = self.found.iter().find(|found| found.connected && found.address == address) else {
                continue;
            };
            let found = found.clone();
            let ports: Vec<u32> = (0..self.options.max_ports).collect();
            let occupied: Vec<u32> = self.sessions.iter().map(|session| session.port).collect();
            let Some(port) = config.select_port(&ports, &occupied) else {
                let allowed = config::format_ports(&config.ports);
                self.warn_once(&address, &format!("no available virtual port address={address} ports=[{allowed}]"));
                continue;
            };
            let model = match config.profile {
                config::Profile::Unspecified => found.model,
                config::Profile::Dse => &DSE,
                config::Profile::Ds5 => &vds_usbip::profile::DS5,
            };
            self.next_id += 1;
            let id = self.next_id;
            self.log(Scope::Config, Level::Info, format!(
                "controller assigned address={address} port={port} profile={}", model.name
            ));
            self.sessions.push(Session { id, config, port, model, state: State::Opening, unwanted: false });
            let (system, reporter) = (self.system.clone(), Arc::new(Reporter(id, self.sender.clone())));
            std::thread::spawn(move || {
                let result = system.open(&found, reporter.clone());
                reporter.send(SessionEvent::Opened(result));
            });
        }
    }

    /// Prepares an open controller and plugs it in.
    fn start(&mut self, index: usize, mut link: S::Link, features: Vec<Vec<u8>>) -> Result<()> {
        let session = &mut self.sessions[index];
        let (id, number) = (session.id, session.port);
        let persona = self.companion.settings.host_persona;
        self.settings.host_persona = persona;
        let reporter = Reporter(id, self.sender.clone());
        let label = format!("usbip port {number}");
        let device = Arc::new(Device::for_host(Host::Windows, Box::new(reporter), self.logger.clone(), label));
        device.set_profile(Profile::for_persona(persona, session.model));

        let mut port = Port::new(port_path(number))?;
        port.audio_prime_chunks = AUDIO_PRIME_CHUNKS;
        port.set_persona(persona)?;
        let mut usb = VirtualUsb(device.clone());
        let unwanted = session.unwanted;
        let prepared = (|| {
            for report in &features {
                port.cache_feature(report, &mut usb, false, &env!(self))?;
            }
            link.try_send(&port.output_state.build_bt_init_report())?;
            port.mark_state_sent();
            // Opens the mic now if it is on, so it is ready for a recording.
            port.sync_mic(Some(&mut link), &env!(self))
        })();
        let session = &mut self.sessions[index];
        session.state = State::Open(Box::new(Bridge { port, usb, link, plug: None }));
        if unwanted || prepared.is_err() {
            self.put_back(index);
            return prepared;
        }
        self.links_changed = true;
        let (system, sender) = (self.system.clone(), self.sender.clone());
        std::thread::spawn(move || {
            let lost = Reporter(id, sender.clone());
            let on_lost = Box::new(move || lost.lost("Windows dropped the virtual controller".into()));
            let result = system.plug(number, device, on_lost);
            Reporter(id, sender).send(SessionEvent::Plugged(result));
        });
        Ok(())
    }

    /// Turns controllers off; the lost connection then cleans up.
    fn power_off(&self, addresses: Vec<String>, why: &'static str) {
        let (system, logger) = (self.system.clone(), self.logger.clone());
        std::thread::spawn(move || {
            for address in addresses {
                power_off(&*system, &*logger, &address, why);
            }
        });
    }

    /// Brings every controller in line with the companion app's settings and
    /// momentary effects.
    fn apply_companion(&mut self) {
        self.companion.expire_actuation(Instant::now());
        self.applied_version = self.companion.actuation.version;
        if std::mem::take(&mut self.companion.actuation.power_off_pending) {
            self.power_off(self.connected_addresses(), "turned off from the companion app");
        }
        let overrides = self.settings.apply_companion(&self.companion);
        for index in 0..self.sessions.len() {
            let persona = self.settings.host_persona;
            let Some(Bridge { port, link, .. }) = self.sessions[index].bridge() else { continue };
            if port.persona != persona {
                // Another USB device, so it has to be plugged in anew.
                let address = &self.sessions[index].config.address;
                self.log(Scope::Companion, Level::Info,
                    format!("host persona switch address={address}: reopening the virtual controller"));
                self.close(index);
                continue;
            }
            let result = port.apply_companion(&self.companion.settings, overrides.clone(), link, &env!(self));
            self.check(index, result);
        }
    }

    /// Sends what is due: a deferred state report first, then audio.
    fn flush_outputs(&mut self) {
        for index in 0..self.sessions.len() {
            let Some(Bridge { port, link, .. }) = self.sessions[index].bridge() else { continue };
            let env = &env!(self);
            let mut flush = || {
                port.retry_mic_open(link, env)?;
                port.enqueue_waveout(env)?;
                if port.flush_pending_state(link, env)? {
                    port.flush_audio(link, env)?;
                }
                Ok(())
            };
            let result = flush();
            self.check(index, result);
        }
    }

    fn answer(&mut self, request: &str, targets: Result<Vec<Found>>) -> String {
        self.companion.audio_status = self.sessions.iter().find_map(Session::connected)
            .map(|bridge| bridge.port.audio_status()).unwrap_or_default();
        match control::parse_command(request) {
            Some((command, _)) if command == "audio" => return self.audio_reply(),
            Some((command, _)) if command == "bluetooth" => {
                return control::error_reply("Bluetooth modes are not available on Windows");
            }
            Some((command, fields)) if command == "log" => {
                return control::handle_log_request(
                    &fields, &self.options.log_path, &mut self.trace_flags, &*self.logger,
                );
            }
            Some((command, _)) if command == "version" => return control::version_reply(crate::VERSION),
            _ => {}
        }
        Control {
            db_path: &self.options.db_path,
            controllers: &self.controller_statuses(),
            ports: &self.port_statuses(),
            list_targets: &|| targets.clone().map(as_targets),
            trace_flags: &mut self.trace_flags,
            reload_requested: &mut self.reload_requested,
            companion: &mut self.companion,
            logger: &*self.logger,
            now: Instant::now(),
        }
        .handle(request)
    }

    fn controller_statuses(&self) -> Vec<ControllerStatus> {
        let status = |config: &ControllerConfig| {
            let address = config.address.clone();
            let session = self.sessions.iter().find(|session| session.config.address == address);
            match session.and_then(Session::connected) {
                Some(bridge) => ControllerStatus {
                    address,
                    connected: true,
                    path: bridge.port.path.clone(),
                    battery_status: bridge.port.battery_status,
                    rssi: None,
                },
                None => ControllerStatus { address, ..Default::default() },
            }
        };
        self.configs.iter().map(status).collect()
    }

    fn port_statuses(&self) -> Vec<PortStatus> {
        let status = |port| {
            let session = self.sessions.iter().find(|session| session.port == port && !session.unwanted);
            let address = session.map_or(String::new(), |session| session.config.address.clone());
            PortStatus {
                port,
                path: port_path(port),
                occupied: session.is_some(),
                device_address: address.clone(),
                address,
            }
        };
        (0..self.options.max_ports).map(status).collect()
    }

    fn audio_reply(&mut self) -> String {
        let (now, settings) = (Instant::now(), &self.settings);
        let ports = self.sessions.iter_mut().filter_map(Session::bridge);
        let ports = ports.map(|bridge| bridge.port.audio_stats_json(now, settings));
        Object::default().bool("OK", true).string("error", "").array("ports", ports).line()
    }
}

fn as_targets(found: Vec<Found>) -> Vec<ControllerTarget> {
    let mut targets: Vec<_> = found.into_iter().map(|found| ControllerTarget {
        address: found.address,
        name: found.name,
        profile: if std::ptr::eq(found.model, &DSE) { config::Profile::Dse } else { config::Profile::Ds5 },
        online: found.connected,
    }).collect();
    targets.sort_by(|a, b| a.address.cmp(&b.address));
    targets
}

fn power_off(system: &impl System, logger: &dyn Logger, address: &str, why: &str) {
    let (level, text) = match system.disconnect(address) {
        Ok(true) => (Level::Info, format!("controller turned off address={address} ({why})")),
        Ok(false) => (Level::Warn, format!("turn off: no Bluetooth radio knew address={address}")),
        Err(Error(error)) => (Level::Warn, format!("turn off failed address={address} error={error}")),
    };
    logger.log(Scope::Bluetooth, level, &text);
}
