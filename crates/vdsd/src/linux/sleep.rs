// SPDX-License-Identifier: MIT
//! systemd-logind's sleep signal, for "PC Sleep Disconnect". While the delay
//! inhibitor is held, logind waits for its release before suspending, so the
//! controller can be turned off first.

use dbus::arg::OwnedFd;
use dbus::channel::{BusType, Channel};
use dbus::{Error as DbusError, Message};
use std::os::fd::BorrowedFd;
use std::time::Duration;
use vds_core::{Error, Result};

const MANAGER: &str = "org.freedesktop.login1.Manager";
const TIMEOUT: Duration = Duration::from_secs(2);

pub struct SleepWatcher {
    bus: Channel,
    inhibitor: Option<OwnedFd>,
}

fn fail(what: &str) -> impl Fn(DbusError) -> Error {
    move |error| Error(format!("{what}: {}", error.message().unwrap_or("unknown")))
}

impl SleepWatcher {
    pub fn new() -> Result<Self> {
        let mut bus = Channel::get_private(BusType::System).map_err(fail("system bus"))?;
        bus.set_watch_enabled(true);
        let rule = "type='signal',sender='org.freedesktop.login1',\
                    path='/org/freedesktop/login1',\
                    interface='org.freedesktop.login1.Manager',member='PrepareForSleep'";
        let daemon = "org.freedesktop.DBus";
        let call = Message::new_method_call(daemon, "/org/freedesktop/DBus", daemon, "AddMatch")
            .map_err(Error)?
            .append1(rule);
        bus.send_with_reply_and_block(call, TIMEOUT).map_err(fail("PrepareForSleep match"))?;
        Ok(Self { bus, inhibitor: None })
    }

    /// Readable when [`Self::events`] may have something.
    pub fn fd(&self) -> BorrowedFd<'_> {
        // SAFETY: the connection keeps its socket open as long as `self`.
        unsafe { BorrowedFd::borrow_raw(self.bus.watch().fd) }
    }

    /// The signals since the last call (true: about to sleep, false:
    /// resumed). An error means the bus is gone.
    pub fn events(&mut self) -> Result<Vec<bool>> {
        self.bus
            .read_write(Some(Duration::ZERO))
            .map_err(|()| Error("system bus connection closed".into()))?;
        let mut events = Vec::new();
        while let Some(message) = self.bus.pop_message() {
            if message.interface().as_deref() == Some(MANAGER)
                && message.member().as_deref() == Some("PrepareForSleep")
            {
                events.extend(message.get1::<bool>());
            }
        }
        Ok(events)
    }

    /// Takes or releases the sleep delay.
    pub fn hold(&mut self, hold: bool) -> Result<()> {
        if !hold {
            self.inhibitor = None;
        } else if self.inhibitor.is_none() {
            let why = "Turn the DualSense off before the PC sleeps";
            let call = Message::new_method_call(
                "org.freedesktop.login1", "/org/freedesktop/login1", MANAGER, "Inhibit",
            )
            .map_err(Error)?
            .append3("sleep", "vdsd", why)
            .append1("delay");
            let reply = self
                .bus
                .send_with_reply_and_block(call, TIMEOUT)
                .map_err(fail("logind Inhibit"))?;
            self.inhibitor = Some(
                reply.read1().map_err(|error| Error(format!("logind Inhibit reply: {error}")))?,
            );
        }
        Ok(())
    }

    pub fn held(&self) -> bool {
        self.inhibitor.is_some()
    }
}
