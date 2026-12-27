//! Gives pc-remote-host.exe its icon, file details and manifest, and tells it which commit it is.
use std::path::Path;
use std::process::Command;

/// Asks for the current button controls, which can be drawn in our own colours.
const MANIFEST: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <dependency><dependentAssembly>
    <assemblyIdentity type="win32" name="Microsoft.Windows.Common-Controls" version="6.0.0.0" processorArchitecture="*" publicKeyToken="6595b64144ccf1df" language="*"/>
  </dependentAssembly></dependency>
  <trustInfo xmlns="urn:schemas-microsoft-com:asm.v3"><security><requestedPrivileges>
    <requestedExecutionLevel level="asInvoker" uiAccess="false"/>
  </requestedPrivileges></security></trustInfo>
  <compatibility xmlns="urn:schemas-microsoft-com:compatibility.v1"><application>
    <supportedOS Id="{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}"/>
  </application></compatibility>
</assembly>"#;

fn git(args: &[&str]) -> Option<String> {
    let out = Command::new("git").args(args).output().ok().filter(|o| o.status.success())?;
    Some(String::from_utf8(out.stdout).ok()?.trim().into()).filter(|s: &String| !s.is_empty())
}

/// The commit for the diagnostic log. Release builds pass it in, after checking that nothing else
/// is in the exe. Cargo does not start this again for every edit, so here that cannot be known.
fn commit() {
    println!("cargo:rerun-if-env-changed=PC_REMOTE_COMMIT");
    // Grows with every commit and every change of branch.
    if let Some(log) = git(&["rev-parse", "--git-path", "logs/HEAD"]).filter(|p| Path::new(p).exists()) {
        println!("cargo:rerun-if-changed={log}");
    }
    let given = std::env::var("PC_REMOTE_COMMIT").ok().filter(|c| !c.is_empty());
    let commit = given.or_else(|| Some(git(&["rev-parse", "--short=7", "HEAD"])? + " or later, not a release build"));
    if let Some(c) = commit {
        println!("cargo:rustc-env=PC_REMOTE_COMMIT={c}");
    }
}

fn main() -> std::io::Result<()> {
    commit();
    let icon = concat!(env!("CARGO_MANIFEST_DIR"), "/../../assets/icon/icon.ico");
    println!("cargo:rerun-if-changed={icon}");
    println!("cargo:rerun-if-changed=build.rs");
    // The version (from Cargo.toml) is filled in by winresource.
    winresource::WindowsResource::new()
        .set_icon(icon)
        .set("ProductName", "Stripes")
        .set("FileDescription", "Stripes")
        .set("OriginalFilename", "pc-remote-host.exe")
        .set_manifest(MANIFEST)
        .compile_for("pc-remote-host")
}
