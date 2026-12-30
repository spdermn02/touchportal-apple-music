//! Embeds the icon, version information and application manifest in the
//! executable, so Windows shows a publisher, description and version for it.

const MANIFEST: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <assemblyIdentity type="win32" name="spdermn02.AppleMusicTP" version="@VERSION@.0" processorArchitecture="amd64"/>
  <description>Apple Music for Touch Portal</description>
  <trustInfo xmlns="urn:schemas-microsoft-com:asm.v3">
    <security>
      <requestedPrivileges>
        <requestedExecutionLevel level="asInvoker" uiAccess="false"/>
      </requestedPrivileges>
    </security>
  </trustInfo>
  <compatibility xmlns="urn:schemas-microsoft-com:compatibility.v1">
    <application>
      <supportedOS Id="{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}"/>
    </application>
  </compatibility>
</assembly>
"#;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=assets/AppleMusicTP.ico");

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let version = env!("CARGO_PKG_VERSION");
    let mut res = winresource::WindowsResource::new();
    res.set_icon("assets/AppleMusicTP.ico")
        .set_manifest(&MANIFEST.replace("@VERSION@", version))
        .set("ProductName", "Apple Music for Touch Portal")
        .set("FileDescription", "Apple Music for Touch Portal plugin")
        .set("CompanyName", "Jameson Allen")
        .set("LegalCopyright", "Copyright (c) 2026 Jameson Allen. MIT License.")
        .set("InternalName", "AppleMusicTP")
        .set("OriginalFilename", "AppleMusicTP.exe")
        .set(
            "Comments",
            "https://github.com/spdermn02/touchportal-apple-music - not affiliated with Apple or Touch Portal",
        );
    res.compile().expect("embedding Windows resources failed");
}
