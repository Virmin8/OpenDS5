// SPDX-License-Identifier: AGPL-3.0-only
//! The virtual USB device against the C++: same USB/IP requests and daemon
//! frames in, same frames, replies and reply times out.
use parity::*;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use vds_protocol::frame::FrameType;
use vds_usbip::model::*;
use vds_usbip::profile::{DS4, DS5, DSE, X360};

#[derive(Default)]
struct Out(Mutex<Vec<u8>>);

impl Out {
    fn put(&self, tag: u8, bytes: &[u8]) {
        let mut out = self.0.lock().unwrap();
        out.push(tag);
        out.extend((bytes.len() as u32).to_le_bytes());
        out.extend(bytes);
    }
}

impl FrameSink for Out {
    fn frame(&self, kind: FrameType, payload: &[u8]) -> bool {
        self.put(kind as u8, payload);
        true
    }
}

fn wire(request: &Submit) -> Vec<u8> {
    let mut bytes = Vec::new();
    for value in [1, request.seqnum, 0x10001, request.dir_in.into(), request.endpoint, 0, request.length, 0,
        request.packets as u32, 0] {
        bytes.extend(value.to_be_bytes());
    }
    bytes.extend(request.setup);
    bytes.extend(&request.data);
    for packet in &request.iso {
        for value in [packet.offset, packet.length, 0, 0] {
            bytes.extend(value.to_be_bytes());
        }
    }
    bytes
}

fn control(rng: &mut Rng) -> Submit {
    let length = rng.pick(&[0, 1, 2, 8, 18, 64, 65, 255, 0xffff]) as u16;
    let mut setup: [u8; 8] = rng.bytes();
    let (interface, alt) = (rng.below(5) as u8, rng.pick(&[0, 1, 1, 2]));
    let unit = rng.pick(&[2, 5, 2, 5, 3]);
    let id = rng.pick(&[0x05, 0x09, 0x20, 0x81, 0x02, 0x12]);
    match rng.below(12) {
        0 | 1 => setup[..5].copy_from_slice(&[0x80, 6, rng.below(4) as u8, rng.pick(&[1, 2, 3, 6, 0x21, 0x22, 9]), interface]),
        2 | 3 => setup[..5].copy_from_slice(&[0x01, 0x0b, alt, 0, interface]),
        4 => setup[..5].copy_from_slice(&[0x81, 0x0a, 0, 0, interface]),
        5 => setup[..5].copy_from_slice(&[0, rng.pick(&[9, 8, 5, 0, 1, 3, 7]), alt, 0, 0]),
        6 | 7 => setup[..5].copy_from_slice(&[0xa1, 1, id, rng.pick(&[3, 3, 1]), rng.pick(&[3, 3, 0])]),
        8 => setup[..5].copy_from_slice(&[0x21, 9, id, rng.pick(&[3, 3, 2]), rng.pick(&[3, 3, 0])]),
        9 => setup[..6].copy_from_slice(&[0xa1, rng.pick(&[0x81, 0x82, 0x83, 0x84, 0x85]), 0, rng.pick(&[1, 2, 3]), rng.pick(&[0, 0, 0, 1]), unit]),
        10 => setup[..6].copy_from_slice(&[0x21, 1, 0, rng.pick(&[1, 2, 3]), rng.pick(&[0, 0, 0, 1]), unit]),
        _ => setup[..5].copy_from_slice(&[rng.pick(&[0x21, 0xa1, 0xc0, 0x22]), rng.below(12) as u8, rng.byte(), rng.byte(), interface]),
    }
    setup[6..].copy_from_slice(&length.to_le_bytes());
    let dir_in = if rng.below(30) == 0 { rng.flag() } else { setup[0] & 0x80 != 0 };
    let size = if dir_in { rng.pick(&[length.into(), 255, 4]) } else { rng.pick(&[0, 1, 2, 47, 64, 65]) };
    Submit {
        dir_in,
        length: size,
        setup,
        data: if dir_in { vec![] } else { (0..size).map(|_| rng.byte()).collect() },
        packets: rng.pick(&[0, 0, 0, -1]),
        ..Default::default()
    }
}

fn audio(rng: &mut Rng, dir_in: bool) -> Submit {
    let count = rng.pick(&[1, 2, 8, 10, 32]);
    let mut offset = 0;
    let iso: Vec<_> = (0..count)
        .map(|_| {
            let length = rng.pick(&[0, 192, 200, 384, 384, 384, 392, 5000]);
            offset += rng.pick(&[0, 0, 0, 0, 0, 0, 0, 8]);
            let packet = IsoPacket { offset, length, ..Default::default() };
            offset += length;
            packet
        })
        .collect();
    // Sometimes too short for the last packets.
    let length = if rng.below(6) == 0 { offset * 2 / 3 } else { offset };
    Submit {
        dir_in,
        endpoint: if dir_in { 2 } else { 1 },
        length,
        packets: count,
        data: if dir_in { vec![] } else { (0..length).map(|_| rng.byte()).collect() },
        iso,
        ..Default::default()
    }
}

#[test]
fn usb_device() {
    let mut replies = 0;
    for seed in 1..=120 {
        let mut rng = Rng(seed * 104729);
        let index = rng.pick(&[0usize, 0, 1, 2, 3]);
        let base = Instant::now();
        let mut ns = 0i64;
        unsafe { cpp_set_time(0) };
        let cpp = unsafe { cpp_usb_new(index as u32) };
        let mut rust = Model::new(base, vds_usbip::model::Host::Linux);
        rust.set_profile([&DS5, &DSE, &DS4, &X360][index]);
        let out = Out::default();
        let mut buffer = vec![0u8; 1 << 21];
        for seqnum in 1..4000u32 {
            ns += rng.pick(&[0, 0, 100_000, 900_000, 4_000_000]);
            unsafe { cpp_set_time(ns) };
            let now = base + Duration::from_nanos(ns as u64);
            let mut request = match rng.below(20) {
                0..=4 => Some(control(&mut rng)),
                5..=7 => Some(audio(&mut rng, false)),
                8 | 9 => Some(audio(&mut rng, true)),
                10 | 11 => Some(Submit {
                    dir_in: true, endpoint: rng.pick(&[4, 4, 1, 9]), length: rng.pick(&[64, 64, 32, 10, 0]),
                    packets: rng.pick(&[0, -1]), ..Default::default()
                }),
                12 | 13 => {
                    let size = rng.pick(&[48, 64, 65, 0, 3]);
                    Some(Submit {
                        endpoint: rng.pick(&[3, 3, 1, 9]), length: size,
                        data: (0..size).map(|_| rng.byte()).collect(), ..Default::default()
                    })
                }
                14 => {
                    let target = seqnum - rng.below(seqnum.min(12).into()) as u32;
                    let mut bytes = [0; 48];
                    bytes[3] = 2;
                    bytes[4..8].copy_from_slice(&seqnum.to_be_bytes());
                    bytes[20..24].copy_from_slice(&target.to_be_bytes());
                    unsafe { cpp_usb_request(cpp, bytes.as_ptr(), bytes.len()) };
                    rust.unlink(seqnum, target);
                    None
                }
                15..=18 => {
                    let kind = rng.pick(&[FrameType::UsbHidIn, FrameType::UsbHidIn, FrameType::UsbFeatureReply,
                        FrameType::UsbAudioIn, FrameType::UsbAudioIn, FrameType::UsbHidOut]);
                    let size = match kind {
                        FrameType::UsbAudioIn => rng.pick(&[0, 1920, 1920, 4096, 333]),
                        _ => rng.pick(&[64, 64, 64, 20, 41, 0, 65]),
                    };
                    let mut payload: Vec<u8> = (0..size).map(|_| rng.byte()).collect();
                    if let (FrameType::UsbFeatureReply, Some(id)) = (kind, payload.first_mut()) {
                        *id = rng.pick(&[0x05, 0x09, 0x20, 0x81, 0x02, 0x12]);
                    }
                    unsafe { cpp_usb_frame(cpp, kind as u16, payload.as_ptr(), payload.len()) };
                    rust.daemon_frame(kind, &payload, now);
                    None
                }
                _ => {
                    if rng.below(40) == 0 {
                        unsafe { cpp_usb_reset(cpp) };
                        rust.reset();
                    }
                    None
                }
            };
            if let Some(request) = &mut request {
                request.seqnum = seqnum;
                let bytes = wire(request);
                unsafe { cpp_usb_request(cpp, bytes.as_ptr(), bytes.len()) };
                rust.submit(request.clone(), now, &out);
            }
            loop {
                let expected = unsafe { cpp_usb_next(cpp) };
                let step = match rust.next(now) {
                    Next::Idle => -1,
                    Next::WaitUntil(due) => (due - now).as_nanos() as i64,
                    Next::Complete(urb) => {
                        out.put(255, &urb.complete(&out));
                        replies += 1;
                        0
                    }
                };
                assert_eq!(step, expected, "seed {seed}, step {seqnum}, {request:?}");
                let size = unsafe { cpp_usb_take(cpp, buffer.as_mut_ptr(), buffer.len()) };
                let ours = std::mem::take(&mut *out.0.lock().unwrap());
                assert!(ours == buffer[..size],
                    "seed {seed}, step {seqnum}, {request:?}\nrust {:02x?}\ncpp  {:02x?}",
                    &ours[..ours.len().min(200)], &buffer[..size.min(200)]);
                if step != 0 {
                    break;
                }
            }
        }
        unsafe { cpp_usb_free(cpp) };
    }
    assert!(replies > 100_000, "{replies}");
    println!("{replies} replies");
}
