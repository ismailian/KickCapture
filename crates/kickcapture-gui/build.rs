fn main() {
    println!("cargo:rerun-if-changed=../../assets/icons/icon.ico");
    // `cfg(windows)` is the *host*; only embed when building for Windows.
    #[cfg(windows)]
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("../../assets/icons/icon.ico");
        res.set("ProductName", "KickCapture");
        res.set("FileDescription", "KickCapture - record, watch, clip and publish Kick livestreams");
        if let Err(e) = res.compile() {
            println!("cargo:warning=could not embed Windows resources: {e}");
        }
    }
}
