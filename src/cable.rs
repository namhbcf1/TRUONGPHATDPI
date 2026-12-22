use std::{
    fs, io,
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::Command,
};

const PACK: &[u8] = include_bytes!("../assets/VBCABLE_Driver_Pack46.zip");
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

fn strip_pnp_index(inner: &str) -> &str {
    let bytes = inner.as_bytes();
    let mut i = 0;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    if i > 0 {
        let after_digits = inner[i..].trim_start();
        if let Some(rest) = after_digits.strip_prefix('-') {
            return rest.trim_start();
        }
    }
    inner
}

fn is_standard_cable(name: &str, prefix: &str) -> bool {
    let low = name.trim().to_lowercase();
    let Some(rest) = low.strip_prefix(prefix) else {
        return false;
    };
    let rest = rest.trim_start();
    let Some(inner) = rest.strip_prefix('(').and_then(|s| s.strip_suffix(')')) else {
        return false;
    };
    strip_pnp_index(inner.trim()) == "vb-audio virtual cable"
}

pub fn source(name: &str) -> bool {
    is_standard_cable(name, "cable output")
        || is_standard_cable(name, "micro khử ồn")
        || is_standard_cable(name, &FILTERED_MIC_NAME.to_lowercase())
}

/// Tên hiển thị của đầu ra VB-CABLE trong TikTok LIVE Studio / OBS.
pub const FILTERED_MIC_NAME: &str = "Mic đã lọc";
const DESC_VALUE: &str = "{a45c254e-df1c-4efd-8020-67d146a850e0},2";
const FRIENDLY_VALUE: &str = "{a45c254e-df1c-4efd-8020-67d146a850e0},14";
const IFACE_VALUE: &str = "{b3f8fa53-0004-438e-9003-51a46e139bfc},6";

/// Đổi tên đầu thu `CABLE Output` của VB-CABLE chuẩn thành `label`
/// (`None` = trả về tên gốc). Cần quyền quản trị. Trả `Ok(true)` nếu có đổi.
pub fn rename_output(label: Option<&str>) -> io::Result<bool> {
    use winreg::{enums::*, RegKey};
    let base = RegKey::predef(HKEY_LOCAL_MACHINE).open_subkey_with_flags(
        r"SOFTWARE\Microsoft\Windows\CurrentVersion\MMDevices\Audio\Capture",
        KEY_READ,
    )?;
    let target = label.unwrap_or("CABLE Output");
    let mut changed = false;
    for guid in base.enum_keys().flatten() {
        let Ok(props) = base.open_subkey_with_flags(
            format!(r"{guid}\Properties"),
            KEY_READ | KEY_WRITE,
        ) else {
            continue;
        };
        let iface: String = props.get_value(IFACE_VALUE).unwrap_or_default();
        if strip_pnp_index(iface.trim()).to_lowercase() != "vb-audio virtual cable" {
            continue;
        }
        let desc: String = props.get_value(DESC_VALUE).unwrap_or_default();
        let dl = desc.trim().to_lowercase();
        let ours = dl == "cable output" || dl == FILTERED_MIC_NAME.to_lowercase();
        if !ours || desc.trim() == target {
            continue;
        }
        props.set_value(DESC_VALUE, &target)?;
        let _ = props.set_value(FRIENDLY_VALUE, &format!("{target} ({})", iface.trim()));
        changed = true;
    }
    Ok(changed)
}

pub fn destination(name: &str) -> bool {
    is_standard_cable(name, "cable input")
}

fn cleanup_old_dirs(root: &Path) {
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        if !name.to_string_lossy().starts_with("VB-CABLE-46-") {
            continue;
        }
        if entry.file_type().is_ok_and(|ft| ft.is_dir()) {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

fn cleanup_partial_extract(dir: &Path, keep_zip: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path == keep_zip {
            continue;
        }
        if entry.file_type().is_ok_and(|ft| ft.is_dir()) {
            let _ = fs::remove_dir_all(path);
        } else {
            let _ = fs::remove_file(path);
        }
    }
}

fn extract_with_tar(sys_root: &Path, dir: &Path, zip: &Path) -> bool {
    let tar = sys_root.join("System32").join("tar.exe");
    if !tar.is_file() {
        return false;
    }
    Command::new(tar)
        .current_dir(dir)
        .arg("-xf")
        .arg(zip)
        .creation_flags(CREATE_NO_WINDOW)
        .status()
        .is_ok_and(|status| status.success())
}

fn extract_with_powershell(sys_root: &Path, dir: &Path, zip: &Path) -> bool {
    let ps = sys_root
        .join("System32")
        .join("WindowsPowerShell")
        .join("v1.0")
        .join("powershell.exe");
    let ps_cmd = if ps.is_file() {
        ps
    } else {
        PathBuf::from("powershell.exe")
    };
    Command::new(ps_cmd)
        .current_dir(dir)
        .env("TP_VBCABLE_ZIP", zip)
        .env("TP_VBCABLE_DIR", dir)
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            "Add-Type -AssemblyName System.IO.Compression.FileSystem; [System.IO.Compression.ZipFile]::ExtractToDirectory($env:TP_VBCABLE_ZIP, $env:TP_VBCABLE_DIR)",
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .status()
        .is_ok_and(|status| status.success())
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
    cleanup_old_dirs(&root);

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

    let sys_root = PathBuf::from(
        std::env::var_os("SystemRoot").ok_or_else(|| io::Error::other("SystemRoot"))?,
    );
    let setup = dir.join("VBCABLE_Setup_x64.exe");
    let extracted = (extract_with_tar(&sys_root, &dir, &zip) && setup.is_file()) || {
        cleanup_partial_extract(&dir, &zip);
        extract_with_powershell(&sys_root, &dir, &zip)
    };
    if !extracted {
        let _ = fs::remove_dir_all(&dir);
        return Err(io::Error::other(
            "Không giải nén được VB-CABLE. Tải từ www.vb-cable.com.",
        ));
    }
    if !setup.is_file() {
        return Err(io::Error::other(
            "Không tìm thấy VBCABLE_Setup_x64.exe sau khi giải nén. Tải từ www.vb-cable.com.",
        ));
    }
    Command::new(&setup).current_dir(&dir).spawn()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn standard_cable_pair_only() {
        assert!(source("CABLE Output (VB-Audio Virtual Cable)"));
        assert!(source("Mic đã lọc (VB-Audio Virtual Cable)"));
        assert!(!destination("Mic đã lọc (VB-Audio Virtual Cable)"));
        assert!(source("Micro khử ồn (VB-Audio Virtual Cable)"));
        assert!(source("  MICRO KHỬ ỒN (2- VB-Audio Virtual Cable)  "));
        assert!(!destination("Micro khử ồn (VB-Audio Virtual Cable)"));
        assert!(destination("CABLE Input (VB-Audio Virtual Cable)"));
        assert!(!destination("CABLE In 16ch (VB-Audio Virtual Cable)"));
        assert!(!destination("CABLE-A Input (VB-Audio Cable A)"));
        assert!(!source("Microphone Array"));
        assert_eq!(PACK.len(), 1_324_680);
        assert!(PACK.starts_with(b"PK\x03\x04"));
    }

    #[test]
    fn pnp_reenumerated_cable_names_match_strictly() {
        assert!(source("CABLE Output (2- VB-Audio Virtual Cable)"));
        assert!(destination("CABLE Input (2- VB-Audio Virtual Cable)"));
        assert!(source("  cable output (12- vb-audio virtual cable)  "));
        assert!(destination("Cable Input (3- VB-AUDIO Virtual Cable)"));
        assert!(destination("CABLE Input (2 - VB-Audio Virtual Cable)"));

        assert!(!source("CABLE Input (2- VB-Audio Virtual Cable)"));
        assert!(!destination("CABLE Output (2- VB-Audio Virtual Cable)"));
        assert!(!destination("CABLE In 16ch (2- VB-Audio Virtual Cable)"));
        assert!(!source("CABLE Output 16ch (VB-Audio Virtual Cable)"));
        assert!(!destination("CABLE-A Input (2- VB-Audio Cable A)"));
        assert!(!source("CABLE-B Output (VB-Audio Cable B)"));
        assert!(!destination("CABLE-B Input (VB-Audio Cable B)"));
        assert!(!destination("CABLE Input (VB-Audio Cable A)"));
        assert!(!source("CABLE Output (VB-Audio Virtual Cable 2)"));
        assert!(!destination("CABLE Input"));
        assert!(!source(""));
    }

    #[test]
    fn cleanup_old_dirs_removes_only_stale_vbcable_folders() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "tpdpi-cable-cleanup-{}-{}",
            std::process::id(),
            nanos
        ));
        let stale1 = root.join("VB-CABLE-46-100");
        let stale2 = root.join("VB-CABLE-46-200").join("nested");
        let keep_dir = root.join("FanDeck");
        let keep_file = root.join("VB-CABLE-46-note.txt");

        fs::create_dir_all(&stale1).unwrap();
        fs::create_dir_all(&stale2).unwrap();
        fs::write(stale2.join("temp.bin"), b"123").unwrap();
        fs::create_dir_all(&keep_dir).unwrap();
        fs::write(keep_dir.join("keep.txt"), b"ok").unwrap();
        fs::write(&keep_file, b"keep").unwrap();

        cleanup_old_dirs(&root);

        assert!(!stale1.exists());
        assert!(!root.join("VB-CABLE-46-200").exists());
        assert!(keep_dir.join("keep.txt").is_file());
        assert!(keep_file.is_file());

        let _ = fs::remove_dir_all(&root);
    }
}
