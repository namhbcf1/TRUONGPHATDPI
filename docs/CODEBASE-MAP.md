# Bản đồ Mã nguồn, Chức năng & Quy trình Test Nhanh — TRUONGPHATDPI Workspace

Tài liệu chuẩn cho **mọi agent và kỹ sư**: tra cứu chính xác vị trí file, hàm, luồng xử lý, đường dẫn dữ liệu runtime và **quy tắc chỉ test đúng chỗ vừa sửa** để tránh sửa nhầm và tránh tốn thời gian biên dịch lại toàn bộ.

---

## 1. Quy trình Build & Test Nhanh — Chỉ Test Đúng Chỗ Sửa (Bắt buộc)

### Vì sao KHÔNG được chạy `cargo test` trần hoặc build cả cụm?
1. **`cargo test` / `cargo build` bản debug trần bị nổ linker sau ~12 phút**: crate `deep_filter` khai báo `crate-type = ["cdylib", "rlib", "staticlib"]`. Ở chế độ debug (`opt-level = 0`), MinGW `ld.exe` phải xuất hơn `105.303` symbol vào `df.dll`, vượt trần `65.535` export ordinal của định dạng PE COFF Windows (`error: export ordinal too large`).
2. **`[profile.release]` trong `Cargo.toml` bật `lto = true` + `codegen-units = 1`**: mỗi lần link phát hành tốn ~3 phút. Nếu sửa mã mà gọi `cargo test --release` thẳng ngay từ đầu, hoặc sửa xong một chỗ nhỏ lại đi test toàn bộ 64 test + screenshot mọi tab, thời gian lặp bị nhân lên nhiều lần.
3. **`clean.ps1` xóa sạch `dpi-rust\target`**: Chỉ chạy `clean.ps1` **sau khi** đã kiểm chứng và chép xong bản phát hành vào `dist\`, nếu không lần test kế tiếp sẽ phải biên dịch lại toàn bộ cây crate phụ thuộc (`tract`, `eframe`, `rustls`, `windows`).

### Quy trình 3 bước tốc độ cao (Bắt buộc)

1. **Bước 1 — Kiểm tra biên dịch nhanh (`cargo check`, ~5–15 giây sau cache)**:
   Không link EXE/DLL, không chạy Fat LTO. Sửa xong dùng ngay để bắt lỗi kiểu, mượn biến (borrow checker), hàm thừa:
   ```powershell
   $env:PATH = "$env:USERPROFILE\mingw64\bin;$env:USERPROFILE\.cargo\bin;$env:PATH"
   Set-Location c:\Users\Administrator\Desktop\dpi-unblock\dpi-rust
   cargo check --tests
   ```

2. **Bước 2 — Chỉ chạy Unit Test đúng module/hàm vừa sửa (tắt LTO, ~10–20 giây)**:
   Bật tạm biến môi trường tắt LTO + tăng `codegen-units = 16` để không dính Fat LTO, và truyền **bộ lọc đúng phần đã sửa**:
   ```powershell
   $env:PATH = "$env:USERPROFILE\mingw64\bin;$env:USERPROFILE\.cargo\bin;$env:PATH"
   $env:CARGO_PROFILE_RELEASE_LTO = "false"
   $env:CARGO_PROFILE_RELEASE_CODEGEN_UNITS = "16"
   Set-Location c:\Users\Administrator\Desktop\dpi-unblock\dpi-rust
   cargo test --release --bin truongphatdpi <bo_loc_module_hoac_test>
   Remove-Item Env:CARGO_PROFILE_RELEASE_LTO, Env:CARGO_PROFILE_RELEASE_CODEGEN_UNITS -ErrorAction SilentlyContinue
   ```
   **Cấm**:
   - Không chạy `cargo test` không có `--release` (lỗi ordinal `df.dll`).
   - Không chạy `--target x86_64-pc-windows-gnu` cục bộ (máy đã mặc định target này; truyền thêm sẽ nhân đôi ~2.7 GB `target/`).
   - Không chạy test hoặc chụp ảnh các phân hệ **không đụng tới**.

3. **Bước 3 — Build phát hành cuối (`cargo build --release`) đúng 1 lần**:
   Chỉ khi Bước 1 và Bước 2 đã xanh toàn bộ chỗ sửa, chạy `cargo build --release` (giữ `lto = true` và `strip = true` để file gọn ~28 MB), chép sang `dist\TRUONGPHATDPI.exe`, kiểm chứng CLI/ảnh của đúng chỗ sửa, mở lại `--minimized`, rồi mới chạy `powershell -ExecutionPolicy Bypass -File c:/Users/Administrator/Desktop/dpi-unblock/clean.ps1`.

### Bảng ánh xạ "Sửa đâu → Chỉ test đúng đó"

| File / Phân hệ sửa | Lệnh kiểm tra nhanh mục tiêu | Ghi chú bắt buộc |
|---|---|---|
| `src/audio.rs` | `cargo test --release --bin truongphatdpi audio::tests::` + `--mic-test` | Chỉ test mic/DSP; có thể lọc sâu tới tên 1 hàm test khi đang tinh chỉnh DSP |
| `src/voice_test.rs` | `cargo test --release --bin truongphatdpi voice_test::tests::` | Thu thử 5s RAM + `ReprocessJob` |
| `src/audio_speaker.rs` | `cargo test --release --bin truongphatdpi audio_speaker::tests::` | Không đụng test mic/DPI |
| `src/cable.rs` | `cargo test --release --bin truongphatdpi cable::tests::` | Nhận diện PnP VB-CABLE |
| `src/fan/*` (`mod.rs`, `panel.rs`, `runtime.rs`, `Bridge.cs`, `Ec.cs`) | `cargo test --release --bin truongphatdpi fan::` (+ chụp `TRUONGPHAT_PAGE=fan` nếu sửa UI quạt) | Nếu sửa `Bridge.cs`/`Ec.cs` phải biên dịch lại `assets/fan-engine/Bridge.exe` và cập nhật `runtime.rs` trước khi build |
| `src/doh.rs`, `src/dns_proxy.rs` | `cargo test --release --bin truongphatdpi doh::tests::` + `--dns-test` | Kiểm tra DoH qua IP trực tiếp |
| `src/tls_split.rs`, `src/packet.rs` | `cargo test --release --bin truongphatdpi tls_split::tests::` + `--packet-test` | Kiểm tra tách ClientHello + IPv4/IPv6 |
| `src/updater.rs` | `cargo test --release --bin truongphatdpi updater::tests::` | Tải/kiểm tra release |
| `src/diagnostics.rs` | `cargo test --release --bin truongphatdpi diagnostics::` | Chỉ kiểm tra logic lọc & format sự kiện (không bắn report thật trừ khi test thủ công) |
| `src/app.rs` (giao diện) | `cargo test --release --bin truongphatdpi app::tests::` + `node C:/Users/Administrator/.agents/skills/anti-ai-design/scripts/audit-anti-ai.mjs c:/Users/Administrator/Desktop/dpi-unblock/dpi-rust/src --exclude hud/overlay.rs,hud/rtss.rs` + chụp `TRUONGPHAT_PAGE=steam\|audio\|fan` đúng tab vừa sửa | Chuyển `.bmp` sang `.png`, soi bằng `read_file`, xóa `.bmp` |

### Lưu ý khi gọi `truongphatdpi.exe` từ PowerShell 5.1
- Vì `src/main.rs` đặt `#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]`, gõ `& $exe ...` trong PowerShell sẽ trả về bất đồng bộ trước khi `--mic-test` hoặc chụp ảnh xong.
- Luôn dùng:
  ```powershell
  Start-Process -FilePath $exe -ArgumentList "--mic-test" -Wait -PassThru -RedirectStandardOutput $out -RedirectStandardError $err
  ```
- Chế độ chụp ảnh: đặt `TRUONGPHAT_PAGE=steam|audio|fan`, `TRUONGPHAT_SCREENSHOT=<duong_dan.bmp>`, `TRUONGPHAT_PROMO=0`, `TRUONGPHAT_AUTOON=0` rồi gọi `Start-Process -Wait -PassThru`. Code trong `src/main.rs` đã tự bỏ qua kiểm tra single-instance khi có `TRUONGPHAT_SCREENSHOT`.

---

## 2. Bản đồ Kiến trúc & Chức năng `dpi-rust` (`dist\TRUONGPHATDPI.exe`)

### 2.1. Khởi động, CLI & Phóng quyền — `src/main.rs`, `src/elevate.rs`, `src/autostart.rs`
- **`src/main.rs`**:
  - `main()`, `run()`: cài `elevate::install_panic_hook()` trước tiên; xử lý cờ CLI: `--version` / `-V`, `--selftest`, `--packet-test`, `--mic-test`, `--run [--seconds N]`, `--probe [domain]`, `--dns-test [domain]`, `--install-startup`, `--uninstall-startup`, `--startup-status`, `--autostart`, `--minimized`, `--check-update`, `--apply-update <exe>`, `--extract`.
  - Ép UAC Administrator qua `elevate::is_admin()` + `elevate::elevate()` (bắt buộc cho WinDivert & EC/PawnIO).
  - Bảo vệ single-instance (bỏ qua khi có `TRUONGPHAT_SCREENSHOT`), khởi tạo `diagnostics::init()`, `tray::start()`, mở `eframe::run_native` kích thước mặc định `1020x640` (tối thiểu `760x540`).
- **`src/elevate.rs`**:
  - `is_admin()`, `elevate()` (`ShellExecuteW` với `"runas"`), `message_box(...)`, `log(msg)` (ghi `%LOCALAPPDATA%\TRUONGPHATTOOL\app.log`), `install_panic_hook()` (bắt panic cho `panic = "abort"` + đẩy `diagnostics::capture_detail(Code::Panic, line, msg)`).
- **`src/autostart.rs`**:
  - `install()`, `install_task()` (`schtasks /Create /SC ONLOGON /RL HIGHEST`), dự phòng `install_run_key()` (`HKCU\Software\Microsoft\Windows\CurrentVersion\Run`), `repair_if_needed()`, `status()`.

### 2.2. Giao diện chính, Khay hệ thống & Cập nhật — `src/app.rs`, `src/tray.rs`, `src/updater.rs`
- **`src/app.rs`**:
  - Giao diện kỹ thuật **Graphite** (`DECK` `#121315`, `WELL` `#141517`, `BG` `#18191B`, `PANEL` `#1F2023`, `ACCENT` `#589DF6`, `ACCENT_FILL` `#2B6CB0`), 3 tab: `Page::Steam` (`draw_dpi_page`), `Page::Audio` (`draw_audio_page`), `Page::Fan` (`FanDeck::show`).
  - Biến môi trường UI/test: `TRUONGPHAT_PAGE`, `TRUONGPHAT_SCREENSHOT`, `TRUONGPHAT_SCROLL`, `TRUONGPHAT_PROMO`, `TRUONGPHAT_AUTOON`, `TRUONGPHAT_MINIMIZED`, `TRUONGPHAT_NO_AUTOUPDATE`, `TRUONGPHAT_FRAMELOG`.
  - Bắt buộc tuân thủ `anti-ai-design`: bo góc điều khiển `RADIUS_CTRL = 3.0` (`<= 4px`), tối đa 1 nút `ACCENT_FILL` mỗi khung, không dùng `·` (`\u{00B7}`), ` — `, `→`, hoặc emoji trong chuỗi UI; mọi `ComboBox` chọn tên thiết bị dùng `.truncate()` trong `audio_combo` để không đẩy tràn cột.
  - Chu kỳ `request_repaint_after`: `1200 ms` (ẩn khay), `25 ms` (đang chờ chụp), `33 ms` (30 FPS khi ở tab Âm thanh / probe / thu-phát thử), `120 ms` (đang tải update), `400 ms` (khi dịch vụ chạy ở tab khác), `700 ms` (khi rảnh).
  - Thành phần tab Âm thanh trong `App`: `draw_speaker_card`, `draw_mic_card`, `draw_voice_test_card`, `draw_voice_test`, `PeakHold` (giữ đỉnh 1.2s + đèn `CLIP` 1.8s), `db_meter_pro`, `denoise_strip`, `draw_waveform_compare`, `sync_mic_probe`, `toggle_live_monitor`, `resolve_monitor_speaker`, `trigger_voice_reprocess`, `rebind_audio_settings`, `routes_collide`.
- **`src/tray.rs`**:
  - `Tray`, `TrayEvent`: chạy cửa sổ ẩn + `Shell_NotifyIconW` trên thread Win32 riêng để không đụng `eframe` event loop; ẩn cửa sổ bằng thu nhỏ + `WS_EX_TOOLWINDOW` (tránh `eframe/glow` ăn 100% CPU); tự đăng ký lại khi nhận `TaskbarCreated`.
- **`src/updater.rs`**:
  - `check(timeout)`: kiểm tra bản mới trên `namhbcf1/TRUONGPHATDPI` bằng HTTP 302 redirect của `github.com` trước (né giới hạn 60 req/h của `api.github.com`), dự phòng GitHub API JSON.
  - `download_with_progress`: tải về `%LOCALAPPDATA%\TRUONGPHATTOOL\update\TRUONGPHATDPI-<ver>.exe.tmp`, xác thực dung lượng và header `MZ`.
  - `install_and_restart_ext` / `install_and_restart`: chỉ chạy khi engine đã tắt; tạo script nền hoán đổi `.exe` -> khởi động lại.

### 2.3. Hệ thống Âm thanh, Khử ồn AI & Chia loa — `src/audio.rs`, `src/voice_test.rs`, `src/audio_speaker.rs`, `src/cable.rs`
- **`src/audio.rs`**:
  - Chuẩn xử lý nội bộ **48 kHz (`SR`), block 480 mẫu (`FRAME` = 10 ms)** dùng **DeepFilterNet 3** (`create_df_model`, `cached_df_params`).
  - **Phân hóa 4 chế độ (`MicPreset` + `apply_preset_to_df`)**:
    - `Quiet` (`atten=14 dB`, `pf_beta=0.0`, `min_thresh=-15.0`, `max_erb=28.0`, `max_df=18.0`)
    - `Balanced` (`atten=28 dB`, `pf_beta=0.0`, `min_thresh=-13.0`, `max_erb=32.0`, `max_df=24.0`)
    - `Keyboard` (`atten=48 dB`, `pf_beta=0.010`, `min_thresh=-10.0`, `max_erb=35.0`, `max_df=30.0`, kèm `apply_keyboard_transient_guard` dìm xung gõ phím attack 8 mẫu khi `lsnr < 1.5`)
    - `Noisy` (`atten=85 dB`, `pf_beta=0.022`, `min_thresh=-8.0`, `max_erb=100.0`, `max_df=100.0`)
  - **Chuỗi `VoiceChain`**: `Biquad` HPF bậc 2 (`Warm` 75 Hz / `Natural` 85 Hz / `Bright` 95 Hz) → EQ **Màu giọng** (`VoiceTone`: `Natural`, `Warm`, `Bright`) → **Noise Gate** (`NoiseGate`: `Off`, `Light`, `Medium`, `Strong`, xét cả RMS + LSNR) → **Cân bằng giọng** (`VoiceLeveler`: `Off`, `Gentle`, `Broadcast` compressor + makeup + limiter `-0.5 dBFS`) → độ lợi dB mượt không click (`gain_lin_cur`).
  - **Tách kênh & chọn thiết bị**: `ChannelDownmixer` (`MicChannelMode`: `Auto`, `LeftOnly`, `RightOnly`, `SumMono`) cứu mất `-6 dB` ở mic 1 kênh / triệt pha khi ngược cực L/R; `same_device_name` + `normalize_device_key` xử lý đổi số PnP `(2- ...)`.
  - **WASAPI & Windows**: `try_open_wasapi_mic_once` ưu tiên `EventsShared` T1 + `MmcssGuard` (`avrt.dll` `Pro Audio`) + đánh thức `unpark()` cho luồng consumer; tự kiểm tra/cấp quyền `NonPackaged` Registry cho `truongphatdpi.exe`; hot-plug chuyển tạm sang mic dự phòng (`health = 4`) và tự quay lại mic chính khi cắm USB lại; `MicInputProbe` đo mức vào lúc chưa chạy; `MicRouter::set_live_monitor` nghe trực tiếp qua tai nghe/loa thật (cấm VB-CABLE và cổng đích mic).
  - **`AudioSettings`**: Lưu tại `%LOCALAPPDATA%\TRUONGPHATTOOL\audio.json`. Quan trọng: `mic_gain_db` trong `Default` **phải là `None`** để `#[serde(default)]` khi đọc file JSON cũ có `mic_gain_pct` tự quy đổi sang dB qua `effective_mic_gain_db()`.
- **`src/voice_test.rs`**:
  - Thu mẫu 5 giây hoàn toàn trong RAM: `CaptureJob::start(mic_name, params, channel_mode)` phát progress và mức RMS/Peak trực tiếp, tạo `VoiceTake { raw: Arc<Vec<f32>>, cleaned, raw_env, clean_env (WAVEFORM_BINS=96), avg_nr_db, params }`.
  - `ReprocessJob` + `enhance_with_params`: khi người dùng đổi cấu hình lọc/EQ/gate/gain mà chưa cần thu lại, xử lý lại ngay từ `take.raw`.
  - `TestPlayer::play_on`: phát lại bản Gốc (`raw`) hoặc Bản sạch (`cleaned`) ra loa thật (tránh `cable::destination`), trả `playback_progress()`.
- **`src/audio_speaker.rs`**:
  - `Splitter`: WASAPI loopback thu từ `speaker_source` + `MmcssGuard::enter()`, ITU downmix đa kênh (3ch/4ch/5.1/7.1) về stereo, tính `SpeakerMeters` (`level_db`, `peak_db`, `src_rate`, `src_channels`, `health`), `SilenceTracker` chèn keepalive khi im lặng, chia ra tới 8 `Sink` qua `Resampler` + tự phục hồi kết nối, `build_output` có dung sai 40 ms khi buffer cạn thoáng qua, báo lỗi thực qua `diagnostics::flag_output_stream_error`.
- **`src/cable.rs`**:
  - Nhúng `assets/VBCABLE_Driver_Pack46.zip`; `install()` giải nén và chạy bộ cài chính chủ với quyền Admin; `source()` (`CABLE Output`) và `destination()` (`CABLE Input`) chuẩn hóa tiền tố PnP `(N- VB-Audio Virtual Cable)`.

### 2.4. Hệ thống Gỡ chặn DPI Steam — `src/session.rs`, `src/dns_proxy.rs`, `src/doh.rs`, `src/tls_split.rs`, `src/packet.rs`, `src/driver.rs`, `src/windivert.rs`, `src/domains.rs`, `src/steam.rs`, `src/supervisor.rs`
- **`src/session.rs`**: `Session::start()`, `is_alive()`, `restart_engine()`, `stop()`, `warmup_names()`. Điều phối `driver::prepare()` → `WinDivertLib::global()` → `DnsProxy::start` → `TlsSplitter::start` → `steam::flush_dns()` → `dns_proxy::warm_cache`.
- **`src/driver.rs` & `src/windivert.rs`**: Chép `WinDivert64.dll` + `.sys` vào `%LOCALAPPDATA%\TRUONGPHATTOOL\windivert`; sửa `ImagePath` service nếu trỏ vào `%TEMP%`/`_MEI` (cấm `sc delete` vì gây WinError `1058`); `WinDivertLib` nạp động qua `LoadLibraryW`, đọc struct `Address` (80 byte).
- **`src/dns_proxy.rs` & `src/doh.rs`**:
  - Filter `DNS_FILTER` (`udp.DstPort == 53`), luồng `dns_recv_loop` nhận truy vấn, cache khóa `(qname, qtype, qclass)` (`Cache`), log tùy chọn qua `TRUONGPHAT_DNSLOG=1`, gửi câu trả lời qua duy nhất luồng `dns_send_loop` (`swap_direction`).
  - `doh.rs` gửi POST DoH bằng `rustls` thẳng tới IP (`1.1.1.1`, `1.0.0.1`, `8.8.8.8`, `8.8.4.4`, `9.9.9.9`), **bắt buộc dùng `Connection: close`** (keep-alive từng gây lỗi đọc lệch TLS dẫn tới `DNS_PROBE_FINISHED_BAD_CONFIG`), kiểm tra phản hồi qua `extract_body`.
- **`src/tls_split.rs` & `src/packet.rs`**:
  - Filter `TLS_FILTER` (`tcp.DstPort == 443`, `Payload[0] == 0x16`, `Payload[5] == 0x01`) chỉ kéo ClientHello từ kernel, không chạm UDP game/voice.
  - `tls_loop` dùng `extract_sni` khớp 18 hậu tố Steam (`STEAM_SUFFIXES`), gọi `packet.rs` tách ClientHello tại `split_pos = 1` rồi inject với `FLAG_IMPOSTOR` (hỗ trợ cả IPv4 options và IPv6 extension headers).
- **`src/domains.rs` & `src/steam.rs`**: Chẩn đoán 37 tên miền Steam (`DOMAINS`, `check_all()`, `Report`) chia 4 nhóm `Core`/`Community`/`Cdn`/`Optional`; `steam.rs` mở Steam nếu chưa chạy (cấm `taskkill` Steam đang chạy).
- **`src/supervisor.rs`**: Wrapper `sonicdpi.exe` cũ (`#![allow(dead_code)]`, dùng cho `--extract`; đường chạy chính của `Session` dùng `tls_split.rs`).

### 2.5. Điều khiển Quạt & Cảm biến Phần cứng — `src/fan/`
- **`src/fan/runtime.rs`**: Nhúng 27 tệp từ `assets/fan-engine/` (`.NET Framework 4.8`, `LibreHardwareMonitorLib 0.9.6`, `BlackSharp`, `LpcACPIEC.bin`, `Bridge.exe`) và giải nén ra `C:\Program Files\TRUONGPHATDPI\FanDeck\2d0691698f13f905`. Mọi chỉnh sửa `Bridge.cs`/`Ec.cs` phải biên dịch lại `Bridge.exe` và cập nhật `assets/fan-engine` + tên thư mục phiên bản trong `runtime.rs`.
- **`src/fan/mod.rs` & `src/fan/panel.rs`**: `FanDeck::start()` đồng bộ profile từ xa (`sync_remote_fan_profiles`), spawn `Bridge.exe`, giao tiếp pipe text (`SYS`, `SENS`, `TACH`, `TACH_GPU`, `FAN`, `BEGIN..END`), duy trì watchdog `PING`, áp dụng đường cong nhiệt (`CurvePreset`, `eval_curve`, hysteresis 2s tăng / 4s giảm), xuất `fan::telemetry()`, và vẽ giao diện Graphite (`panel.rs`).
- **`src/fan/Bridge.cs` & `src/fan/Ec.cs`**: `Bridge.exe` quét CPU/GPU/SuperIO/RAM, điều khiển ASUS WMI (`AsusAtkWmi_WMNB`), Lenovo WMI (`LENOVO_GAMEZONE_DATA`), SuperIO/GPU PWM (tự nhả về Auto khi `>= 80 °C` hoặc mất watchdog 6s), và MSI EC trực tiếp (`Ec`: cổng ACPI `0x62/0x66` qua `PawnIOLib.dll`, đọc profile từ `%LOCALAPPDATA%\TRUONGPHATTOOL\fan-profiles.json`, hỗ trợ 1 & 2 quạt + Cooler Boost).

### 2.6. Chẩn đoán & Sổ lỗi — `src/diagnostics.rs`, `diagnostics/`
- **`src/diagnostics.rs`**: `Code` (`panic`, `startup`, `admin`, `driver`, `dns`, `engine_start`, `engine_exit`, `engine_recovery`, `mic`, `mic_stream`, `output_stream`, `denoise`, `speaker`, `cable`, `fan`, `heartbeat`, `update_check`, `update_download`, `update_apply`, `test`). Mặc định opt-in tắt (`config.json`); thu thập phần cứng (`specs()`, không gửi serial); khử trùng lặp mỗi `(code, line)` trong 600s; `flag_mic_stream_error` / `flag_output_stream_error` bỏ qua lỗi rút thiết bị hoặc exclusive-mode qua `is_user_or_exclusive_audio_err` rồi gửi về Worker kèm `detail` (tối đa 240 ký tự).
- **`diagnostics/`**: Cloudflare Worker (`worker.mjs`, `api.mjs`, `panel.html`, D1 `schema.sql` / `migrate*.sql`, test `test.mjs`). Hỗ trợ `/v1/events`, `/v1/fan-profiles`, `/api/overview?days=1|7|30`, và trang quản trị tại `https://truongphatdpi-reports.bangachieu2.workers.dev/`.

---

## 3. Đường dẫn Dữ liệu Runtime & Bẫy Kỹ thuật Cấm Lặp Lại

### Dữ liệu trên máy người dùng
- `%LOCALAPPDATA%\TRUONGPHATTOOL\app.log`: Log khởi động, UAC, audio, DNS, cập nhật, panic.
- `%LOCALAPPDATA%\TRUONGPHATTOOL\audio.json`: Cấu hình thiết bị, DSP (`preset`, `voice_tone`, `voice_leveler`, `channel_mode`, `mic_gain_db`, `noise_gate`, `auto_start_*`), speaker gain.
- `%LOCALAPPDATA%\TRUONGPHATTOOL\config.json` & `install_id`: Trạng thái opt-in báo lỗi & định danh ẩn danh ngẫu nhiên.
- `%LOCALAPPDATA%\TRUONGPHATTOOL\fan-profiles.json`: Cache profile quạt MSI EC tải từ `/v1/fan-profiles`.
- `%LOCALAPPDATA%\TRUONGPHATTOOL\windivert\` & `update\`: Driver WinDivert cố định và file tải tự cập nhật.
- `C:\Program Files\TRUONGPHATDPI\FanDeck\2d0691698f13f905\`: Bộ giải nén runtime của `Bridge.exe`.

### Các bẫy kỹ thuật đã từng vấp (cấm lặp lại)
1. **`#[serde(default)]` trên `Option<f32>`**: Không đặt mặc định là `Some(0.0)` nếu muốn kế thừa trường cũ (`mic_gain_pct`) từ JSON phiên bản trước — luôn để `Default` là `None`.
2. **`egui::ComboBox` không gọi `.truncate()`**: Chuỗi tên thiết bị dài sẽ ép `Frame` cột phải mở rộng quá chiều rộng cửa sổ và cắt mất nút bên phải.
3. **`windows_subsystem = "windows"`**: Không bao giờ đo kết quả/chụp ảnh bằng `& $exe` trực tiếp trong PowerShell 5.1; luôn dùng `Start-Process -Wait -PassThru`.
4. **Hàm kiểm thử âm thanh / quạt không có `Connection: close` ở DoH**: DoH bắt buộc đóng TCP sau mỗi truy vấn; tốc độ nằm ở `dns_proxy.rs` cache, không tái dùng HTTP/1.1 connection.
5. **Tác động tới `target/`**: Không bao giờ chạy `cargo build/test` debug trần, và không truyền `--target x86_64-pc-windows-gnu` thừa ở local.
