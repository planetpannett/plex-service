const MANIFEST: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <assemblyIdentity type="win32" name="Flash.PlexMediaServerService.Setup" version="2.0.1.0"/>
  <trustInfo xmlns="urn:schemas-microsoft-com:asm.v3">
    <security>
      <requestedPrivileges>
        <requestedExecutionLevel level="requireAdministrator" uiAccess="false"/>
      </requestedPrivileges>
    </security>
  </trustInfo>
  <compatibility xmlns="urn:schemas-microsoft-com:compatibility.v1">
    <application>
      <supportedOS Id="{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}"/>
    </application>
  </compatibility>
  <application xmlns="urn:schemas-microsoft-com:asm.v3">
    <windowsSettings>
      <dpiAware xmlns="http://schemas.microsoft.com/SMI/2005/WindowsSettings">true/pm</dpiAware>
      <dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">PerMonitorV2</dpiAwareness>
    </windowsSettings>
  </application>
  <dependency>
    <dependentAssembly>
      <assemblyIdentity type="win32" name="Microsoft.Windows.Common-Controls" version="6.0.0.0"
        processorArchitecture="*" publicKeyToken="6595b64144ccf1df" language="*"/>
    </dependentAssembly>
  </dependency>
</assembly>
"#;

fn main() {
    // The .msi is built first (build.ps1 does this) and packed inside Setup.exe.
    println!("cargo:rerun-if-env-changed=PMS_MSI_PATH");
    match std::env::var("PMS_MSI_PATH") {
        Ok(path) if std::path::Path::new(&path).is_file() => {
            println!("cargo:rerun-if-changed={path}");
        }
        _ => panic!(
            "PMS_MSI_PATH isn't set to the built .msi. Build everything with build.ps1, which builds the .msi first."
        ),
    }

    slint_build::compile_with_config(
        "ui/setup.slint",
        slint_build::CompilerConfiguration::new().with_style("fluent".into()),
    )
    .expect("Setup UI didn't compile");

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("../../assets/app.ico")
            .set_manifest(MANIFEST)
            .set("FileDescription", "Plex Media Server Service Setup")
            .set("ProductName", "Plex Media Server Service")
            .set("CompanyName", "cjmurph / Flash")
            .set("LegalCopyright", "Copyright (c) 2014 Chris Murphy, edited by Flash");
        if let Err(e) = res.compile() {
            panic!("Couldn't add the Setup manifest (needed to run as administrator): {e}");
        }
    }
}
