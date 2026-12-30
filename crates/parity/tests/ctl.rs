// SPDX-License-Identifier: AGPL-3.0-only
//! vdsctl's requests and modalias parsing against the C++.
use parity::*;
use vds_core::config::Profile;
use vds_core::ctl;

/// xorshift64*
struct Random(u64);

impl Random {
    fn below(&mut self, limit: usize) -> usize {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        (self.0.wrapping_mul(0x2545_f491_4f6c_dd1d) >> 33) as usize % limit
    }
}

fn cpp(args: &[String]) -> String {
    let mut bytes = b"vdsctl\0".to_vec();
    for arg in args {
        bytes.extend(arg.bytes().chain([0]));
    }
    let mut out = [0; 4096];
    let size = unsafe { cpp_ctl(bytes.as_ptr(), bytes.len(), out.as_mut_ptr(), out.len()) };
    String::from_utf8(out[..size].to_vec()).unwrap()
}

#[test]
fn requests() {
    const WORDS: [&str; 26] = [
        "attach", "detach", "list", "list-targets", "trace", "on", "off", "--scope", "--ports",
        "--profile", "ds5", "dse", "", "0", "0,1", "3,2,2", "4", "0,,1", "1 ,2", "all",
        "input,output", "AA:bb:CC:dd:EE:0f", "aa:bb:cc:dd:ee", "aa-bb-cc-dd-ee-ff", "\"q\\", "--x",
    ];
    let mut random = Random(7);
    let mut accepted = 0;
    for _ in 0..200_000 {
        let mut args: Vec<String> =
            (0..random.below(7)).map(|_| WORDS[random.below(WORDS.len())].into()).collect();
        // Mostly well-formed starts, so the options get tried too.
        if random.below(3) > 0 {
            let start: &[&str] = match random.below(3) {
                0 => &["attach", "AA:bb:CC:dd:EE:0f"],
                1 => &["trace", "on"],
                _ => &["detach", "aa:bb:cc:dd:ee:00"],
            };
            args.splice(0..0, start.iter().map(|word| word.to_string()));
        }
        let rust = ctl::request(&args).unwrap_or_else(|error| format!("error: {error}"));
        assert_eq!(rust, cpp(&args), "{args:?}");
        accepted += usize::from(!rust.starts_with("error"));
    }
    assert!(accepted > 5_000, "{accepted}");
    let mut out = [0; 4096];
    let size = unsafe { cpp_ctl_usage(out.as_mut_ptr(), out.len()) };
    assert_eq!(ctl::usage("1.2").as_bytes(), &out[..size]);
}

#[test]
fn modalias() {
    let check = |text: &str| {
        let cpp = unsafe { cpp_modalias(text.as_ptr(), text.len()) };
        let rust = match Profile::from_modalias(text) {
            None => -1,
            Some(Profile::Unspecified) => 0,
            Some(Profile::Ds5) => 1,
            Some(Profile::Dse) => 2,
        };
        assert_eq!(rust, cpp, "{text:?}");
        rust
    };
    assert_eq!(check("usb:v054Cp0CE6d0100"), 1);
    assert_eq!(check("usb:v054Cp0DF2d0100"), 2);
    assert_eq!(check("hid:b0005g0001v0000054Cp00000CE6"), 1);
    const PARTS: [&str; 16] = [
        "usb:", "bluetooth:", "v", "p", "054C", "054c", "0000054C", "0CE6", "0ce6", "0DF2",
        "00000DF2", "d0100", "1", "F", "x", "é",
    ];
    let mut random = Random(9);
    let mut found = 0;
    for _ in 0..500_000 {
        let text: String = (0..random.below(8)).map(|_| PARTS[random.below(PARTS.len())]).collect();
        found += i32::from(check(&text) > 0);
    }
    assert!(found > 50, "{found}");
}
