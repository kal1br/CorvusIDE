//! Embed the application icon into the Windows executable.
//!
//! GPUI's Windows backend loads icon resource `1` from the module for the
//! window class, so this also becomes the title-bar/taskbar icon.

fn main() {
    println!("cargo:rerun-if-env-changed=CORVUS_TOOLS_MANIFEST");
    let manifest = match std::env::var("CORVUS_TOOLS_MANIFEST") {
        Ok(path) => {
            println!("cargo:rerun-if-changed={path}");
            std::fs::read_to_string(path).expect("portable tool manifest")
        }
        Err(_) => "[]".into(),
    };
    println!("cargo:rustc-env=CORVUS_BUNDLE={manifest}");
    println!("cargo:rerun-if-changed=resources/windows/app.rc");
    println!("cargo:rerun-if-changed=resources/windows/app.ico");

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    embed_resource::compile(
        "resources/windows/app.rc",
        embed_resource::ParamsIncludeDirs(["resources/windows"]),
    )
    // The icon is part of the app's identity; fail loudly instead of silently
    // shipping an exe without it when the resource compiler is missing.
    .manifest_required()
    .expect("failed to embed the Windows icon resource");
}
