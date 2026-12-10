//! Steam: phat hien, tat, mo lai.
//!
//! VI SAO BAT BUOC PHAI KHOI DONG LAI STEAM:
//!     Steam client giu DNS trong RAM cua rieng no. Neu Steam da chay TRUOC
//!     khi bat go chan, no da nho `store.steampowered.com = 127.0.0.1` (dia
//!     chi bi ISP dau doc) va giu mai, hien:
//!
//!         Error Code: -102   Unable to connect to server
//!
//!     Bat go chan luc nay KHONG cuu duoc: DNS cua Windows da dung nhung
//!     Steam van dung cache cu. `ipconfig /flushdns` cung khong xoa duoc
//!     cache trong RAM cua Steam. Khoi dong lai Steam la cach duy nhat.

use std::path::PathBuf;
use std::process::Command;

#[cfg(windows)]
use std::os::windows::process::CommandExt;
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub fn is_running() -> bool {
    let mut cmd = Command::new("tasklist");
    cmd.args(["/FI", "IMAGENAME eq steam.exe", "/FO", "CSV", "/NH"]);
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);
    match cmd.output() {
        Ok(o) => String::from_utf8_lossy(&o.stdout).to_lowercase().contains("steam.exe"),
        Err(_) => false,
    }
}

fn kill_image(image: &str) {
    let mut cmd = Command::new("taskkill");
    cmd.args(["/F", "/IM", image, "/T"]);
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);
    let _ = cmd.output();
}

pub fn find_steam() -> Option<PathBuf> {
    for p in [
        r"C:\Program Files (x86)\Steam\steam.exe",
        r"C:\Program Files\Steam\steam.exe",
    ] {
        let pb = PathBuf::from(p);
        if pb.exists() {
            return Some(pb);
        }
    }
    // doc tu registry
    let hkcu = winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER);
    if let Ok(k) = hkcu.open_subkey(r"Software\Valve\Steam") {
        if let Ok(sp) = k.get_value::<String, _>("SteamPath") {
            let cand = PathBuf::from(sp.replace('/', "\\")).join("steam.exe");
            if cand.exists() {
                return Some(cand);
            }
        }
    }
    None
}

pub fn flush_dns() {
    let mut cmd = Command::new("ipconfig");
    cmd.arg("/flushdns");
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);
    let _ = cmd.output();
}

fn launch(exe: &std::path::Path) -> Result<(), String> {
    use std::os::windows::process::CommandExt as _;
    match Command::new(exe).creation_flags(CREATE_NO_WINDOW).spawn() {
        Ok(_) => Ok(()),
        Err(e) if e.raw_os_error() == Some(740) => {
            // can quyen cao hon -> ShellExecute
            let wide = |s: &str| -> Vec<u16> {
                use std::os::windows::ffi::OsStrExt;
                std::ffi::OsStr::new(s)
                    .encode_wide()
                    .chain(std::iter::once(0))
                    .collect()
            };
            #[link(name = "shell32")]
            extern "system" {
                fn ShellExecuteW(
                    hwnd: *mut std::ffi::c_void,
                    op: *const u16,
                    file: *const u16,
                    params: *const u16,
                    dir: *const u16,
                    show: i32,
                ) -> isize;
            }
            let f = wide(&exe.display().to_string());
            let op = wide("open");
            let rc = unsafe {
                ShellExecuteW(
                    std::ptr::null_mut(),
                    op.as_ptr(),
                    f.as_ptr(),
                    std::ptr::null(),
                    std::ptr::null(),
                    1,
                )
            };
            if rc > 32 {
                Ok(())
            } else {
                Err(format!("ShellExecute trả về {rc}"))
            }
        }
        Err(e) => Err(format!("{e}")),
    }
}

/// Mở Steam nếu nó CHƯA chạy. TUYỆT ĐỐI KHÔNG tắt Steam đang chạy.
///
/// VÌ SAO ĐỔI TỪ "RESTART" SANG "ENSURE RUNNING":
///     Bản trước làm: taskkill steamwebhelper + steam.exe, chờ chết, rồi mở lại.
///     Hậu quả người dùng thấy: Steam vừa hiện lên đã biến mất, hoặc
///     steamwebhelper sinh lại liên tục (crash-loop) vì bị kill giữa chừng.
///
///     Yêu cầu: mở xong là xong, không tắt gì cả. Nên:
///       - Steam đang chạy  -> không đụng tới, chỉ báo đã chạy
///       - Steam chưa chạy  -> mở lên
///
///     Mất đi tác dụng "xoá cache DNS cũ của Steam", nhưng Steam client tự
///     nối lại được sau vài chục giây, và người dùng không bị mất cửa sổ.
pub fn restart(on_progress: impl Fn(&str)) -> Result<String, String> {
    if is_running() {
        on_progress("Steam đang chạy — giữ nguyên");
        return Ok("Steam đang chạy (không tắt)".to_string());
    }

    on_progress("Đang mở Steam…");
    let exe = find_steam().ok_or_else(|| "Không tìm thấy steam.exe".to_string())?;
    launch(&exe)?;
    Ok("Đã mở Steam".to_string())
}
