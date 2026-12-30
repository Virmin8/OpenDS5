// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (C) 2026 Jihong Min <hurryman2212@gmail.com>

use std::process::ExitCode;
use vds_core::Result;
use vdsd::options::{self, Options};

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("vdsd: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<()> {
    let options = Options::parse(std::env::args().skip(1))?;
    if options.help {
        eprint!("{}", options::usage(vdsd::VERSION));
        return Ok(());
    }
    platform::run(options)
}

#[cfg(windows)]
use vdsd::windows::service as platform;

#[cfg(target_os = "linux")]
mod platform {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
    use vds_core::Error;
    use vds_core::log::{FileLogger, Level, Logger, Scope};
    use vds_usbip::vhci;
    use vdsd::linux::daemon::{Daemon, Signals};
    use vdsd::linux::system::Linux;

    static SIGNALS: Signals =
        Signals { stop: AtomicBool::new(false), reopen_log: AtomicBool::new(false) };

    extern "C" fn on_signal(signal: libc::c_int) {
        let flag = if signal == libc::SIGHUP { &SIGNALS.reopen_log } else { &SIGNALS.stop };
        flag.store(true, Relaxed);
    }

    /// Without SA_RESTART, so that a signal ends the wait in the main loop.
    fn install_handler(signal: libc::c_int) -> Result<()> {
        // SAFETY: a zeroed sigaction is valid, and the handler only stores
        // to an atomic.
        let result = unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = on_signal as extern "C" fn(libc::c_int) as libc::sighandler_t;
            libc::sigaction(signal, &action, std::ptr::null_mut())
        };
        if result == 0 {
            return Ok(());
        }
        Err(Error(format!("sigaction failed: {}", std::io::Error::last_os_error())))
    }

    pub fn run(options: Options) -> Result<()> {
        for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
            install_handler(signal)?;
        }
        let logger = Arc::new(FileLogger::open(&options.log_path)?);
        vhci::available().inspect_err(|error| {
            logger.log(Scope::Port, Level::Error,
                &format!("virtual port provider unavailable detail={error}"));
        })?;
        let system = Linux { bluetooth_override_script: options.bluetooth_override_script.clone() };
        Daemon::new(system, options, logger)?.run(&SIGNALS)
    }
}
