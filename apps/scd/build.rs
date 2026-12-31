fn main() {
    #[cfg(target_os = "macos")]
    {
        println!("cargo:rerun-if-changed=src/clipboard/pasteboard.m");
        cc::Build::new()
            .file("src/clipboard/pasteboard.m")
            .flag("-fobjc-arc")
            .flag("-fblocks")
            .compile("sc_pasteboard");
        println!("cargo:rustc-link-lib=framework=AppKit");
    }
}
