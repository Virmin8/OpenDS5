use std::path::PathBuf;

fn main() {
    // The original vds source tree: ../OpenDS5/vds beside this repository.
    let vds = std::env::var_os("VDS_CPP_DIR").map(PathBuf::from).unwrap_or_else(|| {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../OpenDS5/vds")
    });
    assert!(
        vds.join("src/vds_protocol.cc").exists(),
        "no vds C++ source at {}; set VDS_CPP_DIR", vds.display()
    );
    println!("cargo:rerun-if-env-changed=VDS_CPP_DIR");
    println!("cargo:rerun-if-changed=src");
    println!("cargo:rerun-if-changed={}", vds.join("src").display());
    println!("cargo:rerun-if-changed={}", vds.join("include").display());
    let mut build = cc::Build::new();
    build.warnings(false);
    build.cpp(true).std("c++20").opt_level(2);
    build.include(vds.join("include")).include(vds.join("src"));
    build.flag("-include").flag("src/fake_clock.hh");
    for source in [
        "vds_protocol.cc", "vds_persona.cc", "jsonl.cc", "vds_common.cc", "vds_config.cc",
        "vds_log.cc", "vds_companion.cc", "vdsd_common.cc", "vds_bridge.cc", "usbip/vds_usbip_device.cc", "platform/linux/vds_fs.cc", "vdsctl_common.cc",
    ] {
        build.file(vds.join("src").join(source));
    }
    build.file("src/shim.cc").file("src/shim_core.cc").file("src/shim_bridge.cc").file("src/shim_usbip.cc").file("src/shim_ctl.cc").compile("vds_cpp");
    println!("cargo:rustc-link-lib=opus");
}
