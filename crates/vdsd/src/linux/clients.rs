// SPDX-License-Identifier: MIT
// Copyright (C) 2026 Jihong Min <hurryman2212@gmail.com>
//! The control socket. Clients never block: one that connects and writes
//! later must not stall audio, haptics or input.

use super::not_ready;
use std::ffi::CStr;
use std::fs::{self, Permissions};
use std::io::{self, Read, Write};
use std::os::fd::{AsFd, BorrowedFd};
use std::os::unix::fs::{PermissionsExt, chown};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use vds_core::log::{Level, Logger, Scope};
use vds_core::{Error, Result};

const TIMEOUT: Duration = Duration::from_secs(1);
const MAX_CLIENTS: usize = 16;
const MAX_REQUEST: usize = 8192;
/// Its members may use the socket.
const GROUP: &CStr = c"vds";

struct Client {
    id: u32,
    stream: UnixStream,
    request: Vec<u8>,
    /// Set once the request is complete.
    reply: Option<Vec<u8>>,
    sent: usize,
    deadline: Instant,
}

/// What became of a client after a read or write.
enum Progress {
    Waiting,
    /// The request is complete.
    Ready,
    Finished,
}

impl Client {
    /// Reads up to a newline, the end or the size limit.
    fn read(&mut self) -> Progress {
        let mut buffer = [0; 512];
        while !self.request.contains(&b'\n') && self.request.len() < MAX_REQUEST {
            match self.stream.read(&mut buffer) {
                Ok(0) if self.request.is_empty() => return Progress::Finished,
                Ok(0) => break,
                Ok(size) => self.request.extend(&buffer[..size]),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Progress::Waiting,
                Err(_) => return Progress::Finished,
            }
        }
        Progress::Ready
    }

    fn write(&mut self) -> Progress {
        let reply = self.reply.as_deref().unwrap_or_default();
        while self.sent < reply.len() {
            match self.stream.write(&reply[self.sent..]) {
                Ok(size) => self.sent += size,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Progress::Waiting,
                Err(_) => break,
            }
        }
        Progress::Finished
    }
}

pub struct ControlSocket {
    path: PathBuf,
    listener: UnixListener,
    clients: Vec<Client>,
    next_id: u32,
}

/// The group's ID, when it exists.
fn group_id() -> Option<u32> {
    // SAFETY: a valid C string; the entry is read before any other call that
    // could overwrite it.
    unsafe { libc::getgrnam(GROUP.as_ptr()).as_ref().map(|group| group.gr_gid) }
}

impl ControlSocket {
    pub fn open(path: &Path) -> Result<Self> {
        let fail = |error| Error(format!("failed to open control socket {}: {error}", path.display()));
        let _ = fs::remove_file(path);
        let listener = UnixListener::bind(path).map_err(fail)?;
        listener.set_nonblocking(true).map_err(fail)?;
        // Lets the app and vdsctl in without root.
        if let Some(group) = group_id() {
            let _ = chown(path, Some(0), Some(group));
        }
        let _ = fs::set_permissions(path, Permissions::from_mode(0o660));
        Ok(Self { path: path.into(), listener, clients: Vec::new(), next_id: 0 })
    }

    pub fn fd(&self) -> BorrowedFd<'_> {
        self.listener.as_fd()
    }

    /// Every client: its ID, descriptor and the poll events it waits for.
    pub fn waiting(&self) -> impl Iterator<Item = (u32, BorrowedFd<'_>, libc::c_short)> {
        self.clients.iter().map(|client| {
            let events = if client.reply.is_some() { libc::POLLOUT } else { libc::POLLIN };
            (client.id, client.stream.as_fd(), events)
        })
    }

    pub fn accept(&mut self, logger: &dyn Logger) -> Result<()> {
        let stream = match self.listener.accept() {
            Ok((stream, _)) => stream,
            Err(error) if not_ready(&error) || error.kind() == io::ErrorKind::ConnectionAborted => {
                return Ok(());
            }
            Err(error) => return Err(Error(format!("accept control client failed: {error}"))),
        };
        if self.clients.len() >= MAX_CLIENTS {
            logger.log(Scope::Control, Level::Warn,
                "too many pending control clients; dropping new connection");
            return Ok(());
        }
        if stream.set_nonblocking(true).is_ok() {
            self.clients.push(Client {
                id: self.next_id,
                stream,
                request: Vec::new(),
                reply: None,
                sent: 0,
                deadline: Instant::now() + TIMEOUT,
            });
            self.next_id = self.next_id.wrapping_add(1);
        }
        Ok(())
    }

    /// Serves a client that is ready; `answer` turns a request into a reply.
    pub fn serve(&mut self, id: u32, answer: impl FnOnce(&str) -> String) {
        let Some(index) = self.clients.iter().position(|client| client.id == id) else { return };
        let client = &mut self.clients[index];
        let mut progress = match client.reply {
            None => client.read(),
            Some(_) => client.write(),
        };
        if let Progress::Ready = progress {
            let request = String::from_utf8_lossy(&client.request);
            client.reply = Some(answer(request.trim_end_matches(['\n', '\r', ' ', '\t'])).into());
            client.deadline = Instant::now() + TIMEOUT;
            progress = client.write();
        }
        if let Progress::Finished = progress {
            self.clients.remove(index);
        }
    }

    /// Drops clients that take too long.
    pub fn expire(&mut self, logger: &dyn Logger) {
        let now = Instant::now();
        for client in self.clients.extract_if(.., |client| now >= client.deadline) {
            logger.log(Scope::Control, Level::Warn, match client.reply {
                Some(_) => "control client stopped reading the reply",
                None => "control client sent no request in time",
            });
        }
    }

    pub fn next_deadline(&self) -> Option<Instant> {
        self.clients.iter().map(|client| client.deadline).min()
    }
}

impl Drop for ControlSocket {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// vdsctl's side: sends one request and returns the reply.
pub fn request(socket: &Path, request: &str) -> Result<String> {
    let mut stream = UnixStream::connect(socket)
        .map_err(|error| Error(format!("failed to connect {}: {error}", socket.display())))?;
    let mut exchange = || {
        stream.write_all(request.as_bytes())?;
        let _ = stream.shutdown(std::net::Shutdown::Write);
        let mut reply = Vec::new();
        stream.read_to_end(&mut reply)?;
        Ok(String::from_utf8_lossy(&reply).into_owned())
    };
    exchange().map_err(|error: io::Error| Error(format!("daemon request failed: {error}")))
}
