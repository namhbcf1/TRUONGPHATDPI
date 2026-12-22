use std::{
    ffi::c_void,
    fs, io,
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::Command,
};

pub const VOICEMEETER_PACK_URL: &str =
    "https://download.vb-audio.com/Download_CABLE/VoicemeeterSetup_v2134.zip";
/// Tên hiển thị của đầu ra B1 Voicemeeter trong TikTok LIVE Studio / OBS.
pub const FILTERED_MIC_NAME: &str = "Mic đã lọc";

const DESC_VALUE: &str = "{a45c254e-df1c-4efd-8020-67d146a850e0},2";
const FRIENDLY_VALUE: &str = "{a45c254e-df1c-4efd-8020-67d146a850e0},14";
const IFACE_VALUE: &str = "{b3f8fa53-0004-438e-9003-51a46e139bfc},6";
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

fn split_endpoint(name: &str) -> Option<(String, String)> {
    let trimmed = name.trim();
    let open = trimmed.rfind('(')?;
    let close = trimmed.rfind(')')?;
    if close <= open || close + 1 != trimmed.len() {
        return None;
    }
    let desc = trimmed[..open].trim().to_lowercase();
    let adapter = strip_pnp_index(trimmed[open + 1..close].trim()).to_lowercase();
    Some((desc, adapter))
}

/// Đầu thu `Voicemeeter Out B1` (hoặc tên đã đổi `"Mic đã lọc"`).
pub fn source(name: &str) -> bool {
    let Some((desc, adapter)) = split_endpoint(name) else {
        return false;
    };
    adapter.contains("voicemeeter")
        && (desc == "voicemeeter out b1"
            || desc == "voicemeeter output"
            || desc == FILTERED_MIC_NAME.to_lowercase()
            || desc == "micro khử ồn")
}

/// Đầu phát `Voicemeeter Input` (strip VAIO — dành riêng cho TRUONGPHATDPI).
pub fn destination(name: &str) -> bool {
    let Some((desc, adapter)) = split_endpoint(name) else {
        return false;
    };
    adapter.contains("voicemeeter") && desc == "voicemeeter input"
}

/// Tạo chuỗi tham số Voicemeeter Remote API để định tuyến strip VAIO CHỈ ra bus B1.
/// - Potato (`edition == 3`): Strip[5], A1..A5=0, B1=1, B2=0, B3=0.
/// - Banana (`edition == 2`): Strip[3], A1..A3=0, B1=1, B2=0.
/// - Standard (`edition == 1`): Strip[2], A1=0, B1=1.
pub fn build_vaio_b1_routing_params(edition: u32) -> &'static str {
    match edition {
        3 => "Strip[5].A1=0;Strip[5].A2=0;Strip[5].A3=0;Strip[5].A4=0;Strip[5].A5=0;Strip[5].B1=1;Strip[5].B2=0;Strip[5].B3=0;",
        2 => "Strip[3].A1=0;Strip[3].A2=0;Strip[3].A3=0;Strip[3].B1=1;Strip[3].B2=0;",
        _ => "Strip[2].A1=0;Strip[2].B1=1;",
    }
}

/// Nạp `VoicemeeterRemote64.dll` động và đảm bảo kênh VAIO chỉ ra bus B1.
pub fn ensure_routing() -> Result<String, String> {
    let base = Path::new(r"C:\Program Files (x86)\VB\Voicemeeter");
    let dll = base.join("VoicemeeterRemote64.dll");
    if !dll.is_file() {
        return Err("Chưa cài Voicemeeter.".to_owned());
    }
    let edition = if base.join("voicemeeter8x64.exe").is_file() || base.join("voicemeeter8.exe").is_file() {
        3u32
    } else if base.join("voicemeeterpro.exe").is_file() {
        2u32
    } else {
        1u32
    };
    let params = build_vaio_b1_routing_params(edition);
    extern "system" {
        fn LoadLibraryW(lpLibFileName: *const u16) -> *mut c_void;
        fn GetProcAddress(hModule: *mut c_void, lpProcName: *const u8) -> *mut c_void;
        fn FreeLibrary(hLibModule: *mut c_void) -> i32;
    }
    unsafe {
        let wide: Vec<u16> = dll.display().to_string().encode_utf16().chain(Some(0)).collect();
        let h = LoadLibraryW(wide.as_ptr());
        if h.is_null() {
            return Err("Không nạp được VoicemeeterRemote64.dll.".to_owned());
        }
        let login_p = GetProcAddress(h, b"VBVMR_Login\0".as_ptr());
        let logout_p = GetProcAddress(h, b"VBVMR_Logout\0".as_ptr());
        let run_p = GetProcAddress(h, b"VBVMR_RunVoicemeeter\0".as_ptr());
        let set_p = GetProcAddress(h, b"VBVMR_SetParameters\0".as_ptr());
        if login_p.is_null() || logout_p.is_null() || set_p.is_null() {
            FreeLibrary(h);
            return Err("Thiếu hàm API Voicemeeter.".to_owned());
        }
        let login: extern "system" fn() -> i32 = std::mem::transmute(login_p);
        let logout: extern "system" fn() -> i32 = std::mem::transmute(logout_p);
        let set_params: extern "system" fn(*const u8) -> i32 = std::mem::transmute(set_p);
        let lr = login();
        if lr < 0 {
            FreeLibrary(h);
            return Err(format!("VBVMR_Login lỗi ({lr})."));
        }
        if lr == 1 && !run_p.is_null() {
            let run_vm: extern "system" fn(i32) -> i32 = std::mem::transmute(run_p);
            let _ = run_vm(edition as i32);
            std::thread::sleep(std::time::Duration::from_millis(600));
        }
        let mut cstr = params.as_bytes().to_vec();
        cstr.push(0);
        let rc = set_params(cstr.as_ptr());
        let _ = logout();
        FreeLibrary(h);
        if rc >= 0 {
            Ok(format!("Voicemeeter VAIO -> B1 (edition={edition})"))
        } else {
            Err(format!("VBVMR_SetParameters lỗi ({rc})."))
        }
    }
}

/// Đổi tên đầu thu `Voicemeeter Out B1` thành `label` (`None` = trả về tên gốc). Cần Admin.
pub fn rename_output(label: Option<&str>) -> io::Result<bool> {
    use winreg::{enums::*, RegKey};
    let base = RegKey::predef(HKEY_LOCAL_MACHINE).open_subkey_with_flags(
        r"SOFTWARE\Microsoft\Windows\CurrentVersion\MMDevices\Audio\Capture",
        KEY_READ,
    )?;
    let target = label.unwrap_or("Voicemeeter Out B1");
    let mut changed = false;
    for guid in base.enum_keys().flatten() {
        let Ok(props) = base.open_subkey_with_flags(
            format!(r"{guid}\Properties"),
            KEY_READ | KEY_WRITE,
        ) else {
            continue;
        };
        let iface: String = props.get_value(IFACE_VALUE).unwrap_or_default();
        if !strip_pnp_index(iface.trim()).to_lowercase().contains("voicemeeter") {
            continue;
        }
        let desc: String = props.get_value(DESC_VALUE).unwrap_or_default();
        let dl = desc.trim().to_lowercase();
        let ours = dl == "voicemeeter out b1"
            || dl == "voicemeeter output"
            || dl == FILTERED_MIC_NAME.to_lowercase()
            || dl == "micro khử ồn";
        if !ours || desc.trim() == target {
            continue;
        }
        props.set_value(DESC_VALUE, &target)?;
        let _ = props.set_value(FRIENDLY_VALUE, &format!("{target} ({})", iface.trim()));
        changed = true;
    }
    Ok(changed)
}

/// Tải bộ cài Voicemeeter chính chủ từ vb-audio.com, kiểm tra chữ ký số, rồi mở cài đặt.
pub fn install() -> io::Result<()> {
    if !crate::elevate::is_admin() {
        return Err(io::Error::other(
            "Mở app bằng quyền quản trị để cài Voicemeeter.",
        ));
    }
    let root = PathBuf::from(
        std::env::var_os("ProgramFiles").ok_or_else(|| io::Error::other("Program Files"))?,
    )
    .join("TRUONGPHATDPI");
    fs::create_dir_all(&root)?;
    let dir = root.join("Voicemeeter-Setup");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir)?;
    let zip = dir.join("VoicemeeterSetup.zip");
    let setup = dir.join("voicemeeterprosetup.exe");

    let dl_ok = Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            &format!(
                "Invoke-WebRequest -Uri '{}' -OutFile '{}' -UseBasicParsing; Expand-Archive -LiteralPath '{}' -DestinationPath '{}' -Force",
                VOICEMEETER_PACK_URL,
                zip.display().to_string().replace('\'', "''"),
                zip.display().to_string().replace('\'', "''"),
                dir.display().to_string().replace('\'', "''"),
            ),
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .status()
        .is_ok_and(|s| s.success());
    let _ = fs::remove_file(&zip);
    if !dl_ok || !setup.is_file() {
        return Err(io::Error::other(
            "Không tải/giải nén được Voicemeeter từ www.vb-audio.com.",
        ));
    }
    let sig_ok = Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            &format!(
                "$s=Get-AuthenticodeSignature -LiteralPath '{}'; if($s.Status -eq 'Valid' -and $s.SignerCertificate.Subject -match 'BUREL VINCENT'){{exit 0}}else{{exit 1}}",
                setup.display().to_string().replace('\'', "''")
            ),
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .status()
        .is_ok_and(|s| s.success());
    if !sig_ok {
        let _ = fs::remove_file(&setup);
        return Err(io::Error::other(
            "Chữ ký số bộ cài Voicemeeter không hợp lệ.",
        ));
    }
    Command::new(&setup).current_dir(&dir).spawn()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn voicemeeter_input_and_b1_only() {
        assert!(source("Voicemeeter Out B1 (VB-Audio Voicemeeter VAIO)"));
        assert!(source("Mic đã lọc (VB-Audio Voicemeeter VAIO)"));
        assert!(source("  MIC ĐÃ LỌC (2- VB-Audio Voicemeeter VAIO)  "));
        assert!(!source("Voicemeeter Out B2 (VB-Audio Voicemeeter VAIO)"));
        assert!(!source("CABLE Output (VB-Audio Virtual Cable)"));
        assert!(destination("Voicemeeter Input (VB-Audio Voicemeeter VAIO)"));
        assert!(destination("Voicemeeter Input (2- VB-Audio Voicemeeter VAIO)"));
        assert!(!destination("Voicemeeter AUX Input (VB-Audio Voicemeeter VAIO)"));
        assert!(!destination("CABLE Input (VB-Audio Virtual Cable)"));
    }

    #[test]
    fn routing_params_isolate_vaio_to_b1() {
        let p = build_vaio_b1_routing_params(3);
        assert!(p.contains("Strip[5].B1=1;") && p.contains("Strip[5].B2=0;"));
        let b = build_vaio_b1_routing_params(2);
        assert!(b.contains("Strip[3].B1=1;") && b.contains("Strip[3].B2=0;"));
        let s = build_vaio_b1_routing_params(1);
        assert!(s.contains("Strip[2].B1=1;"));
    }
}
