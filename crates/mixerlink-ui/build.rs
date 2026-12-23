//! Puts the icon and version details into the .exe, so Explorer and the taskbar show them.

use std::path::Path;

fn main() -> std::io::Result<()> {
    if std::env::var_os("CARGO_CFG_WINDOWS").is_none() {
        return Ok(());
    }
    let icon = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/mixerlink.ico");
    println!("cargo:rerun-if-changed={}", icon.display());
    println!("cargo:rerun-if-changed=build.rs");
    winresource::WindowsResource::new()
        .set_icon(&icon.to_string_lossy())
        .set("ProductName", "MixerLink")
        .set("FileDescription", "MixerLink")
        .compile()
}
