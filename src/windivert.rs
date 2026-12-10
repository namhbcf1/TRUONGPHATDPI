//! Goi WinDivert64.dll truc tiep qua libloading.
//!
//! VI SAO KHONG DUNG CRATE `windivert`:
//!     Crate do can import library (.a/.lib) luc build, va no bien duong dan
//!     driver thanh hang so luc link. Ta can tu quan ly: chep DLL+SYS ra thu
//!     muc co dinh (%LOCALAPPDATA%) va sua ImagePath cua service khi no tro
//!     sai cho — giong het cach pydivert lam. Goi dong bang libloading cho
//!     phep lam dieu do, va khong phu thuoc phien ban crate.

use std::ffi::{c_char, c_void, CString};
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};

pub const WINDIVERT_LAYER_NETWORK: i32 = 0;

/// WINDIVERT_ADDRESS — 80 byte (WinDivert 2.2).
/// Layout lay dung theo structs.py cua pydivert (da assert size == 80).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Address {
    pub timestamp: i64,
    /// bitfields: Layer:8 | Event:8 | Sniffed:1 | Outbound:1 | Loopback:1 |
    /// Impostor:1 | IPv6:1 | IPChecksum:1 | TCPChecksum:1 | UDPChecksum:1 |
    /// Reserved1:8
    pub flags: u32,
    pub reserved2: u32,
    pub data: [u8; 64],
}

impl Default for Address {
    fn default() -> Self {
        Self { timestamp: 0, flags: 0, reserved2: 0, data: [0u8; 64] }
    }
}

impl Address {
    #[inline]
    pub fn layer(&self) -> u8 {
        (self.flags & 0xFF) as u8
    }
    #[inline]
    pub fn outbound(&self) -> bool {
        (self.flags >> 17) & 1 == 1
    }
    #[inline]
    pub fn ipv6(&self) -> bool {
        (self.flags >> 20) & 1 == 1
    }
    /// IfIdx (union Network)
    #[inline]
    pub fn if_idx(&self) -> u32 {
        u32::from_ne_bytes([self.data[0], self.data[1], self.data[2], self.data[3]])
    }
}

// Cac kieu con tro ham (WinAPI __stdcall tren x64 = dung ABI C)
type FnOpen = unsafe extern "C" fn(*const c_char, i32, i16, u64) -> *mut c_void;
type FnRecv = unsafe extern "C" fn(*mut c_void, *mut c_void, u32, *mut u32, *mut Address) -> i32;
type FnSend = unsafe extern "C" fn(*mut c_void, *const c_void, u32, *mut u32, *const Address) -> i32;
type FnClose = unsafe extern "C" fn(*mut c_void) -> i32;
type FnShutdown = unsafe extern "C" fn(*mut c_void, i32) -> i32;
type FnCalcChecksums = unsafe extern "C" fn(*mut c_void, u32, *const Address, u64) -> u32;
type FnGetParam = unsafe extern "C" fn(*mut c_void, i32, *mut u64) -> i32;
type FnSetParam = unsafe extern "C" fn(*mut c_void, i32, u64) -> i32;

pub const PARAM_QUEUE_LENGTH: i32 = 0;

/// Thu muc co dinh chua driver (khong bi Windows don nhu %TEMP%).
pub fn stable_driver_dir() -> PathBuf {
    let base = std::env::var("LOCALAPPDATA").unwrap_or_else(|_| {
        std::env::var("USERPROFILE").unwrap_or_else(|_| ".".into())
    });
    PathBuf::from(base).join("TRUONGPHATTOOL").join("windivert")
}

fn wide(p: &Path) -> Vec<u16> {
    p.as_os_str().encode_wide().chain(std::iter::once(0)).collect()
}

#[link(name = "kernel32")]
extern "system" {
    fn LoadLibraryW(name: *const u16) -> *mut c_void;
    fn GetProcAddress(h: *mut c_void, name: *const c_char) -> *mut c_void;
    fn FreeLibrary(h: *mut c_void) -> i32;
}

pub struct WinDivertLib {
    handle: *mut c_void,
    pub open: FnOpen,
    pub recv: FnRecv,
    pub send: FnSend,
    pub close: FnClose,
    pub shutdown: FnShutdown,
    pub calc_checksums: Option<FnCalcChecksums>,
    pub get_param: Option<FnGetParam>,
    pub set_param: Option<FnSetParam>,
    pub dll_path: PathBuf,
}

// An toan de gui giua cac thread: handle DLL chi doc, cac ham la stateless.
unsafe impl Send for WinDivertLib {}
unsafe impl Sync for WinDivertLib {}

impl WinDivertLib {
    /// Nap DLL tu thu muc driver co dinh.
    pub fn load() -> Result<Self, String> {
        let dll = stable_driver_dir().join("WinDivert64.dll");
        if !dll.exists() {
            return Err(format!("không thấy {}", dll.display()));
        }

        let w = wide(&dll);
        unsafe {
            let handle = LoadLibraryW(w.as_ptr());
            if handle.is_null() {
                return Err(format!("LoadLibraryW thất bại: {}", std::io::Error::last_os_error()));
            }

            macro_rules! sym {
                ($name:expr) => {{
                    let c = CString::new($name).unwrap();
                    let p = GetProcAddress(handle, c.as_ptr() as *const c_char);
                    if p.is_null() {
                        FreeLibrary(handle);
                        return Err(format!("thiếu hàm {} trong DLL", $name));
                    }
                    std::mem::transmute(p)
                }};
            }

            fn opt(handle: *mut c_void, name: &str) -> *mut c_void {
                let c = CString::new(name).unwrap();
                unsafe { GetProcAddress(handle, c.as_ptr() as *const c_char) }
            }

            let open: FnOpen = sym!("WinDivertOpen");
            let recv: FnRecv = sym!("WinDivertRecv");
            let send: FnSend = sym!("WinDivertSend");
            let close: FnClose = sym!("WinDivertClose");
            let shutdown: FnShutdown = sym!("WinDivertShutdown");

            let cc = opt(handle, "WinDivertHelperCalcChecksums");
            let gp = opt(handle, "WinDivertGetParam");
            let sp = opt(handle, "WinDivertSetParam");

            Ok(Self {
                handle,
                open,
                recv,
                send,
                close,
                shutdown,
                calc_checksums: if cc.is_null() { None } else { Some(std::mem::transmute(cc)) },
                get_param: if gp.is_null() { None } else { Some(std::mem::transmute(gp)) },
                set_param: if sp.is_null() { None } else { Some(std::mem::transmute(sp)) },
                dll_path: dll,
            })
        }
    }

    pub fn open_stream(&self, filter: &str) -> Result<Handle, String> {
        let c = CString::new(filter).map_err(|e| e.to_string())?;
        let h = unsafe { (self.open)(c.as_ptr(), WINDIVERT_LAYER_NETWORK, 0, 0) };
        if h.is_null() || h as isize == -1 {
            let err = std::io::Error::last_os_error();
            return Err(format!("WinDivertOpen: {}", err));
        }
        Ok(Handle { raw: h })
    }

    pub fn recalculate_checksums(&self, packet: &mut [u8], addr: &Address) {
        if let Some(f) = self.calc_checksums {
            unsafe {
                (f)(packet.as_mut_ptr() as *mut c_void, packet.len() as u32, addr, 0);
            }
        }
    }
}

impl Drop for WinDivertLib {
    fn drop(&mut self) {
        unsafe {
            if !self.handle.is_null() {
                FreeLibrary(self.handle);
            }
        }
    }
}

pub struct Handle {
    raw: *mut c_void,
}

unsafe impl Send for Handle {}
unsafe impl Sync for Handle {}

impl Drop for Handle {
    fn drop(&mut self) {
        // handle duoc dong boi lib; chi giai phong o day
    }
}

pub struct Stream<'a> {
    pub lib: &'a WinDivertLib,
    pub handle: Handle,
}

impl<'a> Stream<'a> {
    pub fn new(lib: &'a WinDivertLib, filter: &str) -> Result<Self, String> {
        let handle = lib.open_stream(filter)?;
        if let Some(sp) = lib.set_param {
            unsafe {
                (sp)(handle.raw, PARAM_QUEUE_LENGTH, 8192);
            }
        }
        Ok(Self { lib, handle })
    }

    /// Nhan 1 goi. Tra (so byte, address). Loi khi handle bi shutdown.
    pub fn recv(&self, buf: &mut [u8]) -> Result<(usize, Address), String> {
        let mut len: u32 = 0;
        let mut addr = Address::default();
        let ok = unsafe {
            (self.lib.recv)(
                self.handle.raw,
                buf.as_mut_ptr() as *mut c_void,
                buf.len() as u32,
                &mut len,
                &mut addr,
            )
        };
        if ok == 0 {
            return Err(format!("WinDivertRecv: {}", std::io::Error::last_os_error()));
        }
        Ok((len as usize, addr))
    }

    pub fn send(&self, buf: &[u8], addr: &Address) -> Result<(), String> {
        let mut len: u32 = 0;
        let ok = unsafe {
            (self.lib.send)(
                self.handle.raw,
                buf.as_ptr() as *const c_void,
                buf.len() as u32,
                &mut len,
                addr,
            )
        };
        if ok == 0 {
            return Err(format!("WinDivertSend: {}", std::io::Error::last_os_error()));
        }
        Ok(())
    }

    pub fn recalculate_checksums(&self, packet: &mut [u8], addr: &Address) {
        self.lib.recalculate_checksums(packet, addr);
    }

    pub fn shutdown(&self) {
        unsafe {
            (self.lib.shutdown)(self.handle.raw, 1);
        }
    }
}

impl Drop for Stream<'_> {
    fn drop(&mut self) {
        unsafe {
            (self.lib.close)(self.handle.raw);
        }
    }
}
