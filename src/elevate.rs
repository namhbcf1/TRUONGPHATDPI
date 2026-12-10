//! Kiem tra quyen admin va tu xin quyen (UAC) khi can.

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;

#[link(name = "shell32")]
extern "system" {
    fn IsUserAnAdmin() -> i32;
    fn ShellExecuteW(
        hwnd: *mut std::ffi::c_void,
        operation: *const u16,
        file: *const u16,
        parameters: *const u16,
        directory: *const u16,
        show: i32,
    ) -> isize;
}

fn wide(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
}

pub fn is_admin() -> bool {
    unsafe { IsUserAnAdmin() != 0 }
}

/// Goi lai chinh app bang quyen admin. Tra true neu da gui yeu cau.
pub fn elevate() -> bool {
    let exe = std::env::current_exe().unwrap_or_default();
    let exe_w = wide(&exe.display().to_string());
    let op = wide("runas");
    let dir = exe.parent().map(|p| wide(&p.display().to_string()));

    // giu cac tham so hien co (tru --no-elevate)
    let args: Vec<String> = std::env::args()
        .skip(1)
        .filter(|a| a != "--no-elevate")
        .collect();
    let params = if args.is_empty() {
        None
    } else {
        Some(wide(&args.join(" ")))
    };

    unsafe {
        let rc = ShellExecuteW(
            std::ptr::null_mut(),
            op.as_ptr(),
            exe_w.as_ptr(),
            params.as_ref().map(|v| v.as_ptr()).unwrap_or(std::ptr::null()),
            dir.as_ref().map(|v| v.as_ptr()).unwrap_or(std::ptr::null()),
            1,
        );
        rc > 32
    }
}

#[link(name = "user32")]
extern "system" {
    fn MessageBoxW(
        hwnd: *mut std::ffi::c_void,
        text: *const u16,
        caption: *const u16,
        flags: u32,
    ) -> i32;
}

/// Hiện hộp thoại. Dùng khi app sắp thoát mà không có console
/// (`windows_subsystem = "windows"`) — nếu không, người dùng chỉ thấy cửa sổ
/// biến mất mà không biết vì sao.
pub fn message_box(text: &str, caption: &str, is_error: bool) {
    let t = wide(text);
    let c = wide(caption);
    // MB_ICONERROR = 0x10, MB_ICONINFORMATION = 0x40
    let flags = if is_error { 0x10 } else { 0x40 };
    unsafe {
        MessageBoxW(std::ptr::null_mut(), t.as_ptr(), c.as_ptr(), flags);
    }
}

/// Ghi log chẩn đoán ra `%LOCALAPPDATA%\TRUONGPHATTOOL\app.log`.
///
/// Cần thiết vì app chạy không console: khi có sự cố, người dùng chỉ thấy
/// cửa sổ tắt. Có log thì biết chính xác nó dừng ở bước nào.
pub fn log(msg: &str) {
    use std::io::Write;

    let base = std::env::var("LOCALAPPDATA")
        .unwrap_or_else(|_| std::env::var("USERPROFILE").unwrap_or_else(|_| ".".into()));
    let dir = std::path::PathBuf::from(base).join("TRUONGPHATTOOL");
    let _ = std::fs::create_dir_all(&dir);
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("app.log"))
    {
        let _ = writeln!(f, "{}", msg);
    }
}

/// Cài hook bắt panic: ghi log + hiện hộp thoại TRƯỚC KHI tiến trình chết.
///
/// VÌ SAO CẦN: app build với `panic = "abort"` và `windows_subsystem =
/// "windows"`. Khi panic, tiến trình chết ngay, không console, không thông
/// báo — người dùng chỉ thấy cửa sổ biến mất và tưởng "app tự tắt".
/// Hook này đảm bảo luôn có dấu vết.
pub fn install_panic_hook() {
    std::panic::set_hook(Box::new(|info| {
        let msg = format!("PANIC: {info}");
        log(&msg);
        message_box(
            &format!(
                "Chương trình gặp lỗi và phải dừng.\n\n{}\n\n\
                 Chi tiết đã ghi vào:\n%LOCALAPPDATA%\\TRUONGPHATTOOL\\app.log",
                msg
            ),
            "TRUONGPHATDPI",
            true,
        );
    }));
}

#[link(name = "advapi32")]
extern "system" {
    fn OpenProcessToken(
        process: *mut std::ffi::c_void,
        access: u32,
        token: *mut *mut std::ffi::c_void,
    ) -> i32;
    fn LookupPrivilegeValueW(
        system: *const u16,
        name: *const u16,
        luid: *mut i64,
    ) -> i32;
    fn AdjustTokenPrivileges(
        token: *mut std::ffi::c_void,
        disable_all: i32,
        new_state: *const u8,
        len: u32,
        prev: *mut u8,
        ret_len: *mut u32,
    ) -> i32;
    fn GetCurrentProcess() -> *mut std::ffi::c_void;
}

#[link(name = "kernel32")]
extern "system" {
    fn CloseHandle(h: *mut std::ffi::c_void) -> i32;
}

/// Bat SeDebugPrivilege de co the taskkill tien trinh khac. Khong bat buoc.
pub fn enable_debug_privilege() -> bool {
    const TOKEN_ADJUST_PRIVILEGES: u32 = 0x0020;
    const TOKEN_QUERY: u32 = 0x0008;
    const SE_PRIVILEGE_ENABLED: u32 = 0x0002;

    unsafe {
        let mut token: *mut std::ffi::c_void = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY, &mut token) == 0 {
            return false;
        }
        let mut luid: i64 = 0;
        let name = wide("SeDebugPrivilege");
        if LookupPrivilegeValueW(std::ptr::null(), name.as_ptr(), &mut luid) == 0 {
            CloseHandle(token);
            return false;
        }
        // TOKEN_PRIVILEGES: DWORD PrivilegeCount; LUID_AND_ATTRIBUTES[1]
        let mut buf = [0u8; 16];
        buf[0..4].copy_from_slice(&1u32.to_ne_bytes());
        buf[4..12].copy_from_slice(&luid.to_ne_bytes());
        buf[12..16].copy_from_slice(&SE_PRIVILEGE_ENABLED.to_ne_bytes());

        let ok = AdjustTokenPrivileges(
            token,
            0,
            buf.as_ptr(),
            buf.len() as u32,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        ) != 0;
        CloseHandle(token);
        ok
    }
}
