fn main() {
    #[cfg(target_os = "macos")]
    {
        println!("cargo:rerun-if-changed=src/clipboard/pasteboard.m");
        println!("cargo:rerun-if-changed=src/keystore/keychain.m");
        println!("cargo:rustc-link-lib=framework=Security");
        cc::Build::new()
            .file("src/clipboard/pasteboard.m")
            .file("src/keystore/keychain.m")
            .flag("-fobjc-arc")
            .flag("-fblocks")
            .compile("sc_pasteboard");
        println!("cargo:rustc-link-lib=framework=AppKit");
    }
}
