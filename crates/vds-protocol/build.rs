fn main() {
    // Linux uses the system's libopus, Windows the one built by opusic-sys.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        println!("cargo:rustc-link-lib=opus");
    }
}
