// SPDX-License-Identifier: AGPL-3.0-only
//! The Windows main loop with pretend controllers and a pretend host.

use super::daemon::{Daemon, Event, Found, LinkEvents, SessionEvent, System};
use crate::options::Options;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::SeqCst};
use std::sync::mpsc::{Receiver, Sender, channel, sync_channel};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use vds_core::bridge::Bluetooth;
use vds_core::log::FileLogger;
use vds_core::{Error, Result};
use vds_protocol::frame::FrameType;
use vds_usbip::device::Device;
use vds_usbip::profile::{DS5, DSE};

const ADDRESS: &str = "aa:bb:cc:dd:ee:01";
const OTHER: &str = "aa:bb:cc:dd:ee:02";
const WAIT: Duration = Duration::from_secs(5);
/// The companion command "turn off when the PC sleeps".
const SUSPEND_DISCONNECT: u8 = 0x0f;

/// What the daemon did.
#[derive(Clone, Debug, PartialEq)]
enum Act {
    Opened(String),
    Closed(String),
    Plugged(u32, &'static str),
    Unplugged(u32),
    Sent(String, Vec<u8>),
    Asked(u8),
    Disconnected(String),
}

type OnLost = Box<dyn Fn() + Send + Sync>;

#[derive(Default)]
struct World {
    /// The links' events, by address.
    links: Mutex<Vec<(String, Arc<dyn LinkEvents>)>>,
    plugs: Mutex<Vec<(u32, OnLost)>>,
    failing_plugs: AtomicU32,
    failing_opens: AtomicU32,
    lost_while_opening: AtomicBool,
}

struct Fake {
    world: Arc<World>,
    acts: Sender<Act>,
}

struct FakeLink {
    address: String,
    acts: Sender<Act>,
}

impl Bluetooth for FakeLink {
    fn try_send(&mut self, report: &[u8]) -> Result<bool> {
        let _ = self.acts.send(Act::Sent(self.address.clone(), report.to_vec()));
        Ok(true)
    }
    fn get_feature(&mut self, id: u8) -> Result<Option<Vec<u8>>> {
        let _ = self.acts.send(Act::Asked(id));
        Ok(None)
    }
    fn set_feature(&mut self, _: &[u8]) -> Result<()> {
        Ok(())
    }
}

impl Drop for FakeLink {
    fn drop(&mut self) {
        let _ = self.acts.send(Act::Closed(self.address.clone()));
    }
}

struct FakePlug(u32, Sender<Act>);

impl Drop for FakePlug {
    fn drop(&mut self) {
        let _ = self.1.send(Act::Unplugged(self.0));
    }
}

fn take_one(counter: &AtomicU32) -> bool {
    counter.try_update(SeqCst, SeqCst, |left| left.checked_sub(1)).is_ok()
}

impl System for Fake {
    type Link = FakeLink;
    type Plug = FakePlug;

    fn open(&self, found: &Found, events: Arc<dyn LinkEvents>) -> Result<(FakeLink, Vec<Vec<u8>>)> {
        if take_one(&self.world.failing_opens) {
            return Err(Error("in use".into()));
        }
        let address = found.address.clone();
        let _ = self.acts.send(Act::Opened(address.clone()));
        if self.world.lost_while_opening.swap(false, SeqCst) {
            events.lost("gone".into());
        }
        self.world.links.lock().unwrap().push((address.clone(), events));
        let link = FakeLink { address, acts: self.acts.clone() };
        Ok((link, vec![vec![0x09, 1, 2, 3], vec![0x05, 4, 5, 6]]))
    }

    fn plug(&self, port: u32, usb: Arc<Device>, on_lost: OnLost) -> Result<FakePlug> {
        if take_one(&self.world.failing_plugs) {
            return Err(Error("no driver".into()));
        }
        self.world.plugs.lock().unwrap().push((port, on_lost));
        let _ = self.acts.send(Act::Plugged(port, usb.profile().name));
        Ok(FakePlug(port, self.acts.clone()))
    }

    fn disconnect(&self, address: &str) -> Result<bool> {
        let _ = self.acts.send(Act::Disconnected(address.into()));
        Ok(true)
    }
}

struct Bench {
    dir: PathBuf,
    world: Arc<World>,
    acts: Receiver<Act>,
    events: Sender<Event<Fake>>,
    thread: Option<JoinHandle<()>>,
}

fn found(address: &str) -> Found {
    Found {
        address: address.into(),
        name: "Pad".into(),
        model: if address == ADDRESS { &DSE } else { &DS5 },
        connected: true,
        path: "path".into(),
        instance: "instance".into(),
    }
}

impl Bench {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("vdsd-win-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let options = Options {
            db_path: dir.join("vdsd.db"),
            log_path: dir.join("vdsd.log"),
            max_ports: 2,
            ..Default::default()
        };
        let world = Arc::<World>::default();
        let (sender, acts) = channel();
        let logger = Arc::new(FileLogger::open(&options.log_path).unwrap());
        let mut daemon = Daemon::new(Fake { world: world.clone(), acts: sender }, options, logger);
        let events = daemon.sender();
        let thread = Some(std::thread::spawn(move || daemon.run()));
        Self { dir, world, acts, events, thread }
    }

    /// With both controllers there, and the first one registered.
    fn attached(name: &str) -> Self {
        let bench = Self::new(name);
        bench.attach(ADDRESS);
        bench.scan();
        bench
    }

    fn scan(&self) {
        self.events.send(Event::Found(Ok(vec![found(ADDRESS), found(OTHER)]))).unwrap();
    }

    fn ask(&self, request: &str) -> String {
        let (reply, answer) = sync_channel(1);
        let targets = Ok(vec![found(OTHER), found(ADDRESS)]);
        self.events.send(Event::Control { request: request.into(), targets, reply }).unwrap();
        answer.recv_timeout(WAIT).unwrap()
    }

    fn attach(&self, address: &str) {
        let reply = self.ask(&format!(
            r#"{{"command":"attach","address":"{address}","profile":"","ports":[]}}"#
        ));
        assert!(reply.starts_with(r#"{"OK":true"#), "{reply}");
    }

    fn command(&self, id: u8, value: u16) {
        let mut report = [0u8; 64];
        report[..7].copy_from_slice(&[0x02, b'D', b'S', b'5', b'B', 1, 16]);
        report[7] = id;
        report[9..11].copy_from_slice(&value.to_le_bytes());
        let request = format!(r#"{{"command":"companion","op":"set","report":{report:?}}}"#);
        assert_eq!(self.ask(&request.replace(' ', "")), "{\"OK\":true}\n");
    }

    fn expect<T>(&self, what: &str, mut pick: impl FnMut(&Act) -> Option<T>) -> T {
        let deadline = Instant::now() + WAIT;
        loop {
            match self.acts.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok(act) => {
                    if let Some(found) = pick(&act) {
                        return found;
                    }
                }
                Err(_) => panic!("no {what}; log:\n{}", self.log()),
            }
        }
    }

    /// Waits for these, in this order. What was sent is skipped.
    fn expect_acts(&self, wanted: &[Act]) {
        for wanted in wanted {
            let act = self.expect(&format!("{wanted:?}"), |act| {
                (!matches!(act, Act::Sent(..))).then(|| act.clone())
            });
            assert_eq!(act, *wanted, "log:\n{}", self.log());
        }
    }

    fn link(&self) -> Arc<dyn LinkEvents> {
        self.world.links.lock().unwrap().last().unwrap().1.clone()
    }

    fn log(&self) -> String {
        std::fs::read_to_string(self.dir.join("vdsd.log")).unwrap()
    }

    fn stop(mut self) -> String {
        self.events.send(Event::Stop).unwrap();
        self.thread.take().unwrap().join().unwrap();
        let log = self.log();
        std::fs::remove_dir_all(&self.dir).unwrap();
        log
    }
}

fn opened(address: &str) -> Act {
    Act::Opened(address.into())
}

fn closed(address: &str) -> Act {
    Act::Closed(address.into())
}

#[test]
fn bridges_a_controller() {
    let bench = Bench::attached("bridge");
    bench.expect_acts(&[opened(ADDRESS), Act::Plugged(0, "dse")]);
    // Wait until the daemon knows, too.
    let deadline = Instant::now() + WAIT;
    let list = loop {
        let list = bench.ask(r#"{"command":"list"}"#);
        if list.contains(r#""connected":true"#) {
            break list;
        }
        assert!(Instant::now() < deadline, "{list}");
    };
    assert!(list.contains("vds0"), "{list}");
    assert!(bench.ask(r#"{"command":"audio"}"#).contains("vds0"));
    let targets = bench.ask(r#"{"command":"list-targets"}"#);
    let lines: Vec<_> = targets.lines().collect();
    assert!(lines[0].contains(ADDRESS) && lines[0].contains(r#""registered":true"#), "{targets}");
    assert!(lines[1].contains(OTHER) && lines[1].contains(r#""registered":false"#), "{targets}");
    let bluetooth = bench.ask(r#"{"command":"bluetooth","op":"get"}"#);
    assert!(bluetooth.contains("not available on Windows"), "{bluetooth}");

    // The host asks for a feature report nobody has read yet.
    let usb = |kind, payload: &[u8]| {
        bench.events.send(Event::Session(1, SessionEvent::Usb(kind, payload.to_vec()))).unwrap();
    };
    usb(FrameType::UsbFeatureGet, &[0x22, 0, 0, 0]);
    bench.expect_acts(&[Act::Asked(0x22)]);
    // The host's light bar colour reaches the controller.
    let mut output = [0u8; 48];
    output[..3].copy_from_slice(&[0x02, 0x00, 0x04]);
    output[45..].copy_from_slice(&[10, 20, 30]);
    usb(FrameType::UsbHidOut, &output);
    bench.expect("light bar", |act| match act {
        Act::Sent(_, report) => report.windows(3).any(|bytes| bytes == [10, 20, 30]).then_some(()),
        _ => None,
    });

    // The registered controller goes, and its port with it.
    let reply = bench.ask(&format!(r#"{{"command":"detach","address":"{ADDRESS}"}}"#));
    assert!(reply.starts_with(r#"{"OK":true"#), "{reply}");
    bench.expect_acts(&[Act::Unplugged(0), closed(ADDRESS)]);
    let log = bench.stop();
    assert!(log.contains("controller released"), "{log}");
}

#[test]
fn sends_audio_in_time() {
    let bench = Bench::attached("audio");
    bench.expect_acts(&[opened(ADDRESS), Act::Plugged(0, "dse")]);
    let usb = |kind, payload: &[u8]| {
        bench.events.send(Event::Session(1, SessionEvent::Usb(kind, payload.to_vec()))).unwrap();
    };
    usb(FrameType::UsbInterface, &[1, 1, 1, 0]);
    // 10 ms at a time, as usbip-win2 delivers it.
    let samples = (0..1920).flat_map(|i| ((i % 50 * 400) as i16).to_le_bytes());
    let block: Vec<u8> = samples.collect();
    let start = Instant::now();
    for tick in 1..=200u64 {
        usb(FrameType::UsbAudioOut, &block);
        let next = start + Duration::from_millis(tick * 10);
        std::thread::sleep(next.saturating_duration_since(Instant::now()));
    }
    let packets = bench.acts.try_iter()
        .filter(|act| matches!(act, Act::Sent(_, report) if report[0] == 0x36))
        .count();
    // 93.75 packets per second, less what is collected at first.
    assert!((175..=190).contains(&packets), "{packets} packets in 2 s");
    bench.stop();
}

#[test]
fn lost_controllers_come_back() {
    let bench = Bench::attached("lost");
    bench.expect_acts(&[opened(ADDRESS), Act::Plugged(0, "dse")]);
    bench.link().lost("HID read failed".into());
    bench.expect_acts(&[Act::Unplugged(0), closed(ADDRESS)]);
    // Not at once: Windows may still list it.
    bench.scan();
    assert!(bench.acts.recv_timeout(Duration::from_millis(200)).is_err());
    std::thread::sleep(Duration::from_secs(1));
    bench.scan();
    bench.expect_acts(&[opened(ADDRESS), Act::Plugged(0, "dse")]);
    // The host lets go of the virtual controller.
    (bench.world.plugs.lock().unwrap().last().unwrap().1)();
    bench.expect_acts(&[Act::Unplugged(0), closed(ADDRESS)]);
    let log = bench.stop();
    assert!(log.contains("reason=HID read failed"), "{log}");
}

#[test]
fn failures_are_retried() {
    let bench = Bench::new("retry");
    bench.world.failing_opens.store(1, SeqCst);
    bench.world.failing_plugs.store(1, SeqCst);
    bench.world.lost_while_opening.store(true, SeqCst);
    bench.attach(ADDRESS);
    let retry = || {
        std::thread::sleep(Duration::from_millis(1100));
        bench.scan();
    };
    bench.scan(); // Does not open.
    retry(); // Opens, but the controller goes away.
    bench.expect_acts(&[opened(ADDRESS), closed(ADDRESS)]);
    retry(); // Cannot be plugged in.
    bench.expect_acts(&[opened(ADDRESS), closed(ADDRESS)]);
    retry();
    bench.expect_acts(&[opened(ADDRESS), Act::Plugged(0, "dse")]);
    let log = bench.stop();
    for reason in ["in use", "gone", "no driver"] {
        assert_eq!(log.matches(&format!("reason={reason}")).count(), 1, "{log}");
    }
}

#[test]
fn companion_commands() {
    let bench = Bench::attached("companion");
    bench.expect_acts(&[opened(ADDRESS), Act::Plugged(0, "dse")]);
    // Another persona is another USB device.
    bench.command(0x21, 2);
    bench.expect_acts(&[Act::Unplugged(0), closed(ADDRESS), opened(ADDRESS), Act::Plugged(0, "ds4")]);
    // A second controller gets the next port.
    bench.attach(OTHER);
    bench.expect_acts(&[opened(OTHER), Act::Plugged(1, "ds4")]);

    let sleep = || {
        let (sender, done) = sync_channel(1);
        bench.events.send(Event::Sleep(sender)).unwrap();
        done.recv_timeout(WAIT).unwrap();
    };
    sleep();
    bench.command(SUSPEND_DISCONNECT, 1);
    sleep();
    bench.expect_acts(&[Act::Disconnected(ADDRESS.into()), Act::Disconnected(OTHER.into())]);
    bench.command(0x11, 0);
    bench.expect_acts(&[Act::Disconnected(ADDRESS.into()), Act::Disconnected(OTHER.into())]);
    bench.stop();
}

#[test]
fn stopping_puts_everything_back() {
    let bench = Bench::attached("stop");
    bench.attach(OTHER);
    let mut plugged = 0;
    bench.expect("both plugged in", |act| {
        plugged += u32::from(matches!(act, Act::Plugged(..)));
        (plugged == 2).then_some(())
    });
    let Bench { dir, acts, events, thread, .. } = bench;
    events.send(Event::Stop).unwrap();
    thread.unwrap().join().unwrap();
    let acts: Vec<_> = acts.try_iter().filter(|act| !matches!(act, Act::Sent(..))).collect();
    assert_eq!(acts.len(), 4, "{acts:?}");
    for (port, address) in [(0, ADDRESS), (1, OTHER)] {
        let at = |wanted: Act| acts.iter().position(|act| *act == wanted).unwrap();
        assert!(at(Act::Unplugged(port)) < at(closed(address)), "{acts:?}");
    }
    std::fs::remove_dir_all(dir).unwrap();
}
