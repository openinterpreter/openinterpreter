fn main() {
    let target = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if matches!(target.as_str(), "macos" | "windows") {
        println!("cargo:rerun-if-changed=listener.c");
        cc::Build::new()
            .file("listener.c")
            .compile("local_listener");
        if target == "windows" {
            println!("cargo:rerun-if-changed=cpu.c");
            cc::Build::new().file("cpu.c").compile("local_cpu");
            println!("cargo:rustc-link-lib=iphlpapi");
            println!("cargo:rustc-link-lib=ws2_32");
        }
    }
}
