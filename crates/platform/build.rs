fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        println!("cargo:rerun-if-changed=src/window_capture.m");
        println!("cargo:rerun-if-changed=src/recording_audio.m");
        println!("cargo:rerun-if-changed=src/recording_video.m");
        println!("cargo:rerun-if-changed=src/recording_shortcuts.m");
        println!("cargo:rerun-if-changed=src/recording_zoom.m");
        println!("cargo:rustc-link-lib=framework=AVFoundation");
        println!("cargo:rustc-link-lib=framework=Carbon");
        println!("cargo:rustc-link-lib=framework=CoreFoundation");
        println!("cargo:rustc-link-lib=framework=CoreMedia");
        println!("cargo:rustc-link-lib=framework=CoreVideo");
        println!("cargo:rustc-link-lib=framework=Accelerate");
        println!("cargo:rustc-link-lib=framework=Metal");
        cc::Build::new()
            .file("src/recording_audio.m")
            .file("src/recording_video.m")
            .file("src/recording_shortcuts.m")
            .file("src/recording_zoom.m")
            .file("src/window_capture.m")
            .flag("-fobjc-arc")
            .compile("bluesnap_window_capture");
    }
}
