use std::{fs, io, os::windows::process::CommandExt, path::PathBuf, process::Command};

const PACK: &[u8] = include_bytes!("../assets/VBCABLE_Driver_Pack46.zip");

pub fn source(name: &str) -> bool {
    name.starts_with("CABLE Output") && name.contains("VB-Audio Virtual Cable")
}

pub fn destination(name: &str) -> bool {
    name.starts_with("CABLE Input") && name.contains("VB-Audio Virtual Cable")
}

// Use a new admin-owned directory so stale installer files cannot be reused.
pub fn install() -> io::Result<()> {
    if !crate::elevate::is_admin() {
        return Err(io::Error::other(
            "Mở app bằng quyền quản trị để cài VB-CABLE.",
        ));
    }
    let root = PathBuf::from(
        std::env::var_os("ProgramFiles").ok_or_else(|| io::Error::other("Program Files"))?,
    )
    .join("TRUONGPHATDPI");
    fs::create_dir_all(&root)?;
    let dir = root.join(format!(
        "VB-CABLE-46-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    fs::create_dir(&dir)?;
    let zip = dir.join("VBCABLE_Driver_Pack46.zip");
    fs::write(&zip, PACK)?;
    let tar = PathBuf::from(
        std::env::var_os("SystemRoot").ok_or_else(|| io::Error::other("SystemRoot"))?,
    )
    .join("System32/tar.exe");
    if !Command::new(tar)
        .current_dir(&dir)
        .arg("-xf")
        .arg(&zip)
        .creation_flags(0x08000000)
        .status()?
        .success()
    {
        return Err(io::Error::other(
            "Không giải nén được VB-CABLE. Tải từ www.vb-cable.com.",
        ));
    }
    Command::new(dir.join("VBCABLE_Setup_x64.exe"))
        .current_dir(&dir)
        .spawn()?;
    Ok(())
}

#[test]
fn standard_cable_pair_only() {
    assert!(source("CABLE Output (VB-Audio Virtual Cable)"));
    assert!(destination("CABLE Input (VB-Audio Virtual Cable)"));
    assert!(!destination("CABLE In 16ch (VB-Audio Virtual Cable)"));
    assert!(!destination("CABLE-A Input (VB-Audio Cable A)"));
    assert!(!source("Microphone Array"));
    assert_eq!(PACK.len(), 1_324_680);
    assert!(PACK.starts_with(b"PK\x03\x04"));
}
