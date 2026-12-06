fn main() {
    slint_build::compile_with_config(
        "ui/app.slint",
        slint_build::CompilerConfiguration::new().with_style("fluent".into()),
    )
    .expect("Slint UI didn't compile");

    println!("cargo:rerun-if-changed=../../assets");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        // 1 = app icon, 2 = tray icon while Plex runs, 3 = tray icon otherwise.
        res.set_icon("../../assets/app.ico")
            .set_icon_with_id("../../assets/running.ico", "2")
            .set_icon_with_id("../../assets/stopped.ico", "3")
            .set("FileDescription", "Plex Media Server Service tray")
            .set("ProductName", "Plex Media Server Service")
            .set("CompanyName", "cjmurph / Flash")
            .set("LegalCopyright", "Copyright (c) 2014 Chris Murphy, edited by Flash");
        if let Err(e) = res.compile() {
            println!("cargo:warning=Couldn't add the icons and version details: {e}");
        }
    }
}
