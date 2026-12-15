//! Chạy cùng Windows + ghi nhớ trạng thái.
//!
//! Có HAI cách, ưu tiên cách không hiện UAC mỗi lần đăng nhập:
//!
//! 1. **Scheduled Task** (cần admin MỘT lần lúc cài): chạy ONLOGON với
//!    `HIGHEST` → app chạy sẵn quyền admin, không hỏi UAC, engine tự bật.
//! 2. **HKCU\...\Run** (không cần admin): đơn giản nhưng app chạy quyền
//!    thường → lúc tự bật engine sẽ hiện UAC một lần.
//!
//! `install()` thử task trước, thất bại thì rơi về Run key.

use std::path::PathBuf;
use std::process::Command;

#[cfg(windows)]
use std::os::windows::process::CommandExt;
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const RUN_NAME: &str = "TRUONGPHATDPI";
const TASK_NAME: &str = "TRUONGPHATDPI";

pub fn exe_path() -> Result<PathBuf, String> {
    std::env::current_exe().map_err(|e| format!("current_exe: {e}"))
}

/// Lệnh đầy đủ (có nháy kép vì đường dẫn có thể chứa dấu cách).
fn launch_cmd() -> Result<String, String> {
    Ok(format!("\"{}\" --autostart", exe_path()?.display()))
}

// ---------------------------------------------------------------------------
// HKCU\...\Run
// ---------------------------------------------------------------------------

pub fn install_run_key() -> Result<(), String> {
    let hkcu = winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER);
    let (key, _) = hkcu
        .create_subkey(RUN_KEY)
        .map_err(|e| format!("mở {RUN_KEY}: {e}"))?;
    key.set_value(RUN_NAME, &launch_cmd()?)
        .map_err(|e| format!("ghi Run\\{RUN_NAME}: {e}"))?;
    Ok(())
}

pub fn remove_run_key() -> Result<(), String> {
    let hkcu = winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER);
    match hkcu.open_subkey(RUN_KEY) {
        Ok(key) => {
            match key.delete_value(RUN_NAME) {
                Ok(_) => Ok(()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(e) => Err(format!("xoá Run\\{RUN_NAME}: {e}")),
            }
        }
        Err(_) => Ok(()),
    }
}

pub fn run_key_present() -> bool {
    let hkcu = winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER);
    hkcu.open_subkey(RUN_KEY)
        .and_then(|k| k.get_value::<String, _>(RUN_NAME))
        .is_ok()
}

// ---------------------------------------------------------------------------
// Scheduled Task (không UAC)
// ---------------------------------------------------------------------------

fn schtasks(args: &[&str]) -> std::io::Result<std::process::Output> {
    let mut c = Command::new("schtasks");
    c.args(args);
    #[cfg(windows)]
    c.creation_flags(CREATE_NO_WINDOW);
    c.output()
}

pub fn install_task() -> Result<(), String> {
    let cmd = launch_cmd()?;
    let out = schtasks(&[
        "/Create",
        "/F",
        "/SC",
        "ONLOGON",
        "/TN",
        TASK_NAME,
        "/RL",
        "HIGHEST",
        "/TR",
        &cmd,
    ])
    .map_err(|e| format!("chạy schtasks: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

pub fn remove_task() -> Result<(), String> {
    let out = schtasks(&["/Delete", "/F", "/TN", TASK_NAME])
        .map_err(|e| format!("chạy schtasks: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        // task không tồn tại cũng coi như xong
        let msg = String::from_utf8_lossy(&out.stderr).to_lowercase();
        if msg.contains("cannot find") || msg.contains("không tìm thấy") {
            Ok(())
        } else {
            Err(msg.trim().to_string())
        }
    }
}

pub fn task_present() -> bool {
    match schtasks(&["/Query", "/TN", TASK_NAME]) {
        Ok(o) => o.status.success(),
        Err(_) => false,
    }
}

// ---------------------------------------------------------------------------
// API chung
// ---------------------------------------------------------------------------

pub struct Status {
    pub task: bool,
    pub run_key: bool,
    pub command: String,
}

pub fn status() -> Status {
    Status {
        task: task_present(),
        run_key: run_key_present(),
        command: launch_cmd().unwrap_or_default(),
    }
}

/// Cài auto-start: bắt buộc Scheduled Task với quyền cao nhất (HIGHEST).
pub fn install() -> Result<String, String> {
    install_task()?;
    let _ = remove_run_key(); // tránh chạy trùng bản không có quyền admin
    Ok("Scheduled Task (ONLOGON, quyền cao nhất, không hiện UAC)".into())
}

pub fn uninstall() -> Result<(), String> {
    let mut errs = Vec::new();
    if let Err(e) = remove_task() {
        errs.push(format!("task: {e}"));
    }
    if let Err(e) = remove_run_key() {
        errs.push(format!("run key: {e}"));
    }
    if errs.is_empty() {
        Ok(())
    } else {
        Err(errs.join("; "))
    }
}

// ---------------------------------------------------------------------------
// Tự sửa khi EXE bị di chuyển
// ---------------------------------------------------------------------------

fn task_command() -> Option<String> {
    let out = schtasks(&["/Query", "/TN", TASK_NAME, "/XML"]).ok()?;
    let xml = String::from_utf8_lossy(&out.stdout).to_string();
    let start = xml.find("<Command>")? + "<Command>".len();
    let end = xml[start..].find("</Command>")? + start;
    Some(xml[start..end].trim().trim_matches('"').to_string())
}

fn run_key_command() -> Option<String> {
    let hkcu = winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER);
    let key = hkcu.open_subkey(RUN_KEY).ok()?;
    key.get_value::<String, _>(RUN_NAME).ok()
}

/// Nếu EXE đã bị chuyển chỗ, sửa lại đường dẫn trong Task/Run key.
/// Chạy nền lúc khởi động (không chặn UI).
pub fn repair_if_needed() {
    let Ok(exe) = exe_path() else { return };
    let want = exe.display().to_string();

    if task_present() {
        if let Some(cmd) = task_command() {
            if !cmd.eq_ignore_ascii_case(&want) {
                crate::elevate::log(&format!(
                    "autostart: task tro sai ({cmd}) -> sua thanh {want}"
                ));
                if let Err(e) = install_task() {
                    crate::elevate::log(&format!("autostart: sua task loi: {e}"));
                }
            }
        }
        return;
    }

    if run_key_present() {
        if crate::elevate::is_admin() {
            if let Err(e) = install_task() {
                crate::elevate::log(&format!("autostart: nang cap Run key len Task loi: {e}"));
            } else {
                let _ = remove_run_key();
                crate::elevate::log("autostart: da nang cap Run key len Scheduled Task HIGHEST");
                return;
            }
        }
        if let Some(cmd) = run_key_command() {
            if !cmd.contains(&want) {
                crate::elevate::log(&format!(
                    "autostart: Run key tro sai ({cmd}) -> sua thanh {want}"
                ));
                if let Err(e) = install_run_key() {
                    crate::elevate::log(&format!("autostart: sua Run key loi: {e}"));
                }
            }
        }
    }
}
