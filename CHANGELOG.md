# Changelog

Mọi thay đổi đáng chú ý ghi ở đây. Định dạng theo
[Keep a Changelog](https://keepachangelog.com/vi/1.1.0/), phiên bản theo
[SemVer](https://semver.org/lang/vi/).

## [1.3.4] — 2026-12-15

- Đại tu lõi DSP Micro (`VoiceChain`): phân hóa 4 chế độ khử ồn DeepFilterNet 3 (tắt post-filter khi giọng sạch, dập xung gõ phím ở chế độ Bàn phím cơ), thay Pre-AGC gây méo bằng lọc thông cao bậc 2, EQ màu giọng (`Tự nhiên` / `Ấm & Đầy` / `Sáng & Rõ chữ`), cân bằng giọng Compressor + Limiter chống vỡ tiếng, cổng cắt ồn bám LSNR không nuốt chữ, chọn kênh thông minh chống tụt `-6 dB`/ngược pha.
- Giảm độ trễ WASAPI: ưu tiên `EventsShared` đánh thức tức thì, gắn ưu tiên thời gian thực MMCSS (`Pro Audio`), đánh thức luồng DSP trực tiếp, sửa lỗi khựng 27 ms khi thiếu đệm phát và mở rộng tự động cấp quyền microphone trong Windows Registry.
- Thêm kiểm âm trực tiếp (`Nghe trực tiếp` + nút `Bỏ lọc (Gốc)` A/B tức thì), đo tín hiệu mic ngay cả khi chưa chạy (`MicInputProbe`), tự chuyển mic dự phòng khi rút USB mic và tự phục hồi khi cắm lại, tùy chọn tự chạy Mic / Chia loa khi mở app, nâng cấp Thu thử 5 giây có sóng âm 96 cột và tự tái xử lý bản thu khi đổi thông số.
- Thiết kế lại tab Âm thanh chuẩn kỹ thuật Graphite 30 FPS với đồng hồ Peak Hold + báo Clip, thanh mức khử ồn AI (NR dB, Cổng, SNR), thông số luồng thực tế và kèm chi tiết lỗi thực cho `MIC_ERROR` / `OUT_ERROR`.

## [1.1.6] — 2026-12-13

- Gửi kèm cấu hình máy (`model`, `board`, `cpu`, `gpu`, `ram`, `ec_fw`, `fan_mode`, nhiệt độ, RPM) trong báo lỗi và nhịp `heartbeat` lên Cloudflare, kèm tab **Phần cứng & Quạt** và quản lý profile từ xa.
- Mở rộng điều khiển quạt: hỗ trợ MSI EC 1 & 2 quạt, WMI cho ASUS & Lenovo, đồng bộ profile từ xa, và đường cong quạt theo nhiệt độ có hysteresis.

## [1.1.5] — 2026-12-13

- Sửa lỗi nối mẫu có thể gây rè mic, làm mượt âm lượng và dùng chung bộ lọc cho nghe thử và phát trực tiếp.
- Giữ cửa sổ trên thanh tác vụ khi chuyển ứng dụng. Chỉ nút **−** thu xuống khay. **X** và **Alt+F4** thoát hẳn.
- Thêm báo lỗi tự nguyện, mặc định tắt. Có thể xem thống kê tổng hợp trong sổ lỗi.

## [1.1.4] — 2026-12-13

- Thêm bộ cài VB-CABLE tiêu chuẩn để đưa tiếng mic đã lọc vào TikTok LIVE Studio.
- Thêm nút chọn CABLE Input làm đích và chặn vòng lặp với CABLE Output.
- Dọn mã và tài nguyên không còn dùng.

## [1.1.2] — 2026-12-11

### Giao diện
- Thanh tiêu đề chuẩn Windows: **nút thu nhỏ (–) nằm cạnh nút đóng (X)**; bỏ nút
  phóng to. Cả hai đều đưa cửa sổ xuống khay, không thoát app.
- Bố cục lại theo `DESIGN-PLAN.md`: header thương hiệu, tab dạng pill, nền chuyển
  sắc, card bo 14 px có viền và đường sáng, nút BẬT/TẮT 2 tầng màu có bóng đổ.
- Badge trạng thái dạng viên thuốc, thông báo lỗi trong hộp đỏ nhạt.
- Chấm trạng thái có vòng tròn + lõi, nhịp dọc 18 pt.
- Nút BẬT dùng được bằng bàn phím (Tab + Space/Enter) và có vòng focus.
- Sửa viền trắng của cửa sổ khay trong ảnh chụp (WM_PAINT không để Windows vẽ nền sáng).

## [1.1.1] — 2026-12-11

### Thêm
- Nút **Thu nhỏ xuống khay** để ẩn cửa sổ và mở lại từ icon khay.
- Định tuyến mic thêm/xoá cổng đích linh hoạt (tối đa 8), không khóa cứng ba ô.
- Thu thử mic 5 giây, nghe A/B bản Raw và bản DeepFilterNet đã khử ồn; bản thu chỉ nằm trong RAM.

### Sửa
- Chọn mic mặc định Windows làm mic nguồn ban đầu; loa nguồn tiếp tục lấy thiết bị phát mặc định.
- Nạp DeepFilterNet trước khi báo mic bắt đầu, và báo lỗi rõ nếu model không nạp được.

## [1.1.0] — 2026-12-11

### Thêm
- Tích hợp trang Âm thanh vào TRUONGPHATDPI: chia loa nguồn ra nhiều loa/capture card, định tuyến mic đã khử ồn tới tối đa ba cổng, preset tiếng Việt và nút chạy/dừng riêng.
- Khử ồn DeepFilterNet 3 chạy offline; không tự đổi mic mặc định Windows.
- DPI và audio chạy độc lập: bật/tắt một bên không làm dừng bên còn lại.

### Ghi chú phát hành
- Bản Windows x64 có model DeepFilterNet nhúng nên dung lượng tăng đáng kể so với v1.0.8.
- Tự động cập nhật tiếp tục dùng GitHub Releases và tên asset `TRUONGPHATDPI.exe`.

## [1.0.8] — 2026-12-10

### Sửa
- **Tốn 100% CPU khi cửa sổ ẩn**: khi cửa sổ ở trạng thái invisible,
  eframe/glow quay vòng vẽ liên tục. Đo trên máy: ẩn = 100% một nhân, thu nhỏ
  = 0,4%. Nay "xuống khay" = **thu nhỏ + WS_EX_TOOLWINDOW** (không có nút
  taskbar) thay vì ẩn hẳn.
- Giảm nhịp vẽ khi rảnh (700 ms) và khi đang bật (400 ms). Đo lại: **0,3-0,9%
  một nhân** khi đang bật, **~0%** khi nằm trong khay (trước: 14-100%).
- Bỏ nút taskbar (chỉ còn icon khay) nhưng vẫn giữ nguyên hành vi menu khay.

## [1.0.7] — 2026-12-10

### Thêm
- **Icon khay hệ thống (system tray)**, tự viết bằng Win32 (không thêm crate):
  bấm **X** hoặc **thu nhỏ** → ẩn xuống khay, **engine vẫn chạy**; menu chuột
  phải gồm Mở · Bật/Tắt gỡ chặn · Kiểm tra cập nhật · Thoát; nhấp đôi = mở;
  tooltip hiện trạng thái; tự đăng ký lại khi Explorer restart
  (`TaskbarCreated`).

### Sửa (rà soát trường hợp biên)
- Lệnh từ khay bị kẹt khi app rảnh (egui không vẽ lại) → đánh thức mỗi 300 ms.
- Bấm BẬT lúc đang bận bị bỏ → `pending_start`, tự chạy khi rảnh.
- Hai bản chạy cùng lúc → kiểm tra thêm cửa sổ `TRUONGPHATDPI`, không chỉ mutex.
- Cập nhật khi engine đang chạy → tạm dừng engine rồi cập nhật.
- DoH chết → dựng lại cả phiên (trước chỉ restart `sonicdpi`).
- Tải bản mới hỏng → kiểm tra header `MZ` + kích thước tối thiểu.
- EXE bị di chuyển → tự sửa đường dẫn trong Scheduled Task / Run key.

## [1.0.6] — 2026-12-10

### Sửa
- Ghi log khi đã là bản mới nhất (phục vụ chẩn đoán cập nhật).

## [1.0.5] — 2026-12-10

### Sửa
- **Tự cập nhật bị chặn bởi tự bật engine**: app mở lên bật engine ngay, mà
  bản mới chỉ được áp dụng khi engine TẮT ⇒ bản mới không bao giờ lên. Nay
  app **chờ kiểm tra/tải cập nhật xong** rồi mới tự bật engine; nếu có bản mới
  thì cập nhật trước, mở lại, rồi mới bật engine ở bản mới.

## [1.0.4] — 2026-12-10

### Sửa
- **Bật engine xong vẫn "Connection refused"**: Windows DNS Client còn giữ
  địa chỉ độc (`127.0.0.1` / `::1`) đã học trước khi bật, và DoH chỉ trả lời
  khi có truy vấn mới. Nay `Session::start` tự `ipconfig /flushdns` ngay sau
  khi DoH chạy. Đo thực tế: trước khi bật `store -> ::1`, sau khi bật
  `store -> 23.15.142.182`, `HTTP 200` — không cần thao tác tay.

## [1.0.3] — 2026-12-10

### Thêm
- **Tự bật engine khi mở app** (không cần bấm BẬT). Tắt: `TRUONGPHAT_AUTOON=0`.
- **Chạy cùng Windows**: `--install-startup` tạo Scheduled Task ONLOGON với
  `RunLevel=HighestAvailable` (không hiện UAC mỗi lần đăng nhập); nếu môi
  trường chặn task thì tự lùi về `HKCU\...\Run`.
  Gỡ: `--uninstall-startup`. Xem trạng thái: `--startup-status`.
- `--autostart`: chế độ do Windows khởi động — bật engine ngay, **không** mở
  trang promo, **không** mở Chrome.
- **Single-instance** bằng named mutex: mở 2 lần không sinh 2 engine cùng mở
  WinDivert (lỗi cũ: hai engine tách ClientHello chồng nhau làm hỏng TLS).

## [1.0.2] — 2026-12-10

### Thêm
- **Tự cập nhật qua GitHub Releases**: kiểm tra lúc mở app + mỗi 6 giờ, tải
  ngầm asset `.exe`, áp dụng khi engine TẮT (ghi `update.cmd`, đổi file, mở
  lại). Tắt bằng `TRUONGPHAT_NO_AUTOUPDATE=1`.
- CLI `--check-update`, `--apply-update <file>`.
- `scripts/bump-version.ps1`: sửa `Cargo.toml` + `assets/app.rc` một lần.
- GitHub Actions: build Windows (MinGW) + tạo Release khi push tag `v*`.

## [1.0.1] — 2026-12-10

### Sửa
- Bản build đầu tiên phát hành trên GitHub (chưa có tự cập nhật).

## [1.0.0] — 2026-12-10

### Thêm
- Bản Rust đầu tiên: một EXE 6,8 MB, không cần cài gì (thay bản Python 39,5 MB).
- GUI egui (theme tối, font Segoe UI để hiện đủ dấu tiếng Việt), nút BẬT/TẮT.
- DoH tự viết (`doh.rs`) + WinDivert filter `udp/53` chống đầu độc DNS.
- Profile Steam cho SonicDPI (`assets/steam.toml`), tách ClientHello tại
  `split_pos = 1` cho toàn bộ tên miền Steam.
- Kiểm tra 37 tên miền Steam, 4 nhóm, chạy song song 4 luồng.
- Chế độ dòng lệnh: `--selftest`, `--run`, `--probe`, `--dns-test`,
  `--packet-test`, `--extract`, `--version`.

### Sửa
- **Cache DNS khoá theo tên** → truy vấn AAAA nhận bản trả lời A → Windows DNS
  Client trả `WSANO_RECOVERY` (11003) cho mọi tên miền. Nay khoá cache gồm
  `(tên, QTYPE, QCLASS)`.
- **`--selftest` FAIL giả**: bản cũ chỉ bật SonicDPI, không bật DoH. Nay mở cả
  `Session`, flush DNS, kiểm 37 tên miền rồi `GET /` HTTPS thật.
- **Engine panic `tls.rs:70` khi ClientHello ≥ 1440 byte** (`index out of
  bounds: the len is 1440 but the index is 1440`) → tiến trình sonicdpi chết
  giữa phiên, Steam mất kết nối. Đã vá engine (`patches/`) + thêm watchdog tự
  khởi động lại engine trong GUI.
- Build lại trên máy mới bị mất icon/version info (build script dùng cache cũ).

### Tối ưu
- DoH thi chạy Cloudflare + Google song song (ai về trước thắng).
- Prefetch A↔AAAA song song, phát trước khi chờ câu trả lời của chính mình.
- Làm ấm cache 40 host Steam khi bật engine; TTL cache 120 s → 600 s.
- Kết quả: DNS tên miền mới 397 ms → 196 ms (median); host Steam đã làm ấm
  ~550 ms → ~5 ms; `--selftest` bước kiểm 37 tên miền 16,5 s → 2,3 s.
