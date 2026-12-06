fn main() {
    println!("cargo:rerun-if-changed=../../assets/app.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("../../assets/app.ico")
            .set("FileDescription", "Plex Media Server Service")
            .set("ProductName", "Plex Media Server Service")
            .set("CompanyName", "cjmurph / Flash")
            .set("LegalCopyright", "Copyright (c) 2014 Chris Murphy, edited by Flash");
        if let Err(e) = res.compile() {
            println!("cargo:warning=Couldn't add the icon and version details: {e}");
        }
    }
}
