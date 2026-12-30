// SPDX-License-Identifier: AGPL-3.0-only
//! The whole Linux daemon with a pretend controller, host and BlueZ. Sockets,
//! the main loop, the control socket and the bridge are the real ones.
#![cfg(target_os = "linux")]

use std::collections::VecDeque;
use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::{AsFd, BorrowedFd, FromRawFd, OwnedFd};
use std::os::unix::net::{UnixDatagram, UnixStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use vds_core::bridge::Usb;
use vds_core::config::{ControllerTarget, Profile as Model};
use vds_core::log::{FileLogger, Logger};
use vds_core::{Error, Result};
use vds_protocol::frame::FrameType;
use vds_usbip::profile::Profile;
use vdsd::linux::clients;
use vdsd::linux::daemon::{Daemon, Signals};
use vdsd::linux::l2cap::{Channel, Listener};
use vdsd::linux::sleep::SleepWatcher;
use vdsd::linux::system::{System, VirtualUsb};
use vdsd::options::Options;

const ADDRESS: &str = "aa:bb:cc:dd:ee:01";
const OTHER: &str = "aa:bb:cc:dd:ee:02";
const WAIT: Duration = Duration::from_secs(5);

/// What the daemon did to a virtual port or BlueZ.
#[derive(Clone, Debug, PartialEq)]
enum Event {
    Plugged(u32, &'static str),
    Unplugged(u32),
    Frame(u32, FrameType, Vec<u8>),
    Disconnected(String),
    InputPlugin(bool),
}

struct FakeUsb {
    index: u32,
    profile: &'static str,
    plugged: bool,
    frames: UnixDatagram,
    events: Sender<Event>,
}

impl Usb for FakeUsb {
    fn write_frame(&mut self, kind: FrameType, payload: &[u8]) -> Result<bool> {
        let _ = self.events.send(Event::Frame(self.index, kind, payload.to_vec()));
        Ok(true)
    }
}

impl VirtualUsb for FakeUsb {
    fn frames_fd(&self) -> BorrowedFd<'_> {
        self.frames.as_fd()
    }
    fn next_frame<'a>(&self, buffer: &'a mut [u8]) -> Option<(FrameType, &'a [u8])> {
        let size = self.frames.recv(buffer).ok()?;
        Some((FrameType::from_value(buffer[0].into())?, &buffer[1..size]))
    }
    fn set_profile(&mut self, profile: &'static Profile) -> Result<()> {
        assert!(!self.plugged);
        self.profile = profile.name;
        Ok(())
    }
    fn connect(&mut self) -> Result<()> {
        self.plugged = true;
        let _ = self.events.send(Event::Plugged(self.index, self.profile));
        Ok(())
    }
    fn disconnect(&mut self) {
        if std::mem::take(&mut self.plugged) {
            let _ = self.events.send(Event::Unplugged(self.index));
        }
    }
    fn hidraw_node(&self) -> Option<String> {
        None
    }
}

/// Channels waiting to be accepted, each announced by a byte on a socket.
struct Waiting {
    queue: Mutex<VecDeque<(String, OwnedFd)>>,
    bell: UnixDatagram,
    listener: UnixDatagram,
}

impl Waiting {
    fn new() -> Self {
        let (bell, listener) = UnixDatagram::pair().unwrap();
        listener.set_nonblocking(true).unwrap();
        Self { queue: Default::default(), bell, listener }
    }
}

struct FakeListener(Arc<[Waiting; 2]>);

impl Listener for FakeListener {
    fn fd(&self, channel: Channel) -> BorrowedFd<'_> {
        self.0[channel as usize].listener.as_fd()
    }
    fn accept(&self, channel: Channel) -> Result<Option<(String, OwnedFd)>> {
        let waiting = &self.0[channel as usize];
        if waiting.listener.recv(&mut [0]).is_err() {
            return Ok(None);
        }
        Ok(waiting.queue.lock().unwrap().pop_front())
    }
}

struct FakeSystem {
    waiting: Arc<[Waiting; 2]>,
    hosts: Mutex<VecDeque<UnixDatagram>>,
    events: Sender<Event>,
    normal: Arc<AtomicBool>,
    online: Arc<AtomicBool>,
    listen_failures: AtomicU32,
}

impl System for FakeSystem {
    type Usb = FakeUsb;
    type Listener = FakeListener;

    fn open_port(&self, index: u32, _: Arc<dyn Logger>) -> Result<FakeUsb> {
        let frames = self.hosts.lock().unwrap().pop_front().unwrap();
        Ok(FakeUsb { index, profile: "", plugged: false, frames, events: self.events.clone() })
    }
    fn listen(&self) -> Result<FakeListener> {
        if self.listen_failures.try_update(Relaxed, Relaxed, |left| left.checked_sub(1)).is_ok() {
            return Err(Error("in use".into()));
        }
        Ok(FakeListener(self.waiting.clone()))
    }
    fn modalias(&self, address: &str) -> Result<Option<String>> {
        Ok(match address {
            ADDRESS => Some("usb:v054Cp0DF2d0100".into()),
            _ => None,
        })
    }
    fn disconnect(&self, address: &str) -> Result<bool> {
        let _ = self.events.send(Event::Disconnected(address.into()));
        Ok(true)
    }
    fn targets(&self) -> Result<Vec<ControllerTarget>> {
        let target = |address: &str, online| ControllerTarget {
            address: address.into(),
            name: "Pad".into(),
            profile: Model::Dse,
            online,
        };
        Ok(vec![target(ADDRESS, self.online.load(Relaxed)), target(OTHER, false)])
    }
    fn hid_device_present(&self, _: &str) -> bool {
        false
    }
    fn input_plugin_enabled(&self) -> bool {
        self.normal.load(Relaxed)
    }
    fn set_input_plugin(&self, enabled: bool) -> Result<()> {
        self.normal.store(enabled, Relaxed);
        let _ = self.events.send(Event::InputPlugin(enabled));
        Ok(())
    }
    fn sleep_watcher(&self) -> Result<SleepWatcher> {
        Err(Error("not in tests".into()))
    }
    fn grab_touchpads(&self, _: &dyn Logger) -> Vec<File> {
        Vec::new()
    }
    fn rssi(_: &str) -> Option<i8> {
        Some(-3)
    }
}

struct Bench {
    dir: PathBuf,
    waiting: Arc<[Waiting; 2]>,
    hosts: Vec<UnixDatagram>,
    events: Receiver<Event>,
    online: Arc<AtomicBool>,
    signals: Arc<Signals>,
    thread: Option<JoinHandle<Result<()>>>,
}

impl Bench {
    fn new(name: &str) -> Self {
        Self::with(name, 0)
    }

    fn with(name: &str, listen_failures: u32) -> Self {
        let dir = std::env::temp_dir().join(format!("vdsd-test-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let waiting = Arc::new([Waiting::new(), Waiting::new()]);
        let (sender, events) = channel();
        let pairs: Vec<_> = (0..2).map(|_| UnixDatagram::pair().unwrap()).collect();
        let (hosts, daemon): (Vec<_>, VecDeque<_>) = pairs.into_iter().unzip();
        daemon.iter().for_each(|socket| socket.set_nonblocking(true).unwrap());
        let online = Arc::new(AtomicBool::new(false));
        let system = FakeSystem {
            waiting: waiting.clone(),
            hosts: Mutex::new(daemon),
            events: sender,
            normal: Default::default(),
            online: online.clone(),
            listen_failures: listen_failures.into(),
        };
        let options = Options {
            db_path: dir.join("vdsd.db"),
            log_path: dir.join("vdsd.log"),
            socket: dir.join("sock"),
            max_ports: 2,
            ..Default::default()
        };
        let signals = Arc::<Signals>::default();
        let logger = Arc::new(FileLogger::open(&options.log_path).unwrap());
        let mut daemon = Daemon::new(system, options, logger).unwrap();
        let thread = std::thread::spawn({
            let signals = signals.clone();
            move || daemon.run(&signals)
        });
        Self { dir, waiting, hosts, events, online, signals, thread: Some(thread) }
    }

    fn ask(&self, request: &str) -> String {
        clients::request(&self.dir.join("sock"), &format!("{request}\n")).unwrap()
    }

    fn attach(&self, address: &str, profile: &str) {
        let reply = self.ask(&format!(
            r#"{{"command":"attach","address":"{address}","profile":"{profile}","ports":[]}}"#
        ));
        assert!(reply.starts_with(r#"{"OK":true"#), "{reply}");
    }

    /// Runs one companion command (value, payload).
    fn command(&self, id: u8, value: u16) {
        let mut report = [0u8; 64];
        report[..7].copy_from_slice(&[0x02, b'D', b'S', b'5', b'B', 1, 16]);
        report[7] = id;
        report[9..11].copy_from_slice(&value.to_le_bytes());
        let request = format!(r#"{{"command":"companion","op":"set","report":{report:?}}}"#);
        assert_eq!(self.ask(&request.replace(' ', "")), "{\"OK\":true}\n");
    }

    /// The next event that `pick` accepts; others are skipped.
    fn expect<T>(&self, what: &str, mut pick: impl FnMut(&Event) -> Option<T>) -> T {
        let deadline = Instant::now() + WAIT;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.events.recv_timeout(left) {
                Ok(event) => {
                    if let Some(found) = pick(&event) {
                        return found;
                    }
                }
                Err(_) => panic!("no {what}; log:\n{}", self.log()),
            }
        }
    }

    fn expect_event(&self, wanted: Event) {
        self.expect(&format!("{wanted:?}"), |event| (*event == wanted).then_some(()));
    }

    fn log(&self) -> String {
        std::fs::read_to_string(self.dir.join("vdsd.log")).unwrap()
    }

    fn host(&self, port: usize, kind: FrameType, payload: &[u8]) {
        self.hosts[port].send(&[&[kind as u8], payload].concat()).unwrap();
    }

    fn stop(mut self) -> String {
        self.signals.stop.store(true, Relaxed);
        // Wakes the daemon, which may stop before it answers.
        let _ = UnixStream::connect(self.dir.join("sock"));
        self.thread.take().unwrap().join().unwrap().unwrap();
        assert!(!self.dir.join("sock").exists());
        let log = self.log();
        std::fs::remove_dir_all(&self.dir).unwrap();
        log
    }
}

/// The controller's end of both channels.
struct Controller {
    control: File,
    interrupt: File,
}

fn seqpacket() -> (File, OwnedFd) {
    let mut fds = [0; 2];
    // SAFETY: an array for both descriptors, which are owned at once.
    unsafe {
        let kind = libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC;
        assert_eq!(libc::socketpair(libc::AF_UNIX, kind, 0, fds.as_mut_ptr()), 0);
        let timeout = libc::timeval { tv_sec: 5, tv_usec: 0 };
        libc::setsockopt(
            fds[0], libc::SOL_SOCKET, libc::SO_RCVTIMEO, (&raw const timeout).cast(),
            size_of_val(&timeout) as libc::socklen_t,
        );
        libc::fcntl(fds[1], libc::F_SETFL, libc::O_NONBLOCK);
        (File::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1]))
    }
}

impl Controller {
    fn connect(bench: &Bench, address: &str) -> Self {
        let open = |channel: Channel| {
            let (ours, theirs) = seqpacket();
            let waiting = &bench.waiting[channel as usize];
            waiting.queue.lock().unwrap().push_back((address.into(), theirs));
            waiting.bell.send(&[1]).unwrap();
            ours
        };
        Self { control: open(Channel::Control), interrupt: open(Channel::Interrupt) }
    }

    /// Connects and answers what the daemon asks at first.
    fn start(bench: &Bench, address: &str) -> Self {
        let mut controller = Self::connect(bench, address);
        for id in [0x09, 0x20, 0x05] {
            assert_eq!(controller.read_control(), [0x43, id]);
            controller.control.write_all(&[0xa3, id, 1, 2, 3]).unwrap();
        }
        let init = controller.read();
        assert_eq!((init[0], init.len()), (0xa2, 143));
        controller
    }

    fn read_control(&mut self) -> Vec<u8> {
        let mut buffer = [0; 1024];
        let size = self.control.read(&mut buffer).expect("no control packet");
        buffer[..size].to_vec()
    }

    fn read(&mut self) -> Vec<u8> {
        let mut buffer = [0; 1024];
        let size = self.interrupt.read(&mut buffer).expect("no output packet");
        buffer[..size].to_vec()
    }

    /// The next output report with this ID.
    fn report(&mut self, id: u8) -> Vec<u8> {
        loop {
            let packet = self.read();
            if packet[1] == id {
                return packet;
            }
        }
    }

    fn input(&mut self, stick: u8) {
        let mut packet = [0; 79];
        packet[..3].copy_from_slice(&[0xa1, 0x31, 0x01]);
        packet[3] = stick;
        packet[3 + 52] = 0x18; // battery 80 %, charging
        self.interrupt.write_all(&packet).unwrap();
    }
}

#[test]
fn bridges_a_controller() {
    let bench = Bench::new("bridge");
    bench.attach(ADDRESS, "");
    // The model comes from BlueZ when the config does not name one.
    let mut controller = Controller::start(&bench, ADDRESS);
    bench.expect_event(Event::Plugged(0, "dse"));

    controller.input(0x42);
    let report = bench.expect("input report", |event| match event {
        Event::Frame(0, FrameType::UsbHidIn, report) => Some(report.clone()),
        _ => None,
    });
    assert_eq!((report.len(), report[0], report[1]), (64, 1, 0x42));

    // A light bar colour from the host reaches the controller.
    let mut output = [0u8; 48];
    output[..3].copy_from_slice(&[0x02, 0x00, 0x04]);
    output[45..].copy_from_slice(&[10, 20, 30]);
    bench.host(0, FrameType::UsbHidOut, &output);
    let deadline = Instant::now() + WAIT;
    while !controller.report(0x31).windows(3).any(|bytes| bytes == [10, 20, 30]) {
        assert!(Instant::now() < deadline, "no light bar update");
    }

    // An uncached feature report is fetched, a primed one is not.
    bench.host(0, FrameType::UsbFeatureGet, &[0x22, 0, 0, 0]);
    assert_eq!(controller.read_control(), [0x43, 0x22]);
    controller.control.write_all(&[0xa3, 0x22, 9, 9]).unwrap();
    bench.expect("feature reply", |event| {
        matches!(event, Event::Frame(0, FrameType::UsbFeatureReply, reply) if reply[0] == 0x22)
            .then_some(())
    });

    let list = bench.ask(r#"{"command":"list"}"#);
    assert!(list.contains(ADDRESS) && list.contains("/dev/vds0"), "{list}");
    let audio = bench.ask(r#"{"command":"audio"}"#);
    assert!(audio.starts_with(r#"{"OK":true,"error":"","ports":[{"path":"/dev/vds0""#), "{audio}");

    // A second persona replugs the USB side only.
    bench.command(0x21, 2);
    bench.expect_event(Event::Unplugged(0));
    bench.expect_event(Event::Plugged(0, "ds4"));
    controller.input(0x43);
    bench.expect("input after the persona switch", |event| {
        matches!(event, Event::Frame(0, FrameType::UsbHidIn, report) if report[1] == 0x43)
            .then_some(())
    });

    // Turn Off drops the link through BlueZ; PS reconnects.
    bench.command(0x11, 0);
    bench.expect_event(Event::Unplugged(0));
    bench.expect_event(Event::Disconnected(ADDRESS.into()));
    let controller = Controller::start(&bench, ADDRESS);
    bench.expect_event(Event::Plugged(0, "ds4"));

    // So does the controller going away by itself.
    drop(controller);
    bench.expect_event(Event::Unplugged(0));
    let _controller = Controller::start(&bench, ADDRESS);
    bench.expect_event(Event::Plugged(0, "ds4"));

    let log = bench.stop();
    assert!(log.ends_with("virtual USB disconnected\n"), "{log}");
}

#[test]
fn two_controllers_and_config_changes() {
    let bench = Bench::new("two");
    bench.attach(ADDRESS, "ds5");
    bench.attach(OTHER, "dse");
    let mut first = Controller::start(&bench, ADDRESS);
    bench.expect_event(Event::Plugged(0, "ds5"));
    let mut second = Controller::start(&bench, OTHER);
    bench.expect_event(Event::Plugged(1, "dse"));
    let ports = |event: &Event| match event {
        Event::Frame(port, FrameType::UsbHidIn, report) => Some((*port, report[1])),
        _ => None,
    };
    second.input(2);
    assert_eq!(bench.expect("second input", ports), (1, 2));
    first.input(1);
    assert_eq!(bench.expect("first input", ports), (0, 1));

    // Removing one leaves the other connected.
    let reply = bench.ask(&format!(r#"{{"command":"detach","address":"{ADDRESS}"}}"#));
    assert!(reply.starts_with(r#"{"OK":true"#), "{reply}");
    bench.expect("unplug", |event| match event {
        Event::Unplugged(port) => {
            assert_eq!(*port, 0);
            Some(())
        }
        _ => None,
    });
    second.input(3);
    assert_eq!(bench.expect("input after detach", ports), (1, 3));

    // A stranger is turned away: its channels close.
    let mut stranger = Controller::connect(&bench, ADDRESS);
    assert_eq!(stranger.control.read(&mut [0; 8]).unwrap(), 0);
    let log = bench.stop();
    assert!(log.contains("reason=unregistered address"), "{log}");
}

#[test]
fn failed_start_can_be_retried() {
    let bench = Bench::new("retry");
    bench.attach(ADDRESS, "ds5");
    bench.attach(OTHER, "");
    // Hangs up while being asked for its feature reports.
    let mut controller = Controller::connect(&bench, ADDRESS);
    controller.read_control();
    drop(controller);
    // BlueZ does not know this one's model.
    let mut unknown = Controller::connect(&bench, OTHER);
    assert_eq!(unknown.control.read(&mut [0; 8]).unwrap(), 0);
    let _controller = Controller::start(&bench, ADDRESS);
    bench.expect_event(Event::Plugged(0, "ds5"));
    let log = bench.stop();
    assert_eq!(log.matches("connect failed").count(), 2, "{log}");
}

/// Audio must keep its pace while clients dawdle.
#[test]
fn audio_keeps_time() {
    let bench = Bench::new("audio");
    bench.attach(ADDRESS, "ds5");
    let mut controller = Controller::start(&bench, ADDRESS);
    bench.expect_event(Event::Plugged(0, "ds5"));
    bench.host(0, FrameType::UsbInterface, &[1, 1, 1, 0]);
    let mut idle = UnixStream::connect(bench.dir.join("sock")).unwrap();

    let playing = Arc::new(AtomicBool::new(true));
    let host = bench.hosts[0].try_clone().unwrap();
    let player = std::thread::spawn({
        let playing = playing.clone();
        move || {
            // 1 ms of four-channel 48 kHz sound per frame.
            let samples = (0..192).flat_map(|i| ((i % 50 * 400) as i16).to_le_bytes());
            let frame: Vec<u8> = [FrameType::UsbAudioOut as u8].into_iter().chain(samples).collect();
            let start = Instant::now();
            for ms in 1u64.. {
                if !playing.load(Relaxed) {
                    break;
                }
                host.send(&frame).unwrap();
                std::thread::sleep((start + Duration::from_millis(ms)).saturating_duration_since(Instant::now()));
            }
        }
    });
    controller.report(0x36);
    let start = Instant::now();
    let mut packets = 0;
    while start.elapsed() < Duration::from_secs(3) {
        controller.report(0x36);
        packets += 1;
    }
    playing.store(false, Relaxed);
    player.join().unwrap();
    // 48000 / 512 = 93.75 packets per second.
    assert!((272..=290).contains(&packets), "{packets} packets in 3 s");
    // The silent client was hung up on.
    idle.set_read_timeout(Some(WAIT)).unwrap();
    assert_eq!(idle.read(&mut [0; 8]).unwrap(), 0);
    let log = bench.stop();
    assert!(log.contains("control client sent no request in time"), "{log}");
}

#[test]
fn bluetooth_modes() {
    let bench = Bench::with("modes", 1);
    bench.attach(ADDRESS, "ds5");
    let get = r#"{"command":"bluetooth","op":"get"}"#;
    // The first attempt to listen fails; the next follows within 2 s.
    let deadline = Instant::now() + WAIT;
    while !bench.ask(get).contains(r#""listening":true"#) {
        assert!(Instant::now() < deadline, "{}", bench.log());
        std::thread::sleep(Duration::from_millis(50));
    }
    let _controller = Controller::start(&bench, ADDRESS);
    bench.expect_event(Event::Plugged(0, "ds5"));

    let reply = bench.ask(r#"{"command":"bluetooth","op":"set","mode":"normal","auto":"on"}"#);
    assert!(reply.contains(r#""mode":"normal","switching":true"#), "{reply}");
    bench.expect_event(Event::Unplugged(0));
    bench.expect_event(Event::InputPlugin(true));
    let reply = bench.ask(get);
    assert!(reply.contains(r#""mode":"normal","switching":false,"listening":false"#), "{reply}");
    // The controller connects to BlueZ, so vdsd takes over again.
    bench.online.store(true, Relaxed);
    bench.expect_event(Event::InputPlugin(false));
    let _controller = Controller::start(&bench, ADDRESS);
    bench.expect_event(Event::Plugged(0, "ds5"));
    bench.stop();
}

#[test]
fn control_requests() {
    let bench = Bench::new("control");
    assert_eq!(
        bench.ask(r#"{"command":"version"}"#),
        format!("{{\"OK\":true,\"version\":\"{}\"}}\n", vdsd::VERSION)
    );
    assert!(bench.ask(r#"{"command":"list-targets"}"#).contains("Pad"));
    assert!(bench.ask("nonsense").starts_with(r#"{"OK":false"#));
    assert!(bench.ask(r#"{"command":"log"}"#).contains("started socket="));
    // A request in pieces, and one that never ends.
    let mut client = UnixStream::connect(bench.dir.join("sock")).unwrap();
    client.write_all(b"{\"command\":").unwrap();
    std::thread::sleep(Duration::from_millis(50));
    client.write_all(b"\"version\"}\n").unwrap();
    let mut reply = String::new();
    client.read_to_string(&mut reply).unwrap();
    assert!(reply.contains("version"));
    assert!(bench.ask(&"x".repeat(8191)).starts_with(r#"{"OK":false"#));
    // Reopening the log after rotation.
    std::fs::rename(bench.dir.join("vdsd.log"), bench.dir.join("old.log")).unwrap();
    bench.signals.reopen_log.store(true, Relaxed);
    bench.ask(r#"{"command":"list"}"#);
    let log = bench.stop();
    assert!(log.contains("reopened log file"), "{log}");
}
