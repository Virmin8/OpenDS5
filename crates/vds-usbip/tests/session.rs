// SPDX-License-Identifier: MIT
//! Whole sessions over a socket, with real threads and time.
#![cfg(unix)]

use std::io::{Read, Write};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use vds_core::log::NoLog;
use vds_protocol::frame::FrameType;
use vds_usbip::device::Device;
use vds_usbip::model::{ECONNRESET, FrameSink};
use vds_usbip::profile::{DS5, X360};

type Frames = Arc<Mutex<Vec<(FrameType, Vec<u8>)>>>;

struct Sink(Frames);

impl FrameSink for Sink {
    fn frame(&self, kind: FrameType, payload: &[u8]) -> bool {
        self.0.lock().unwrap().push((kind, payload.to_vec()));
        true
    }
}

struct Host {
    stream: UnixStream,
    device: Arc<Device>,
    frames: Frames,
    session: Option<std::thread::JoinHandle<()>>,
    seqnum: u32,
}

struct Reply {
    unlink: bool,
    seqnum: u32,
    status: i32,
    data: Vec<u8>,
}

impl Host {
    fn new() -> Self {
        let (stream, theirs) = UnixStream::pair().unwrap();
        stream.set_read_timeout(Some(Duration::from_millis(500))).unwrap();
        let frames = Frames::default();
        let device = Arc::new(Device::new(Box::new(Sink(frames.clone())), Arc::new(NoLog), "test"));
        let serving = device.clone();
        let session = std::thread::spawn(move || serving.run_session(&theirs, &theirs, || ()));
        Self { stream, device, frames, session: Some(session), seqnum: 0 }
    }

    fn send(&mut self, words: [u32; 9], setup: [u8; 8], data: &[u8], packets: &[u32]) -> u32 {
        self.seqnum += 1;
        let mut bytes = Vec::new();
        let [command, rest @ ..] = words;
        for word in [command, self.seqnum].into_iter().chain(rest) {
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
        self.stream.write_all(&bytes).unwrap();
        self.seqnum
    }

    fn control(&mut self, setup: [u8; 8]) -> u32 {
        let dir_in = u32::from(setup[0] >> 7);
        let length = u16::from_le_bytes([setup[6], setup[7]]).into();
        self.send([1, 1, dir_in, 0, 0, length, 0, 0, 0], setup, &[], &[])
    }

    fn input(&mut self) -> u32 {
        self.send([1, 1, 1, 4, 0, 64, 0, 0, 0], [0; 8], &[], &[])
    }

    fn audio(&mut self, pcm: &[u8]) -> u32 {
        let packets = vec![384; pcm.len() / 384];
        self.send([1, 1, 0, 1, 0, pcm.len() as u32, 0, packets.len() as u32, 0], [0; 8], pcm, &packets)
    }

    fn unlink(&mut self, target: u32) -> u32 {
        self.send([2, 1, 0, 0, target, 0, 0, 0, 0], [0; 8], &[], &[])
    }

    /// `dir_in` and iso packet count of the request the reply is for.
    fn reply(&mut self, dir_in: bool, packets: usize) -> Reply {
        let mut header = [0; 48];
        self.stream.read_exact(&mut header).expect("a reply");
        let word = |i: usize| u32::from_be_bytes(header[i * 4..][..4].try_into().unwrap());
        let unlink = word(0) == 4;
        let actual = if unlink || !dir_in { 0 } else { word(6) as usize };
        let mut data = vec![0; actual + if unlink { 0 } else { packets * 16 }];
        self.stream.read_exact(&mut data).unwrap();
        Reply { unlink, seqnum: word(1), status: word(5) as i32, data }
    }

    fn silent(&mut self) -> bool {
        self.stream.set_read_timeout(Some(Duration::from_millis(30))).unwrap();
        let silent = self.stream.read(&mut [0]).is_err();
        self.stream.set_read_timeout(Some(Duration::from_millis(500))).unwrap();
        silent
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        let _ = self.stream.shutdown(Shutdown::Both);
        self.device.stop_session();
        let result = self.session.take().unwrap().join();
        assert!(result.is_ok() || std::thread::panicking());
    }
}

#[test]
fn enumerates() {
    let mut host = Host::new();
    let seqnum = host.control([0x80, 6, 0, 1, 0, 0, 18, 0]);
    let reply = host.reply(true, 0);
    assert_eq!((reply.seqnum, reply.status), (seqnum, 0));
    assert_eq!(reply.data[8..12], [0x4c, 0x05, 0xe6, 0x0c]);
    assert!(!host.device.set_profile(&X360), "no identity change while plugged in");
}

#[test]
fn input_waits_for_the_controller_and_the_interval() {
    let mut host = Host::new();
    let seqnum = host.input();
    assert!(host.silent());
    let start = Instant::now();
    host.device.daemon_frame(FrameType::UsbHidIn, &[7; 64]);
    let reply = host.reply(true, 0);
    assert_eq!((reply.seqnum, reply.data), (seqnum, vec![7; 64]));
    assert!(start.elapsed() >= Duration::from_micros(DS5.hid_in_interval_us));
}

#[test]
fn audio_is_paced_and_control_overtakes_it() {
    let mut host = Host::new();
    let pcm: Vec<u8> = (0..3840).map(|i| i as u8).collect();
    let start = Instant::now();
    let audio = [host.audio(&pcm), host.audio(&pcm), host.audio(&pcm)];
    let control = host.control([0x80, 0, 0, 0, 0, 0, 2, 0]);
    assert_eq!(host.reply(true, 0).seqnum, control);
    assert!(start.elapsed() < Duration::from_millis(9));
    for (index, seqnum) in audio.into_iter().enumerate() {
        let reply = host.reply(false, 10);
        assert_eq!((reply.seqnum, reply.status), (seqnum, 0));
        let due = Duration::from_millis(10 * (index as u64 + 1));
        assert!((due..due + Duration::from_millis(8)).contains(&start.elapsed()), "{index}: {:?}", start.elapsed());
    }
    let frames = host.frames.lock().unwrap();
    assert_eq!(frames.iter().filter(|(kind, data)| *kind == FrameType::UsbAudioOut && *data == pcm).count(), 3);
}

#[test]
fn unlinks() {
    let mut host = Host::new();
    let pending = host.input();
    let unlink = host.unlink(pending);
    let reply = host.reply(false, 0);
    assert!(reply.unlink && reply.seqnum == unlink && reply.status == ECONNRESET);
    host.device.daemon_frame(FrameType::UsbHidIn, &[1; 64]);
    assert!(host.silent(), "a cancelled request must not be answered");
    let done = host.control([0x80, 0, 0, 0, 0, 0, 2, 0]);
    assert_eq!(host.reply(true, 0).seqnum, done);
    host.unlink(done);
    assert_eq!(host.reply(false, 0).status, 0);
}
