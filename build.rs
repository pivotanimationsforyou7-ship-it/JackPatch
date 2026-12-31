//! Embed the Windows icon and file details into jackpatch.exe.

fn main() {
    println!("cargo:rerun-if-changed=icon.ico");
    println!("cargo:rerun-if-changed=icon.png");

    #[cfg(windows)]
    {
        let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let ico = manifest.parent().expect("crate dir").join("icon.ico");
        winresource::WindowsResource::new()
            .set_icon(ico.to_str().expect("icon path"))
            .set("ProductName", "JackPatch")
            .set("FileDescription", "JackPatch - YDKJ game patcher")
            .compile()
            .expect("failed to embed icon.ico into jackpatch.exe");
    }
}
