// SPDX-License-Identifier: MIT
// Copyright (C) 2026 Jihong Min <hurryman2212@gmail.com>
//! Sends one request to the running daemon and prints the reply.

use std::process::ExitCode;
use vds_core::{Result, ctl};
use vdsd::options::SOCKET;

#[cfg(target_os = "linux")]
fn send(request: &str) -> Result<String> {
    vdsd::linux::clients::request(SOCKET.as_ref(), request)
}

#[cfg(windows)]
fn send(request: &str) -> Result<String> {
    vdsd::windows::pipe::request(SOCKET, request)
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if matches!(args.first().map(String::as_str), Some("-h" | "--help")) {
        eprint!("{}", ctl::usage(vdsd::VERSION));
        return ExitCode::SUCCESS;
    }
    match ctl::request(&args).and_then(|request| send(&request)) {
        Ok(reply) => {
            print!("{reply}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("vdsctl: {error}");
            ExitCode::FAILURE
        }
    }
}
