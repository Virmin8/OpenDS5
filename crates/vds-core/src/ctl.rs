// SPDX-License-Identifier: MIT
// Copyright (C) 2026 Jihong Min <hurryman2212@gmail.com>
//! vdsctl's command line, turned into control requests.

use crate::config::{ControllerConfig, Profile, normalize_address, parse_ports};
use crate::jsonl::Object;
use crate::{Result, err};

pub fn usage(version: &str) -> String {
    format!(
        "vdsctl ({version}): vDS management utility - Copyright (C) 2026 Jihong Min
usage:
  vdsctl attach <address> [--ports 0[,1...]|\"\"] [--profile ds5|dse|\"\"]
  vdsctl detach <address>
  vdsctl list
  vdsctl list-targets
  vdsctl trace on|off [--scope <scope>[,<scope>...]]

trace scopes:
  all, input, input-audio, input-control, output
"
    )
}

/// The request line for `args` (without the program name).
pub fn request(args: &[String]) -> Result<String> {
    let Some((command, rest)) = args.split_first() else {
        return err("command is required");
    };
    let only = |count: usize| {
        if rest.len() == count { Ok(()) } else { err("unexpected argument") }
    };
    match command.as_str() {
        "attach" => attach(rest),
        "detach" => {
            only(1)?;
            Ok(Object::default()
                .string("command", "detach")
                .string("address", &normalize_address(&rest[0])?)
                .line())
        }
        "list" | "list-targets" => {
            only(0)?;
            Ok(Object::default().string("command", command).line())
        }
        "trace" => trace(rest),
        _ => err(format!("unknown command: {command}")),
    }
}

fn attach(args: &[String]) -> Result<String> {
    let Some((address, options)) = args.split_first() else {
        return err("attach requires an address");
    };
    let mut config =
        ControllerConfig { address: normalize_address(address)?, ..Default::default() };
    let mut options = options.iter().peekable();
    while let Some(option) = options.next() {
        // An option without a value clears the setting.
        let mut value = || options.next_if(|next| !next.starts_with("--")).map_or("", |v| v);
        match option.as_str() {
            "--profile" => config.profile = Profile::parse(value())?,
            "--ports" => config.ports = parse_ports(value())?,
            _ => return err(format!("unknown attach option: {option}")),
        }
    }
    Ok(Object::default()
        .string("command", "attach")
        .string("address", &config.address)
        .string("profile", config.profile.name())
        .array("ports", &config.ports)
        .line())
}

fn trace(args: &[String]) -> Result<String> {
    let (mode, scope) = match args {
        [mode] => (mode, "all"),
        [mode, option, scope] if option == "--scope" => (mode, scope.as_str()),
        [_, _, _] => return err("trace option must be --scope"),
        _ => return err("trace requires on or off with optional --scope"),
    };
    if mode != "on" && mode != "off" {
        return err("trace requires on or off");
    }
    Ok(Object::default()
        .string("command", "trace")
        .string("mode", mode)
        .string("scope", scope)
        .line())
}
