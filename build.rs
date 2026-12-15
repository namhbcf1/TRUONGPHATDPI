//! Build script: nhung ICON + THONG TIN PHIEN BAN vao EXE.
//!
//! KHONG nhung manifest o day. Ly do:
//!     rustc tu nhung mot manifest mac dinh (requestedExecutionLevel =
//!     asInvoker). Neu ta nhung them manifest rieng, linker GNU bao:
//!
//!         .rsrc merge failure: multiple non-default manifests
//!
//!     va trong EXE co CA HAI; Windows co the chon cai asInvoker -> UAC khong
//!     hien. Cach dung: de app tu xin quyen luc chay bang
//!     ShellExecuteW("runas") trong `elevate.rs` (giong ban Python).
//!
//! Icon va VERSIONINFO thi khong xung dot, cu nhung binh thuong.

use std::path::PathBuf;
use std::process::Command;

fn main() {
    let manifest_dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let out_dir = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let assets = manifest_dir.join("assets");

    // Chi chay windres tren Windows
    if !cfg!(target_os = "windows") {
        return;
    }

    let obj_path = out_dir.join("app_res.o");

    match find_windres() {
        Some(wr) => {
            let status = Command::new(&wr)
                .arg("-I")
                .arg(&assets)
                .arg("-O")
                .arg("coff")
                .arg("-o")
                .arg(&obj_path)
                .arg(assets.join("app.rc"))
                .status();

            match status {
                Ok(s) if s.success() => {
                    println!("cargo:rustc-link-arg={}", obj_path.display());
                }
                _ => println!(
                    "cargo:warning=icon/version: windres thất bại — EXE không có icon"
                ),
            }
        }
        None => {
            println!("cargo:warning=icon/version: không thấy windres.exe — bỏ qua icon")
        }
    }

    println!("cargo:rerun-if-changed=assets/app.rc");
    println!("cargo:rerun-if-changed=assets/dpi.ico");
    println!("cargo:rerun-if-changed=assets/sonicdpi.exe");
    println!("cargo:rerun-if-changed=assets/WinDivert.dll");
    println!("cargo:rerun-if-changed=assets/WinDivert64.sys");
    println!("cargo:rerun-if-changed=assets/steam.toml");
    println!("cargo:rerun-if-changed=assets/fan-engine/Bridge.exe");
}

fn find_windres() -> Option<PathBuf> {
    // 1. Canh gcc trong PATH
    if let Ok(path) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path) {
            let c = dir.join("windres.exe");
            if c.exists() {
                return Some(c);
            }
        }
    }
    // 2. Thu muc MinGW pho bien
    for base in [r"C:\mingw64\bin\windres.exe", r"C:\msys64\mingw64\bin\windres.exe"] {
        let p = PathBuf::from(base);
        if p.exists() {
            return Some(p);
        }
    }
    if let Ok(home) = std::env::var("USERPROFILE") {
        let p = PathBuf::from(home).join("mingw64").join("bin").join("windres.exe");
        if p.exists() {
            return Some(p);
        }
    }
    None
}
