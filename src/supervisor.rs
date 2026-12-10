//! Giam sat tien trinh SonicDPI: giai nen, chay, dung.
//!
//! VI SAO DUNG PROCESS CON thay vi nap engine vao cung tien trinh:
//!     - Chinh repo SonicDPI lam vay: `sonicdpi-tray` spawn `sonicdpi.exe`,
//!       khong nap WinDivert vao GUI. Tach ra thi GUI khong bi crash theo
//!       engine, va dung/di lai engine sach se.
//!     - WinDivert chi cho MOT handle tren moi filter; app cua ta giu handle
//!       rieng cho UDP/53 (DoH) con SonicDPI giu handle cho TCP/443 —
//!       hai filter khac nhau nen khong xung dot.
//!
//! TAI SAO GOP NHIEU HANDLE DUOC: WinDivert dinh nghia filter theo goi tin;
//! hai handle voi filter khong giao nhau thi moi goi chi vao dung mot hang
//! doi. Do la ly do ta tach DNS (udp/53) khoi TLS (tcp/443).

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

#[cfg(windows)]
use std::os::windows::process::CommandExt;
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

// ---------------------------------------------------------------------------
// Tai nguyen nhung san trong EXE
// ---------------------------------------------------------------------------

pub const SONICDPI_EXE: &[u8] = include_bytes!("../assets/sonicdpi.exe");
pub const WINDIVERT_DLL: &[u8] = include_bytes!("../assets/WinDivert.dll");
pub const WINDIVERT_SYS: &[u8] = include_bytes!("../assets/WinDivert64.sys");
pub const STEAM_PROFILE: &[u8] = include_bytes!("../assets/steam.toml");

pub fn work_dir() -> PathBuf {
    let base = std::env::var("LOCALAPPDATA")
        .unwrap_or_else(|_| std::env::var("USERPROFILE").unwrap_or_else(|_| ".".into()));
    PathBuf::from(base).join("TRUONGPHATTOOL").join("sonicdpi")
}

fn write_if_changed(path: &Path, bytes: &[u8]) -> Result<(), String> {
    // So sanh NOI DUNG, khong phai kich thuoc.
    //
    // BAI HOC: ban dau chi so sanh `metadata().len()`. Khi patch sonicdpi (bo
    // UDP/53 khoi filter) file moi VAN 2022 KB -> len bang nhau -> tuong la
    // "khong doi" -> KHONG ghi de -> app chay file CU tren dia. Hau qua:
    // filter van bat cong 53, tranh goi tin voi DoH cua ta.
    if let Ok(old) = std::fs::read(path) {
        if old == bytes {
            return Ok(());
        }
    }
    if let Some(p) = path.parent() {
        std::fs::create_dir_all(p).map_err(|e| format!("tạo thư mục: {e}"))?;
    }
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, bytes).map_err(|e| format!("ghi {}: {e}", path.display()))?;
    match std::fs::rename(&tmp, path) {
        Ok(_) => Ok(()),
        Err(_) => {
            let _ = std::fs::remove_file(&tmp);
            // co the file dang bi process khac giu -> ghi thang
            std::fs::write(path, bytes).map_err(|e| format!("ghi {}: {e}", path.display()))
        }
    }
}

/// Kill moi tien trinh sonicdpi con sot lai.
///
/// VI SAO: moi lan app khoi dong lai (hoac bi tat dot ngot), tien trinh con
/// sonicdpi co the con song. Nhieu instance cung mo WinDivert tren cung filter
/// tcp/443 -> moi goi ClientHello bi tach NHIEU LAN -> TLS hong -> trinh duyet
/// bao ERR_CONNECTION_REFUSED du DNS dung.
///
/// Da gap that: 8 process sonicdpi cung chay mot luc, Chrome khong vao duoc
/// trong khi Steam client lai vao duoc.
fn kill_stale_sonicdpi() {
    let mut cmd = Command::new("taskkill");
    cmd.args(["/F", "/IM", "sonicdpi.exe", "/T"]);
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);
    let _ = cmd.output();
    // cho he thong nha handle WinDivert
    std::thread::sleep(std::time::Duration::from_millis(400));
}

/// Giai nen cac file can thiet. Tra duong dan sonicdpi.exe.
pub fn extract() -> Result<PathBuf, String> {
    let dir = work_dir();
    std::fs::create_dir_all(&dir).map_err(|e| format!("tạo thư mục: {e}"))?;

    write_if_changed(&dir.join("WinDivert.dll"), WINDIVERT_DLL)?;
    write_if_changed(&dir.join("WinDivert64.sys"), WINDIVERT_SYS)?;
    write_if_changed(&dir.join("steam.toml"), STEAM_PROFILE)?;
    let exe = dir.join("sonicdpi.exe");
    write_if_changed(&exe, SONICDPI_EXE)?;
    Ok(exe)
}

// ---------------------------------------------------------------------------
// Chay / dung
// ---------------------------------------------------------------------------

pub struct Supervisor {
    child: Option<Child>,
    pub exe: PathBuf,
    pub log_path: PathBuf,
}

impl Supervisor {
    pub fn new() -> Result<Self, String> {
        let exe = extract()?;
        let log_path = work_dir().join("sonicdpi.log");
        Ok(Self {
            child: None,
            exe,
            log_path,
        })
    }

    pub fn is_running(&mut self) -> bool {
        match &mut self.child {
            None => false,
            Some(c) => match c.try_wait() {
                Ok(None) => true,
                Ok(Some(_)) => {
                    self.child = None;
                    false
                }
                Err(_) => {
                    self.child = None;
                    false
                }
            },
        }
    }

    /// Khoi dong engine voi profile Steam. Phai chay sau khi da co admin.
    pub fn start(&mut self) -> Result<(), String> {
        // Don sach instance cu TRUOC khi chay instance moi.
        kill_stale_sonicdpi();
        self.child = None;

        if self.is_running() {
            return Ok(());
        }

        let dir = work_dir();
        let profile = dir.join("steam.toml");
        if !profile.exists() {
            return Err("thiếu file profile steam.toml".into());
        }

        // Mo log de con doc khi loi
        let log = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.log_path)
            .ok();
        let log2 = log.as_ref().and_then(|f| f.try_clone().ok());

        let mut cmd = Command::new(&self.exe);
        cmd.arg("run")
            .arg("--profile")
            .arg(&profile)
            .arg("-v")
            .current_dir(&dir)
            .stdin(Stdio::null())
            .stdout(log.map(Stdio::from).unwrap_or_else(Stdio::null))
            .stderr(log2.map(Stdio::from).unwrap_or_else(Stdio::null));

        #[cfg(windows)]
        cmd.creation_flags(CREATE_NO_WINDOW);

        let child = cmd
            .spawn()
            .map_err(|e| format!("không chạy được sonicdpi: {e}"))?;
        self.child = Some(child);
        Ok(())
    }

    pub fn stop(&mut self) {
        if let Some(mut c) = self.child.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }

    /// Doc vai dong cuoi cua log de hien khi loi.
    pub fn tail_log(&self, lines: usize) -> String {
        let Ok(text) = std::fs::read_to_string(&self.log_path) else {
            return String::new();
        };
        let all: Vec<&str> = text.lines().collect();
        let start = all.len().saturating_sub(lines);
        all[start..].join("\n")
    }
}

impl Drop for Supervisor {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Ghi log chan doan ra file de nguoi dung gui kem khi bao loi.
pub fn append_log(msg: &str) {
    let _ = std::fs::create_dir_all(work_dir());
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(work_dir().join("app.log"))
    {
        let _ = writeln!(f, "{msg}");
    }
}
