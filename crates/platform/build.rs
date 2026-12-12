fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        println!("cargo:rerun-if-changed=src/window_capture.m");
        println!("cargo:rerun-if-changed=src/recording_audio.m");
        println!("cargo:rustc-link-lib=framework=AVFoundation");
        println!("cargo:rustc-link-lib=framework=CoreMedia");
        cc::Build::new()
            .file("src/recording_audio.m")
            .file("src/window_capture.m")
            .flag("-fobjc-arc")
            .compile("bluesnap_window_capture");
    }
}
