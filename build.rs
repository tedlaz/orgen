// Embed the app icon in the Windows .exe (shown in Explorer, taskbar pins, shortcuts).
fn main() {
    println!("cargo:rerun-if-changed=assets/icon.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/icon.ico");
        res.compile().expect("embedding the icon needs the Windows SDK resource compiler (rc.exe)");
    }
}
