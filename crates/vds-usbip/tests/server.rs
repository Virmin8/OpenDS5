// SPDX-License-Identifier: MIT
//! A client like usbip-win2 against the server, with a Windows host's quirks.
use std::io::{Read, Write};
use std::net::{Ipv4Addr, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use vds_core::log::NoLog;
use vds_protocol::frame::FrameType;
use vds_usbip::device::Device;
use vds_usbip::model::{FrameSink, Host};
use vds_usbip::profile::{DS5, X360};
use vds_usbip::server::{Exported, Server, busid};

type Frames = Arc<Mutex<Vec<(FrameType, Vec<u8>)>>>;

struct Sink(Frames);

impl FrameSink for Sink {
    fn frame(&self, kind: FrameType, payload: &[u8]) -> bool {
        self.0.lock().unwrap().push((kind, payload.to_vec()));
        true
    }
}

struct Setup {
    server: Server,
    device: Arc<Device>,
    exported: Option<Exported>,
    frames: Frames,
    lost: Arc<AtomicUsize>,
}

fn setup() -> Setup {
    let server = Server::start((Ipv4Addr::LOCALHOST, 0).into()).unwrap();
    let frames = Frames::default();
    let sink = Box::new(Sink(frames.clone()));
    let device = Arc::new(Device::for_host(Host::Windows, sink, Arc::new(NoLog), "test"));
    let lost = Arc::new(AtomicUsize::new(0));
    let count = lost.clone();
    let on_lost = Box::new(move || {
        count.fetch_add(1, Relaxed);
    });
    let exported = server.export(1, device.clone(), || (), on_lost).unwrap();
    Setup { server, device, exported: Some(exported), frames, lost }
}

impl Setup {
    fn request(&self, code: u16, name: &str) -> TcpStream {
        let mut stream = TcpStream::connect(self.server.address()).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
        let mut bytes = [&[1, 0x11][..], &code.to_be_bytes(), &[0; 4]].concat();
        if code == 0x8003 {
            bytes.extend(name.bytes());
            bytes.resize(40, 0);
        }
        stream.write_all(&bytes).unwrap();
        stream
    }

    fn import(&self) -> TcpStream {
        let mut stream = self.request(0x8003, "1-2");
        let reply = read(&mut stream, 8 + 312);
        assert_eq!(reply[..8], [1, 0x11, 0, 3, 0, 0, 0, 0]);
        assert_eq!(&reply[8 + 256..][..4], b"1-2\0");
        stream
    }
}

fn read(stream: &mut TcpStream, size: usize) -> Vec<u8> {
    let mut bytes = vec![0; size];
    stream.read_exact(&mut bytes).unwrap();
    bytes
}

fn submit(stream: &mut TcpStream, seqnum: u32, words: [u32; 7], setup: [u8; 8], data: &[u8], packets: &[u32]) {
    let mut bytes = Vec::new();
    for word in [1, seqnum, 1].into_iter().chain(words) {
        bytes.extend(word.to_be_bytes());
    }
    bytes.extend(setup);
    bytes.extend(data);
    let mut offset = 0;
    for length in packets {
        for word in [offset, *length, 0, 0] {
            bytes.extend(word.to_be_bytes());
        }
        offset += length;
    }
    stream.write_all(&bytes).unwrap();
}

fn control(stream: &mut TcpStream, setup: [u8; 8], data: &[u8]) -> (i32, Vec<u8>) {
    let dir_in = u32::from(setup[0] >> 7);
    let length = u16::from_le_bytes([setup[6], setup[7]]).into();
    // usbip-win2 sends -1 packets for anything but audio.
    submit(stream, 9, [dir_in, 0, 0, length, 0, u32::MAX, 0], setup, data, &[]);
    let header = read(stream, 48);
    let word = |i: usize| u32::from_be_bytes(header[i * 4..][..4].try_into().unwrap());
    assert_eq!((word(0), word(1)), (3, 9));
    let size = if dir_in == 1 { word(6) as usize } else { 0 };
    (word(5) as i32, read(stream, size))
}

#[test]
fn lists_and_describes() {
    let setup = setup();
    let mut stream = setup.request(0x8005, "");
    let reply = read(&mut stream, 12 + 312 + 16);
    assert_eq!(reply[..12], [1, 0x11, 0, 5, 0, 0, 0, 0, 0, 0, 0, 1]);
    assert_eq!(&reply[12..][..23], b"/vds/virtual/dualsense1");
    let numbers = &reply[12 + 256 + 32..];
    assert_eq!(numbers[..12], [0, 0, 0, 1, 0, 0, 0, 2, 0, 0, 0, 3]);
    assert_eq!(numbers[12..24], [5, 0x4c, 0x0c, 0xe6, 1, 0, 0, 0, 0, 1, 1, 4]);
    assert_eq!(numbers[24..], [1, 1, 0, 0, 1, 2, 0, 0, 1, 2, 0, 0, 3, 0, 0, 0]);
    assert_eq!(X360.interfaces().collect::<Vec<_>>(), [[0xff, 0x5d, 1]]);
    assert_eq!(busid(0), "1-1");
}

#[test]
fn one_client_at_a_time() {
    let mut setup = setup();
    let exported = setup.exported.take().unwrap();
    assert!(!exported.wait_imported(Duration::from_millis(10)));
    let mut stream = setup.import();
    assert!(exported.wait_imported(Duration::from_secs(1)));
    for name in ["1-2", "1-1"] {
        assert_eq!(read(&mut setup.request(0x8003, name), 8), [1, 0x11, 0, 3, 0, 0, 0, 1]);
    }
    let (status, descriptor) = control(&mut stream, [0x80, 6, 0, 1, 0, 0, 18, 0], &[]);
    assert_eq!((status, &descriptor[8..12]), (0, &[0x4c, 0x05, 0xe6, 0x0c][..]));
    // Leaving is noticed, and the next client gets a turn.
    drop(stream);
    let start = Instant::now();
    while setup.lost.load(Relaxed) == 0 && start.elapsed() < Duration::from_secs(1) {
        std::thread::sleep(Duration::from_millis(5));
    }
    let mut stream = setup.import();
    drop(exported);
    assert_eq!(setup.lost.load(Relaxed), 1, "an unplug is not a loss");
    assert_eq!(stream.read(&mut [0]).unwrap(), 0);
    assert_eq!(read(&mut setup.request(0x8003, "1-2"), 8)[7], 1);
}

#[test]
fn windows_audio() {
    let setup = setup();
    let mut stream = setup.import();
    // The slider's range, then -6.02 dB.
    assert_eq!(control(&mut stream, [0xa1, 0x81, 0, 2, 0, 2, 2, 0], &[]), (0, vec![0, 0]));
    assert_eq!(control(&mut stream, [0xa1, 0x82, 0, 2, 0, 2, 2, 0], &[]), (0, vec![1, 0xda]));
    assert_eq!(control(&mut stream, [0xa1, 0x84, 0, 2, 0, 2, 2, 0], &[]), (0, vec![1, 0]));
    assert_eq!(control(&mut stream, [0x21, 1, 0, 2, 0, 2, 2, 0], &(-1541i16).to_le_bytes()).0, 0);

    let frame: Vec<u8> = [1000i16, -1000, 1000, -1000].iter().flat_map(|sample| sample.to_le_bytes()).collect();
    let pcm = frame.repeat(480);
    let start = Instant::now();
    for seqnum in 20..23 {
        submit(&mut stream, seqnum, [0, 1, 0, 3840, 0, 10, 0], [0; 8], &pcm, &[384; 10]);
    }
    // Every block is there at once; the replies keep the pace.
    for index in 0..3 {
        let reply = read(&mut stream, 48 + 160);
        assert_eq!(reply[4..8], (20 + index as u32).to_be_bytes());
        assert_eq!(reply[24..28], 3840u32.to_be_bytes());
        let due = Duration::from_millis(10 * index);
        // Windows' timers are only exact once vdsd has asked for that.
        let late = Duration::from_millis(if cfg!(windows) { 40 } else { 9 });
        assert!((due..due + late).contains(&start.elapsed()), "{index}: {:?}", start.elapsed());
        if index == 0 {
            std::thread::sleep(Duration::from_millis(1));
            assert_eq!(setup.frames.lock().unwrap().len(), 3);
        }
    }
    let frames = setup.frames.lock().unwrap();
    let samples: Vec<i16> = frames[0].1[..8].as_chunks::<2>().0.iter().map(|b| i16::from_le_bytes(*b)).collect();
    assert_eq!(frames[0].0, FrameType::UsbAudioOut);
    assert!((499..=501).contains(&samples[0]) && (-502..=-499).contains(&samples[1]), "{samples:?}");
    assert_eq!(samples[2..], [1000, -1000], "haptics keep their level");
}

#[test]
fn windows_reports_and_mic() {
    let setup = setup();
    let mut stream = setup.import();
    // Both kinds of report carry their ID already.
    assert_eq!(control(&mut stream, [0x21, 9, 0x80, 3, 3, 0, 3, 0], &[0x80, 1, 2]).0, 0);
    assert_eq!(control(&mut stream, [0x21, 9, 2, 2, 3, 0, 2, 0], &[2, 5]).0, 0);
    assert_eq!(*setup.frames.lock().unwrap(), [
        (FrameType::UsbFeatureSet, vec![0x80, 1, 2]), (FrameType::UsbHidOut, vec![2, 5]),
    ]);
    let mut record = |seqnum| {
        submit(&mut stream, seqnum, [1, 2, 0, 1920, 0, 10, 0], [0; 8], &[], &[192; 10]);
        let reply = read(&mut stream, 48 + 1920 + 160);
        reply[48..][..1920].iter().filter(|byte| **byte != 0).count()
    };
    setup.device.daemon_frame(FrameType::UsbAudioIn, &[7; 192 * 30]);
    assert_eq!(record(30), 0, "waits for a cushion");
    setup.device.daemon_frame(FrameType::UsbAudioIn, &[7; 192 * 15]);
    assert_eq!(record(31), 1920);
    assert_eq!(setup.device.profile().name, DS5.name);
}
