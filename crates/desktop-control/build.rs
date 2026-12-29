//! Build script for `cypher-desktop-control`.
//!
//! On non-macOS targets this script exits immediately with zero C/Obj-C work.
//! On macOS it compiles `macos/bridge.m` with ARC and deployment target 12.0,
//! weak-linking `ScreenCaptureKit` so `packaging/macos/Info.plist` stays at
//! `LSMinimumSystemVersion = 12.0` while runtime calls are gated by
//! `@available(macOS 14.0, *)`.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos") {
        return;
    }

    #[cfg(target_os = "macos")]
    compile_macos_bridge();
}

#[cfg(target_os = "macos")]
fn compile_macos_bridge() {
    println!("cargo:rerun-if-changed=macos/bridge.h");
    println!("cargo:rerun-if-changed=macos/bridge.m");
    println!("cargo:rerun-if-changed=macos/system.inc");
    println!("cargo:rerun-if-changed=macos/surface.inc");

    cc::Build::new()
        .file("macos/bridge.m")
        .include("macos")
        .flag("-fobjc-arc")
        .flag("-mmacosx-version-min=12.0")
        .flag("-Wall")
        .flag("-Wextra")
        .flag("-Wno-unused-parameter")
        .flag("-Werror")
        .compile("cypher_desktop_control_macos");

    for framework in [
        "AppKit",
        "ApplicationServices",
        "CoreFoundation",
        "CoreGraphics",
        "CoreMedia",
        "CoreVideo",
        "Foundation",
        "ImageIO",
        "QuartzCore",
        "Security",
    ] {
        println!("cargo:rustc-link-lib=framework={framework}");
    }

    // Weak-link ScreenCaptureKit (introduced in macOS 12.3, SCScreenshotManager in 14.0)
    // so binaries targeting macOS 12.0 launch cleanly on older macOS versions.
    // Emitting `framework=ScreenCaptureKit` propagates to downstream crates (where ld
    // auto-weak-links under deployment target <= 12.0 because bridge.o marks ScreenCaptureKit
    // class refs weak external), while `-weak_framework` guarantees weak linking even when
    // local tests link with a newer MACOSX_DEPLOYMENT_TARGET.
    println!("cargo:rustc-link-lib=framework=ScreenCaptureKit");
    println!("cargo:rustc-link-arg=-Wl,-weak_framework,ScreenCaptureKit");
}
