# Third-party components

Repo này phát hành theo **MIT** (xem `LICENSE`). Các thành phần đi kèm:

| Thành phần | Nguồn | Giấy phép | Cách dùng |
|---|---|---|---|
| SonicDPI engine (`assets/sonicdpi.exe`) | https://github.com/by-sonic/sonicdpi | MIT OR Apache-2.0 | Chạy như tiến trình con; đã vá 1 lỗi biên (xem `patches/`) |
| WinDivert 2.2.2 (`assets/WinDivert.dll`, `assets/WinDivert64.sys`) | https://github.com/basil00/WinDivert | LGPL-3.0 | Nạp động qua `LoadLibraryW` (không static link), driver chép ra `%LOCALAPPDATA%` |
| egui / eframe | https://github.com/emilk/egui | MIT OR Apache-2.0 | GUI |
| rustls, webpki-roots | https://github.com/rustls/rustls | Apache-2.0 OR ISC OR MIT | DoH client |
| libloading, winreg, image | crates.io | MIT/Apache-2.0 | Nạp DLL, đọc registry, icon |

## Ghi chú về LGPL (WinDivert)

WinDivert được **đóng gói động**: EXE gọi `WinDivert.dll` qua `LoadLibraryW`
lúc chạy, không liên kết tĩnh, không nhúng mã nguồn. Người dùng có thể thay
`WinDivert.dll`/`WinDivert64.sys` bằng bản khác trong
`%LOCALAPPDATA%\TRUONGPHATTOOL\windivert\` mà không cần build lại EXE.

## Ghi chú về SonicDPI

`assets/sonicdpi.exe` là bản build từ upstream commit gốc, **có một bản vá**
trong `patches/sonicdpi-tls-bounds.patch` (chống panic khi ClientHello ≥ MSS).
Khi cập nhật upstream: áp patch → `cargo build --release -p sonicdpi` trong
repo upstream → chép `target/release/sonicdpi.exe` vào `assets/`.
