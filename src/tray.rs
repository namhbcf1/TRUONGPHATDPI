//! Icon khay hệ thống (system tray) — thu nhỏ/đóng cửa sổ thì xuống khay.
//!
//! VÌ SAO TỰ VIẾT Win32 thay vì dùng crate `tray-icon`:
//!     `tray-icon` cần một winit event loop riêng, mà eframe đã giữ event loop
//!     của tiến trình. Tự tạo cửa sổ ẩn + `Shell_NotifyIconW` trên một thread
//!     riêng là cách duy nhất không đụng tới eframe.
//!
//! LUỒNG:
//!   - Thread tray: tạo cửa sổ ẩn, đăng ký icon, chạy message loop.
//!   - Menu chuột phải: Mở / Bật-Tắt gỡ chặn / Kiểm tra cập nhật / Thoát.
//!   - Mọi lệnh được ĐẨY sang GUI qua channel; riêng "mở cửa sổ" thì thread
//!     gọi ShowWindow trước để GUI tỉnh dậy (khi ẩn, egui không repaint nên
//!     không đọc được channel).
//!   - Đăng ký lại icon khi Explorer khởi động lại (`TaskbarCreated`).

use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Mutex, OnceLock};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrayEvent {
    Show,
    Toggle,
    CheckUpdate,
    Quit,
}

pub struct Tray {
    pub rx: Receiver<TrayEvent>,
    pub ok: bool,
}

// ---------------------------------------------------------------------------
// FFI
// ---------------------------------------------------------------------------

type Hwnd = *mut std::ffi::c_void;
type Hicon = *mut std::ffi::c_void;
type Hmenu = *mut std::ffi::c_void;
type Hinstance = *mut std::ffi::c_void;

#[repr(C)]
struct Guid {
    d1: u32,
    d2: u16,
    d3: u16,
    d4: [u8; 8],
}

#[repr(C)]
struct NotifyIconData {
    cb_size: u32,
    hwnd: Hwnd,
    uid: u32,
    flags: u32,
    callback_message: u32,
    hicon: Hicon,
    tip: [u16; 128],
    state: u32,
    state_mask: u32,
    info: [u16; 256],
    timeout_or_version: u32,
    info_title: [u16; 64],
    info_flags: u32,
    guid: Guid,
    balloon_icon: Hicon,
}

#[repr(C)]
struct Point {
    x: i32,
    y: i32,
}

#[repr(C)]
struct Msg {
    hwnd: Hwnd,
    message: u32,
    w_param: usize,
    l_param: isize,
    time: u32,
    pt: Point,
}

type WndProc = unsafe extern "system" fn(Hwnd, u32, usize, isize) -> isize;

#[repr(C)]
struct WndClassW {
    style: u32,
    lpfn_wnd_proc: Option<WndProc>,
    cb_cls_extra: i32,
    cb_wnd_extra: i32,
    h_instance: Hinstance,
    h_icon: Hicon,
    h_cursor: Hicon,
    hbr_background: Hicon,
    menu_name: *const u16,
    class_name: *const u16,
}

#[link(name = "user32")]
extern "system" {
    fn RegisterClassW(c: *const WndClassW) -> u16;
    fn CreateWindowExW(
        ex: u32,
        class: *const u16,
        title: *const u16,
        style: u32,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        parent: Hwnd,
        menu: Hmenu,
        inst: Hinstance,
        param: *mut std::ffi::c_void,
    ) -> Hwnd;
    fn DefWindowProcW(h: Hwnd, m: u32, w: usize, l: isize) -> isize;
    fn GetMessageW(msg: *mut Msg, h: Hwnd, min: u32, max: u32) -> i32;
    fn TranslateMessage(msg: *const Msg) -> i32;
    fn DispatchMessageW(msg: *const Msg) -> isize;
    fn DestroyWindow(h: Hwnd) -> i32;
    fn ShowWindow(h: Hwnd, cmd: i32) -> i32;
    fn GetWindowLongW(h: Hwnd, idx: i32) -> i32;
    fn SetWindowLongW(h: Hwnd, idx: i32, val: i32) -> i32;
    fn SetForegroundWindow(h: Hwnd) -> i32;
    fn GetCursorPos(p: *mut Point) -> i32;
    fn CreatePopupMenu() -> Hmenu;
    fn AppendMenuW(menu: Hmenu, flags: u32, id: usize, text: *const u16) -> i32;
    fn TrackPopupMenu(
        menu: Hmenu,
        flags: u32,
        x: i32,
        y: i32,
        reserved: i32,
        hwnd: Hwnd,
        rect: *const std::ffi::c_void,
    ) -> i32;
    fn DestroyMenu(menu: Hmenu) -> i32;
    fn RegisterWindowMessageW(name: *const u16) -> u32;
    fn LoadIconW(inst: Hinstance, name: *const u16) -> Hicon;
    fn PostMessageW(h: Hwnd, msg: u32, w: usize, l: isize) -> i32;
    fn FindWindowW(class: *const u16, title: *const u16) -> Hwnd;
    fn IsWindowVisible(h: Hwnd) -> i32;
    fn LoadLibraryW(name: *const u16) -> *mut std::ffi::c_void;
    fn GetProcAddress(
        m: *mut std::ffi::c_void,
        name: *const std::os::raw::c_char,
    ) -> *mut std::ffi::c_void;
    fn FreeLibrary(m: *mut std::ffi::c_void) -> i32;
}

#[link(name = "shell32")]
extern "system" {
    fn Shell_NotifyIconW(msg: u32, data: *const NotifyIconData) -> i32;
}

#[link(name = "kernel32")]
extern "system" {
    fn GetModuleHandleW(name: *const u16) -> Hinstance;
    fn GetCurrentProcessId() -> u32;
}

const WM_APP_TRAY: u32 = 0x8000 + 1;
const WM_APP_TIP: u32 = 0x8000 + 2;
const WM_COMMAND: u32 = 0x0111;
const WM_RBUTTONUP: usize = 0x0205;
const WM_PAINT: u32 = 0x000F;
const WM_ERASEBKGND: u32 = 0x0014;
const WM_LBUTTONUP: usize = 0x0202;
const WM_LBUTTONDBLCLK: usize = 0x0203;
const NIF_MESSAGE: u32 = 0x1;
const NIF_ICON: u32 = 0x2;
const NIF_TIP: u32 = 0x4;
const NIM_ADD: u32 = 0;
const NIM_MODIFY: u32 = 1;
const NIM_DELETE: u32 = 2;
const MF_STRING: u32 = 0x0;
const MF_SEPARATOR: u32 = 0x800;
const TPM_RIGHTBUTTON: u32 = 0x2;
const TPM_RETURNCMD: u32 = 0x100;
const TPM_BOTTOMALIGN: u32 = 0x20;
const SW_SHOW: i32 = 5;
const SW_RESTORE: i32 = 9;
const SW_HIDE: i32 = 0;
const SW_MINIMIZE: i32 = 6;
const GWL_EXSTYLE: i32 = -20;
const WS_EX_TOOLWINDOW: i32 = 0x0000_0080;

const ID_SHOW: usize = 1;
const ID_TOGGLE: usize = 2;
const ID_UPDATE: usize = 3;
const ID_QUIT: usize = 4;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

static SENDER: OnceLock<Mutex<Sender<TrayEvent>>> = OnceLock::new();
static HIDDEN_HWND: OnceLock<Mutex<isize>> = OnceLock::new();
static TIP: OnceLock<Mutex<String>> = OnceLock::new();

fn send(ev: TrayEvent) {
    if let Some(m) = SENDER.get() {
        if let Ok(tx) = m.lock() {
            let _ = tx.send(ev);
        }
    }
}

fn tip_slot() -> &'static Mutex<String> {
    TIP.get_or_init(|| Mutex::new(String::new()))
}

/// Cap nhat tooltip cua icon khay (goi tu GUI thread, khong chan).
pub fn set_tip(text: &str) {
    if let Ok(mut t) = tip_slot().lock() {
        if *t == text {
            return;
        }
        *t = text.to_string();
    }
    if let Some(m) = HIDDEN_HWND.get() {
        if let Ok(h) = m.lock() {
            if *h != 0 {
                unsafe {
                    PostMessageW(*h as Hwnd, WM_APP_TIP, 0, 0);
                }
            }
        }
    }
}

/// Đưa cửa sổ chính "xuống khay": thu nhỏ + không có nút trên taskbar.
///
/// VÌ SAO KHÔNG ẨN HẲN (ShowWindow SW_HIDE / Visible(false)):
///     đo thực tế trên máy: khi cửa sổ invisible, eframe/glow quay vòng vẽ
///     liên tục -> 100% một nhân CPU. Còn khi THU NHỎ, CPU ~0,4%. Vì vậy ta
///     thu nhỏ (cửa sổ vẫn "visible" với Windows) và bỏ nút taskbar bằng
///     WS_EX_TOOLWINDOW -> người dùng chỉ thấy icon khay, máy không nóng.
pub fn minimize_to_tray() {
    unsafe {
        let h = find_window_of_pid(GetCurrentProcessId());
        if !h.is_null() {
            ShowWindow(h, SW_MINIMIZE);
        }
    }
}

/// Bỏ nút trên taskbar (WS_EX_TOOLWINDOW). Gọi một lần sau khi cửa sổ tạo xong.
pub fn make_tool_window() {
    unsafe {
        let h = find_window_of_pid(GetCurrentProcessId());
        if h.is_null() {
            return;
        }
        let ex = GetWindowLongW(h, GWL_EXSTYLE);
        if ex & WS_EX_TOOLWINDOW != 0 {
            return;
        }
        SetWindowLongW(h, GWL_EXSTYLE, ex | WS_EX_TOOLWINDOW);
        // Style nay chi co hieu luc sau mot chu ky hide/show.
        ShowWindow(h, SW_HIDE);
        ShowWindow(h, SW_SHOW);
        dark_title_bar(h);
        crate::elevate::log("tray: da bo nut taskbar (WS_EX_TOOLWINDOW)");
    }
}

/// Thanh tiêu đề tối cho khớp mặt máy — Windows mặc định vẽ thanh sáng,
/// đặt cạnh nền app tối sẽ thành một dải trắng rất lệch.
fn dark_title_bar(h: Hwnd) {
    unsafe {
        let dwm = LoadLibraryW(wide("dwmapi.dll").as_ptr());
        if dwm.is_null() {
            return;
        }
        let proc = GetProcAddress(
            dwm,
            b"DwmSetWindowAttribute\0".as_ptr() as *const std::os::raw::c_char,
        );
        if proc.is_null() {
            FreeLibrary(dwm);
            return;
        }
        let set: extern "system" fn(Hwnd, u32, *const core::ffi::c_void, u32) -> i32 =
            std::mem::transmute(proc);
        const DWMWA_USE_IMMERSIVE_DARK_MODE: u32 = 20;
        const DWMWA_USE_IMMERSIVE_DARK_MODE_OLD: u32 = 19;
        let on: i32 = 1;
        let ptr = &on as *const i32 as *const core::ffi::c_void;
        // Build 1809 dùng 19, từ build 18985 dùng 20 — gọi cả hai, cái sai trả lỗi.
        if set(h, DWMWA_USE_IMMERSIVE_DARK_MODE, ptr, 4) != 0 {
            set(h, DWMWA_USE_IMMERSIVE_DARK_MODE_OLD, ptr, 4);
        }
        FreeLibrary(dwm);
    }
}

/// Gọi mỗi frame nhưng chỉ tốn 1 lệnh GetWindowLong khi style đã đúng.
pub fn ensure_tool_window() {
    unsafe {
        let h = find_window_of_pid(GetCurrentProcessId());
        if h.is_null() {
            return;
        }
        if GetWindowLongW(h, GWL_EXSTYLE) & WS_EX_TOOLWINDOW == 0 {
            make_tool_window();
        }
    }
}

fn show_main_window() {
    // Tim cua so chinh cua tien trinh nay (theo pid) roi hien + dua len truoc.
    unsafe {
        let pid = GetCurrentProcessId();
        let found = find_window_of_pid(pid);
        if !found.is_null() {
            ShowWindow(found, SW_RESTORE);
            ShowWindow(found, SW_SHOW);
            SetForegroundWindow(found);
        }
    }
}

fn find_window_of_pid(pid: u32) -> Hwnd {
    let mut ctx = Ctx {
        pid,
        found: std::ptr::null_mut(),
    };
    let ptr = &mut ctx as *mut Ctx as isize;
    unsafe {
        EnumWindows(Some(enum_cb), ptr);
    }
    ctx.found
}

struct Ctx {
    pid: u32,
    found: Hwnd,
}

unsafe extern "system" fn enum_cb(h: Hwnd, l: isize) -> i32 {
    let ctx = &mut *(l as *mut Ctx);
    let mut pid: u32 = 0;
    GetWindowThreadProcessId(h, &mut pid);
    if pid == ctx.pid {
        let mut buf = [0u16; 128];
        let n = GetWindowTextW(h, buf.as_mut_ptr(), 128);
        if n > 0 {
            let title = String::from_utf16_lossy(&buf[..n as usize]);
            // SO KHOP CHINH XAC: cua so khay ten "TRUONGPHATDPI tray" cung
            // chua chuoi "TRUONGPHAT", neu dung contains() se hien nham cua
            // so khay (an) thay vi cua so chinh.
            if title == "TRUONGPHATDPI" {
                ctx.found = h;
                return 0;
            }
        }
    }
    1
}

#[link(name = "user32")]
extern "system" {
    fn EnumWindows(cb: Option<unsafe extern "system" fn(Hwnd, isize) -> i32>, l: isize) -> i32;
    fn GetWindowThreadProcessId(h: Hwnd, pid: *mut u32) -> u32;
    fn GetWindowTextW(h: Hwnd, buf: *mut u16, max: i32) -> i32;
}

unsafe extern "system" fn wnd_proc(h: Hwnd, msg: u32, w: usize, l: isize) -> isize {
    match msg {
        WM_APP_TRAY => {
            let ev = (l & 0xFFFF) as usize;
            match ev {
                WM_RBUTTONUP => {
                    show_menu(h);
                }
                WM_LBUTTONUP | WM_LBUTTONDBLCLK => {
                    show_main_window();
                    send(TrayEvent::Show);
                }
                _ => {}
            }
            0
        }
        WM_APP_TIP => {
            update_tip(h);
            0
        }
        WM_COMMAND => {
            do_action(w & 0xFFFF);
            0
        }
        // The hidden tray window has no visible surface, but Windows still
        // paints it with the light system frame colour in screenshots when
        // it gets WM_PAINT. Erasing to black keeps the dark UI consistent.
        WM_PAINT | WM_ERASEBKGND => 1,
        _ => {
            let taskbar = RegisterWindowMessageW(wide("TaskbarCreated").as_ptr());
            if msg == taskbar {
                add_icon(h);
                return 0;
            }
            DefWindowProcW(h, msg, w, l)
        }
    }
}

fn show_menu(h: Hwnd) {
    unsafe {
        let menu = CreatePopupMenu();
        if menu.is_null() {
            return;
        }
        AppendMenuW(menu, MF_STRING, ID_SHOW, wide("Mở TRUONGPHATDPI").as_ptr());
        AppendMenuW(
            menu,
            MF_STRING,
            ID_TOGGLE,
            wide("Bật / Tắt gỡ chặn").as_ptr(),
        );
        AppendMenuW(
            menu,
            MF_STRING,
            ID_UPDATE,
            wide("Kiểm tra cập nhật").as_ptr(),
        );
        AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null());
        AppendMenuW(menu, MF_STRING, ID_QUIT, wide("Thoát").as_ptr());

        let mut pt = Point { x: 0, y: 0 };
        GetCursorPos(&mut pt);
        SetForegroundWindow(h); // de menu tu dong dong khi bam ra ngoai
        let cmd = TrackPopupMenu(
            menu,
            TPM_RIGHTBUTTON | TPM_RETURNCMD | TPM_BOTTOMALIGN,
            pt.x,
            pt.y,
            0,
            h,
            std::ptr::null(),
        ) as usize;
        DestroyMenu(menu);
        do_action(cmd);
    }
}

/// Thuc hien lenh menu (dung chung cho menu chuot phai va WM_COMMAND —
/// WM_COMMAND giup test tu dong tu ben ngoai).
fn do_action(cmd: usize) {
    match cmd {
        ID_SHOW => {
            show_main_window();
            send(TrayEvent::Show);
        }
        ID_TOGGLE => {
            show_main_window();
            send(TrayEvent::Toggle);
        }
        ID_UPDATE => {
            show_main_window();
            send(TrayEvent::CheckUpdate);
        }
        ID_QUIT => {
            show_main_window();
            send(TrayEvent::Quit);
        }
        _ => {}
    }
}

fn fill_tip(d: &mut NotifyIconData) {
    let text = tip_slot().lock().map(|t| t.clone()).unwrap_or_default();
    let text = if text.is_empty() {
        "TRUONGPHATDPI".to_string()
    } else {
        text
    };
    d.tip = [0u16; 128];
    for (i, ch) in text.encode_utf16().take(127).enumerate() {
        d.tip[i] = ch;
    }
}

fn update_tip(h: Hwnd) {
    unsafe {
        let mut d = new_nid(h);
        d.flags = NIF_TIP;
        fill_tip(&mut d);
        Shell_NotifyIconW(NIM_MODIFY, &d);
    }
}

fn new_nid(h: Hwnd) -> NotifyIconData {
    NotifyIconData {
        cb_size: std::mem::size_of::<NotifyIconData>() as u32,
        hwnd: h,
        uid: 1,
        flags: 0,
        callback_message: WM_APP_TRAY,
        hicon: std::ptr::null_mut(),
        tip: [0u16; 128],
        state: 0,
        state_mask: 0,
        info: [0u16; 256],
        timeout_or_version: 0,
        info_title: [0u16; 64],
        info_flags: 0,
        guid: Guid {
            d1: 0,
            d2: 0,
            d3: 0,
            d4: [0; 8],
        },
        balloon_icon: std::ptr::null_mut(),
    }
}

fn add_icon(h: Hwnd) {
    unsafe {
        let hinst = GetModuleHandleW(std::ptr::null());
        // Icon id 1 = icon cua EXE (assets/app.rc). Khong co thi icon he thong.
        let mut icon = LoadIconW(hinst, 1 as *const u16);
        if icon.is_null() {
            icon = LoadIconW(std::ptr::null_mut(), 32512 as *const u16); // IDI_APPLICATION
        }
        let mut d = new_nid(h);
        d.flags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
        d.hicon = icon;
        fill_tip(&mut d);
        let ok = Shell_NotifyIconW(NIM_ADD, &d) != 0;
        crate::elevate::log(&format!("tray: dang ky icon = {ok}"));
    }
}

/// Tao icon khay. Tra ve Tray (rx de GUI nhan lenh) — thread chay den khi thoat.
pub fn start() -> Tray {
    let (tx, rx) = channel();
    let _ = SENDER.set(Mutex::new(tx));
    let _ = HIDDEN_HWND.set(Mutex::new(0));

    std::thread::spawn(move || unsafe {
        let hinst = GetModuleHandleW(std::ptr::null());
        let class = wide("TRUONGPHATTrayWnd");
        let wc = WndClassW {
            style: 0,
            lpfn_wnd_proc: Some(wnd_proc),
            cb_cls_extra: 0,
            cb_wnd_extra: 0,
            h_instance: hinst,
            h_icon: std::ptr::null_mut(),
            h_cursor: std::ptr::null_mut(),
            hbr_background: std::ptr::null_mut(),
            menu_name: std::ptr::null(),
            class_name: class.as_ptr(),
        };
        RegisterClassW(&wc);

        let h = CreateWindowExW(
            0,
            class.as_ptr(),
            wide("TRUONGPHATDPI tray").as_ptr(),
            0,
            0,
            0,
            0,
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            hinst,
            std::ptr::null_mut(),
        );
        if h.is_null() {
            crate::elevate::log("tray: CreateWindowExW that bai");
            return;
        }
        if let Some(m) = HIDDEN_HWND.get() {
            if let Ok(mut v) = m.lock() {
                *v = h as isize;
            }
        }
        add_icon(h);

        let mut msg = Msg {
            hwnd: std::ptr::null_mut(),
            message: 0,
            w_param: 0,
            l_param: 0,
            time: 0,
            pt: Point { x: 0, y: 0 },
        };
        while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        let mut d = new_nid(h);
        Shell_NotifyIconW(NIM_DELETE, &d);
        DestroyWindow(h);
    });

    Tray { rx, ok: true }
}
