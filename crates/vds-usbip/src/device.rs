// SPDX-License-Identifier: MIT
//! Serves the virtual controller to a USB/IP host. The session thread reads
//! requests; a second thread sends every reply, so those of one request can
//! never overtake each other.

use crate::model::{FrameSink, Host, IsoPacket, Model, Next, Submit};
use crate::profile::Profile;
use std::io::{self, Read, Write};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Instant;
use vds_core::log::{Level, Logger, Scope};
use vds_protocol::frame::FrameType;

const CMD_SUBMIT: u32 = 1;
const CMD_UNLINK: u32 = 2;
const MAX_TRANSFER: usize = 1024 * 1024;
const MAX_ISO_PACKETS: usize = 1024;

struct State {
    model: Model,
    active: bool,
    stop: bool,
}

pub struct Device {
    state: Mutex<State>,
    wake: Condvar,
    sink: Box<dyn FrameSink>,
    logger: Arc<dyn Logger>,
    label: String,
}

impl Device {
    pub fn new(sink: Box<dyn FrameSink>, logger: Arc<dyn Logger>, label: impl Into<String>) -> Self {
        Self::for_host(Host::Linux, sink, logger, label)
    }

    pub fn for_host(
        host: Host, sink: Box<dyn FrameSink>, logger: Arc<dyn Logger>, label: impl Into<String>,
    ) -> Self {
        let state = State { model: Model::new(Instant::now(), host), active: false, stop: false };
        Self { state: Mutex::new(state), wake: Condvar::new(), sink, logger, label: label.into() }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// False while a session is active.
    pub fn set_profile(&self, profile: &'static Profile) -> bool {
        let mut state = self.lock();
        if !state.active {
            state.model.set_profile(profile);
        }
        !state.active
    }

    pub fn profile(&self) -> &'static Profile {
        self.lock().model.profile()
    }

    /// Forgets the host's state after an unplug.
    pub fn reset(&self) {
        self.lock().model.reset();
    }

    /// A frame from vdsd. Never blocks for long.
    pub fn daemon_frame(&self, kind: FrameType, payload: &[u8]) {
        self.lock().model.daemon_frame(kind, payload, Instant::now());
        self.wake.notify_all();
    }

    /// Ends the session; the caller also shuts the stream down to unblock it.
    pub fn stop_session(&self) {
        self.lock().stop = true;
        self.wake.notify_all();
    }

    /// Serves one session until the stream ends or it is stopped.
    /// `tune_pacer` runs on the reply thread, e.g. to raise its priority.
    pub fn run_session(&self, mut reader: impl Read, writer: impl Write + Send, tune_pacer: fn()) {
        {
            let mut state = self.lock();
            state.active = true;
            state.stop = false;
            state.model.clear_requests();
        }
        self.log("USB/IP session started");
        let reason = std::thread::scope(|scope| {
            scope.spawn(|| {
                tune_pacer();
                self.send_replies(writer);
            });
            let reason = self.read_requests(&mut reader);
            self.stop_session();
            reason
        });
        {
            let mut state = self.lock();
            state.model.clear_requests();
            state.active = false;
        }
        self.log(&format!("USB/IP session ended: {reason}"));
    }

    fn log(&self, text: &str) {
        self.logger.log(Scope::Usb, Level::Info, &format!("{} {text}", self.label));
    }

    fn read_requests(&self, reader: &mut impl Read) -> String {
        loop {
            if self.lock().stop {
                return "stopped".into();
            }
            match read_request(reader) {
                Ok(Request::Submit(submit)) => {
                    self.lock().model.submit(submit, Instant::now(), &*self.sink);
                }
                Ok(Request::Unlink { seqnum, target }) => self.lock().model.unlink(seqnum, target),
                Ok(Request::Invalid(reason)) => return reason,
                Err(_) => return "host closed the connection".into(),
            }
            self.wake.notify_all();
        }
    }

    fn send_replies(&self, mut writer: impl Write) {
        let mut state = self.lock();
        while !state.stop {
            let now = Instant::now();
            state = match state.model.next(now) {
                Next::Idle => self.wake.wait(state).unwrap_or_else(PoisonError::into_inner),
                Next::WaitUntil(due) => {
                    let wait = self.wake.wait_timeout(state, due - now);
                    wait.unwrap_or_else(PoisonError::into_inner).0
                }
                Next::Complete(urb) => {
                    drop(state);
                    let sent = writer.write_all(&urb.complete(&*self.sink));
                    let mut state = self.lock();
                    state.stop |= sent.is_err();
                    state
                }
            };
        }
    }
}

enum Request {
    Submit(Submit),
    Unlink { seqnum: u32, target: u32 },
    Invalid(String),
}

fn read_request(reader: &mut impl Read) -> io::Result<Request> {
    let mut header = [0; 48];
    reader.read_exact(&mut header)?;
    let words = header.as_chunks::<4>().0;
    let word = |index: usize| u32::from_be_bytes(words[index]);
    let (command, seqnum, direction, endpoint) = (word(0), word(1), word(3), word(4));
    if command == CMD_UNLINK {
        return Ok(Request::Unlink { seqnum, target: word(5) });
    }
    if command != CMD_SUBMIT {
        return Ok(Request::Invalid(format!("unexpected USB/IP command {command}")));
    }
    let (length, packets) = (word(6), word(8) as i32);
    if direction > 1
        || endpoint > 15
        || length as usize > MAX_TRANSFER
        || !(-1..=MAX_ISO_PACKETS as i32).contains(&packets)
    {
        return Ok(Request::Invalid(format!("malformed CMD_SUBMIT seqnum={seqnum}")));
    }
    let dir_in = direction == 1;
    let mut data = vec![0; if dir_in { 0 } else { length as usize }];
    reader.read_exact(&mut data)?;
    let mut descriptors = vec![0; packets.max(0) as usize * 16];
    reader.read_exact(&mut descriptors)?;
    let iso = descriptors.as_chunks::<16>().0.iter().map(|bytes| {
        let words = bytes.as_chunks::<4>().0;
        IsoPacket {
            offset: u32::from_be_bytes(words[0]),
            length: u32::from_be_bytes(words[1]),
            ..Default::default()
        }
    });
    Ok(Request::Submit(Submit {
        seqnum,
        dir_in,
        endpoint,
        length,
        packets,
        setup: [words[10], words[11]].concat().try_into().unwrap(),
        iso: iso.collect(),
        data,
    }))
}
