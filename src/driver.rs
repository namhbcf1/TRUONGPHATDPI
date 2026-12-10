//! Quan ly driver WinDivert: chep ra thu muc co dinh, sua service khi tro sai.
//!
//! VAN DE DA GAP THAT (ban Python):
//!     WinDivert dang ky mot service hat nhan voi duong dan TUYET DOI toi file
//!     .sys. Neu duong dan do nam trong thu muc tam (ban PyInstaller giai nen
//!     vao %TEMP%\_MEIxxxx) thi khi thu muc bi don, service van con nhung tro
//!     vao cho khong ton tai -> lan sau WinDivertOpen bao:
//!
//!         [WinError 2] The system cannot find the file specified.
//!
//!     Cach sua: chep driver ra %LOCALAPPDATA%\TRUONGPHATTOOL\windivert (khong
//!     bi Windows don) va ghi de ImagePath trong registry neu can.
//!
//! KHONG dung `sc delete`: da thu, no lam service bi "marked for deletion"
//! toi khi khoi dong lai may, va app khong mo duoc driver nua (WinError 1058).
//! Ghi de ImagePath thi an toan: driver dang chay khong bi dung toi.

use std::path::{Path, PathBuf};

pub const DLL_BYTES: &[u8] = include_bytes!("../driver/WinDivert64.dll");
pub const SYS_BYTES: &[u8] = include_bytes!("../driver/WinDivert64.sys");

/// Thu muc co dinh chua driver.
pub fn stable_dir() -> PathBuf {
    let base = std::env::var("LOCALAPPDATA")
        .unwrap_or_else(|_| std::env::var("USERPROFILE").unwrap_or_else(|_| ".".into()));
    PathBuf::from(base).join("TRUONGPHATTOOL").join("windivert")
}

/// Ghi file neu chua co hoac kich thuoc khac (tranh ghi de file dang bi khoa).
fn ensure_file(path: &Path, bytes: &[u8]) -> bool {
    if let Ok(meta) = std::fs::metadata(path) {
        if meta.len() == bytes.len() as u64 {
            return true;
        }
    }
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let tmp = path.with_extension("tmp");
    if std::fs::write(&tmp, bytes).is_err() {
        return path.exists();
    }
    match std::fs::rename(&tmp, path) {
        Ok(_) => true,
        Err(_) => {
            let _ = std::fs::remove_file(&tmp);
            path.exists()
        }
    }
}

/// Chep driver ra thu muc co dinh. Tra duong dan thu muc.
pub fn stage() -> Result<PathBuf, String> {
    let dir = stable_dir();
    std::fs::create_dir_all(&dir).map_err(|e| format!("tạo thư mục: {e}"))?;

    if !ensure_file(&dir.join("WinDivert64.dll"), DLL_BYTES) {
        return Err("không ghi được WinDivert64.dll".into());
    }
    if !ensure_file(&dir.join("WinDivert64.sys"), SYS_BYTES) {
        return Err("không ghi được WinDivert64.sys".into());
    }
    Ok(dir)
}

const SERVICE_NAMES: &[&str] = &["WinDivert", "WinDivert1.4", "WinDivert1.3", "WinDivert1.2"];

fn read_image_path(name: &str) -> Option<String> {
    let key = format!(r"SYSTEM\CurrentControlSet\Services\{name}");
    let hk = winreg::RegKey::predef(winreg::enums::HKEY_LOCAL_MACHINE);
    let k = hk.open_subkey(&key).ok()?;
    let v: String = k.get_value("ImagePath").ok()?;
    Some(v.trim_matches('\0').to_string())
}

fn write_image_path(name: &str, sys_path: &Path) -> Result<(), String> {
    use winreg::enums::RegType;
    let key = format!(r"SYSTEM\CurrentControlSet\Services\{name}");
    let hk = winreg::RegKey::predef(winreg::enums::HKEY_LOCAL_MACHINE);
    let k = hk
        .open_subkey_with_flags(&key, winreg::enums::KEY_SET_VALUE)
        .map_err(|e| format!("mở registry: {e}"))?;
    // \??\ la tien to NT path ma driver doi
    let nt = format!("\\??\\{}", sys_path.display());
    k.set_raw_value("ImagePath", &winreg::RegValue {
        bytes: nt.encode_utf16().flat_map(|c| c.to_le_bytes()).chain([0, 0]).collect(),
        vtype: RegType::REG_EXPAND_SZ,
    })
    .map_err(|e| format!("ghi ImagePath: {e}"))?;
    Ok(())
}

fn is_temp_path(p: &str) -> bool {
    let l = p.to_lowercase();
    let temp = std::env::var("TEMP").unwrap_or_default().to_lowercase();
    let tmp = std::env::var("TMP").unwrap_or_default().to_lowercase();
    (!temp.is_empty() && l.starts_with(&temp))
        || (!tmp.is_empty() && l.starts_with(&tmp))
        || l.contains("\\temp\\")
        || l.contains("_mei")
}

/// Ket qua sua driver, de hien thi len UI.
#[derive(Default, Debug, Clone)]
pub struct DriverStatus {
    pub staged_dir: String,
    pub fixed: Vec<String>,
    pub warnings: Vec<String>,
    pub errors: Vec<String>,
}

/// Chuan bi driver: chep ra thu muc co dinh + sua ImagePath neu can.
pub fn prepare() -> DriverStatus {
    let mut st = DriverStatus::default();

    let dir = match stage() {
        Ok(d) => d,
        Err(e) => {
            st.errors.push(e);
            return st;
        }
    };
    st.staged_dir = dir.display().to_string();
    let sys_path = dir.join("WinDivert64.sys");

    for name in SERVICE_NAMES {
        let Some(raw) = read_image_path(name) else {
            continue; // chua co service -> WinDivert tu tao dung
        };
        let path = raw.replace("\\??\\", "").replace("\\SystemRoot\\", "");
        let exists = Path::new(&path).exists();
        let in_temp = is_temp_path(&path);

        if exists && !in_temp {
            continue; // da dung cho on dinh
        }

        // Chi sua duoc khi co quyen admin (ghi HKLM).
        match write_image_path(name, &sys_path) {
            Ok(_) => st.fixed.push(format!("{name} -> {}", sys_path.display())),
            Err(e) => {
                if exists {
                    st.warnings
                        .push(format!("{name} đang ở thư mục tạm, chưa sửa được ({e})"));
                } else {
                    st.errors.push(format!(
                        "{name} trỏ vào file không còn và chưa sửa được ({e}). \
                         Cần chạy app bằng quyền Administrator."
                    ));
                }
            }
        }
    }

    st
}

/// Chan doan de hien khi loi.
pub fn diagnose() -> String {
    let mut lines = Vec::new();
    lines.push(format!("driver dir : {}", stable_dir().display()));
    for name in SERVICE_NAMES {
        if let Some(raw) = read_image_path(name) {
            let p = raw.replace("\\??\\", "");
            let exists = Path::new(&p).exists();
            lines.push(format!(
                "service {name}: file {} -> {p}",
                if exists { "có" } else { "MẤT" }
            ));
        }
    }
    lines.join("\n")
}
