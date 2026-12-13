# TRUONGPHATDPI — bản Rust

Gỡ chặn DPI cho Steam, đồng thời xử lý mic và định tuyến âm thanh loa/mic.
Bản 1.1.1 phát hành dưới dạng **một file EXE Windows duy nhất**; model khử ồn
DeepFilterNet 3 được nhúng để dùng offline. EXE hiện khoảng **21 MiB** (lớn hơn
v1.0.8 nhưng vẫn dưới giới hạn 25 MiB/file của Cloudflare Pages).

---

## Vì sao bản này ra đời

Bản Python bị hai vấn đề:

1. **Quá nặng để phát hành.** 39.5 MB vượt giới hạn 25 MiB/file của Cloudflare
   Pages, upload thất bại. PyInstaller `--onefile` còn giải nén 200 MB ra
   `%TEMP%` mỗi lần mở → khởi động 7.6 giây.

2. **Muốn tăng version về sau** — bản Python phải tự quản số phiên bản, bản
   Rust có sẵn `Cargo.toml`.

Bản Rust 1.0.0 ban đầu giải quyết hai vấn đề đó; từ v1.1.0, DeepFilterNet và audio routing làm EXE tăng lên khoảng 21 MiB. Phiên bản hiện tại lấy từ `Cargo.toml` và `assets/app.rc`.

---

## Kiến trúc

```
GUI (egui, có quyền admin)
 │
 ├── WinDivert filter: udp.DstPort == 53
 │     → bắt truy vấn DNS, gửi lên DoH (1.1.1.1 / 8.8.8.8 / 9.9.9.9)
 │     → trả kết quả về ứng dụng. Chống ISP đầu độc DNS.
 │
 └── Process con: sonicdpi.exe --profile steam.toml
       WinDivert filter: tcp.DstPort == 443, udp.DstPort == 443
       → tách ClientHello thành 2 gói (DPI không đọc được SNI)
       → fake QUIC Initial (buộc trình duyệt dùng TCP)
```

Hai filter **không giao nhau** nên hai handle WinDivert chạy song song được.

### Vì sao phải ghép hai thứ

ISP chặn **hai lớp riêng biệt**:

| Lớp | Biểu hiện | Xử lý bởi |
|---|---|---|
| DNS poisoning (cổng 53) | `nslookup store.steampowered.com` → `127.0.0.1` | **DoH** (tự viết) |
| SNI blocking (cổng 443) | TCP bị RST khi thấy tên miền cấm | **SonicDPI** |

Đo thật trên tuyến này: khi engine tắt, **16 tên miền Steam bị trả về
`127.0.0.1`**. Chỉ tách TLS không đủ vì trình duyệt vẫn nối vào localhost:443
→ `ERR_CONNECTION_REFUSED`.

SonicDPI (dùng lại, MIT/Apache-2.0) chỉ làm TLS/QUIC, **không có DoH** — nên
phần DNS t viết riêng.

## Chẩn đoán và báo lỗi

Mở **Chẩn đoán và báo lỗi** ở cuối mỗi tab. Tính năng mặc định tắt. Khi bật, app gửi qua HTTPS đến Cloudflare Workers của dự án. Nút **Gửi báo cáo thử** giúp kiểm tra kết nối.

- [Sổ lỗi công khai](https://truongphatdpi-reports.bangachieu2.workers.dev/) hiển thị mã lỗi, phiên bản, nhóm Windows, ngày, số báo cáo và trạng thái. Chỉ quản trị viên có khóa mới xem được mẫu máy, bản dựng Windows, thời điểm chi tiết, dòng mã khi panic và đổi trạng thái.
- Mỗi sự kiện có mã ngẫu nhiên riêng để tránh đếm hai lần khi thử gửi lại. Không có mã nhận dạng máy cố định. App không đính kèm log thô, âm thanh, nội dung mạng hay tên tài khoản. Cloudflare xử lý địa chỉ IP để giới hạn tần suất. Bảng D1 không lưu IP.
- App giữ tối đa 80 báo cáo chờ gửi trong thư mục reports của TRUONGPHATTOOL, bỏ báo cáo quá 7 ngày khi chạy, và bỏ qua lỗi giống nhau trong 10 phút trong cùng phiên. Tắt gửi để xóa hàng chờ. Báo cáo đã nhận vẫn được tổng hợp trong 30 ngày, tác vụ hằng ngày dọn dữ liệu cũ.
- Một số sự cố như mất điện, treo cứng, Windows buộc đóng hoặc lỗi trước khi khởi tạo không tạo được báo cáo. Dữ liệu từ máy khách chưa xác thực, cần kiểm chứng trước khi sửa và phát hành qua GitHub.

## Âm thanh

- **Mic:** chọn mic nguồn, thêm/xoá tối đa 8 cổng đích, bốn preset khử ồn; DeepFilterNet 3 chạy offline.
- Thu thử mic trong **5 giây**, nghe A/B **Raw** và **Đã khử ồn**; bản thử chỉ giữ trong RAM, không ghi file.
- Nút **Thu nhỏ xuống khay** đưa cửa sổ xuống icon khay; nhấp icon để mở lại.
- **Loa:** bắt âm thanh đang phát của loa mặc định Windows (WASAPI loopback) hoặc loa được chọn, rồi phát ra nhiều loa/capture card.
- Hai nhánh có nút **Bắt đầu/Dừng** riêng, không tự đổi mic mặc định Windows và không tự chạy audio lúc mở app.
- Audio chạy độc lập với phiên WinDivert/DoH: bật hoặc dừng audio không làm tắt phiên DPI.
- Cấu hình audio được lưu riêng trong `%LOCALAPPDATA%\TRUONGPHATTOOL\audio.json`.

### Mic đã lọc cho TikTok LIVE Studio

1. Trong **Âm thanh → Micro**, nếu máy chưa có cáp ảo, bấm **Cài VB-CABLE**. Bộ cài x64 có sẵn trong app. Chọn **Install Driver**, khởi động lại Windows và mở lại app.
2. Chọn mic thật ở **Mic nguồn**. Bấm **Xuất mic sang TikTok** để thay danh sách mic đích bằng **CABLE Input**. Chọn **Cân bằng** rồi bấm **Bắt đầu mic**.
3. Kiểm tra trạng thái **DeepFilterNet 3** và đồng hồ **Ra**. Trong LIVE Studio chọn **CABLE Output (VB-Audio Virtual Cable)** làm mic duy nhất. Thử tắt khử ồn của LIVE Studio nếu giọng bị ngắt hoặc méo.
4. Nếu chỉ thấy một đầu cáp, kiểm tra thiết bị phát và ghi trong Windows rồi bấm **Làm mới thiết bị**. Giữ app chạy trong lúc live.

[VB-CABLE của VB-Audio](https://www.vb-cable.com/) là donationware. Mọi đóng góp đều được hoan nghênh.

---

## Nguồn gốc các thành phần

| Thành phần | Nguồn | Giấy phép |
|---|---|---|
| Engine TLS/QUIC | [by-sonic/sonicdpi](https://github.com/by-sonic/sonicdpi) | MIT OR Apache-2.0 |
| WinDivert 2.2.2 | [basil00/WinDivert](https://github.com/basil00/WinDivert) | LGPL-3 (đóng gói động) |
| DNS-over-HTTPS | tự viết (`doh.rs`) | — |
| GUI | egui / eframe | MIT OR Apache-2.0 |
| Audio capture/output | cpal, wasapi, crossbeam-queue | MIT OR Apache-2.0 |
| Offline mic denoiser | DeepFilterNet 3 + tract | MIT OR Apache-2.0 (license copies: `licenses/deepfilternet/`) |

`sonicdpi.exe` được **nhúng vào binary** (2 MB) và giải nén ra
`%LOCALAPPDATA%\TRUONGPHATTOOL\sonicdpi\` khi chạy. Người dùng chỉ nhận 1 file.

---

## Profile Steam

SonicDPI gốc chỉ nhắm YouTube/Discord — nó chỉ tách TLS cho tên miền khớp
`sni_patterns`. Steam không có trong danh sách nên traffic Steam đi nguyên
vẹn và bị DPI đọc SNI.

`assets/steam.toml` khai báo toàn bộ tên miền Steam, gán nhãn
`DiscordCloudflare` (nhãn mà các strategy TLS split có bật):

- **CORE**: `steampowered.com`, `steamcommunity.com`, `api/login/checkout/help`
- **CDN**: `steamstatic.com`, `steamcontent.com`, `akamaihd.net`, `akamaized.net`
- **Khác**: `steamgames.com`, `steam-chat.com`, `valvesoftware.com`, `steam.tv`, `s.team`

Kỹ thuật: `split_pos = 1` — tách byte đầu ClientHello ra gói riêng, DPI không
ghép lại được nên không thấy SNI.

---

## Build

```powershell
.\build.ps1              # build release
.\build.ps1 -Selftest    # build + kiểm chứng (cần admin)
.\build.ps1 -Clean       # build lại từ đầu
```

Lần đầu script tự cài Rust + MinGW (per-user, **không cần admin**):
- Rust 1.100 qua rustup (`x86_64-pc-windows-gnu`)
- MinGW-w64 GCC 16.2 (264 MB, chỉ để lấy linker)

Hoặc thủ công:

```powershell
cargo build --release
# -> target\release\truongphatdpi.exe
```

### Yêu cầu môi trường

- Windows 10/11 x64
- Khi **chạy**: cần quyền Administrator (WinDivert nạp driver hạt nhân)
- Khi **build**: không cần admin

---

## Cách dùng

1. Double-click `truongphatdpi.exe`
2. UAC hiện → bấm **Yes**
3. Bấm **BẬT** → engine chạy, app tự tắt Steam cũ và mở lại (Steam giữ DNS
   trong RAM, không khởi động lại thì báo lỗi **-102** mãi)
4. Nếu Steam vẫn không vào: bấm **Kiểm tra Steam** → hộp thoại chỉ ra chính
   xác tên miền nào hỏng và vì sao

### Nút "Kiểm tra Steam"

Thử DNS + TLS tới 37 tên miền Steam, 4 nhóm (CORE / COMMUNITY / CDN /
OPTIONAL), chạy song song 4 luồng.

### Kiểm chứng headless (không cần bấm GUI)

```powershell
.\truongphatdpi.exe --selftest              # bật CẢ phiên (DoH + SonicDPI),
                                            # kiểm 37 tên miền + GET HTTPS thật,
                                            # in PASS/FAIL (mã thoát 0/1)
.\truongphatdpi.exe --run --seconds 300     # bật engine headless, giữ 300 giây
.\truongphatdpi.exe --run                   # giữ tới khi bị kill (Ctrl+C)
.\truongphatdpi.exe --probe store.steampowered.com   # DNS + TLS + HTTP một tên
.\truongphatdpi.exe --dns-test <tên-miền>   # chỉ DoH, không cần admin
```

`--selftest` dùng đúng hai tầng mà sản phẩm dùng, nên kết quả PASS nghĩa là
chuỗi **DNS (DoH) → TCP → TLS (ClientHello đã tách) → HTTP 200** chạy thật.
Log: `%LOCALAPPDATA%\TRUONGPHATTOOL\sonicdpi\selftest.log`.

| Kết quả | Nghĩa | Xử lý |
|---|---|---|
| `Ok` | Vào được | — |
| `DnsPoisoned` | Trả `127.0.0.1` | Bấm TẮT rồi BẬT lại (hoặc `--selftest`) |
| `NoDns` | Không phân giải được | Kiểm tra mạng / engine chưa bật |
| `TlsFail` | TCP/TLS bị chặn | Kiểm tra app đã BẬT |
| `NoDnsApex` | Tên miền gốc không có A record | Không phải lỗi |

Nếu phát hiện Chrome đang chạy, hộp thoại nhắc tắt hẳn Chrome — Chrome giữ
DNS cũ trong RAM, `ipconfig /flushdns` **không** xoá được.

---

## Cấu trúc mã

| File | Dòng | Vai trò |
|---|---|---|
| `main.rs` | 140 | Entry, `--selftest`, `--version` |
| `app.rs` | ~440 | GUI egui (theme tối, nút BẬT, kiểm tra Steam) |
| `session.rs` | 70 | Ghép DoH + SonicDPI |
| `dns_proxy.rs` | 138 | WinDivert filter `udp/53` |
| `doh.rs` | 129 | DNS-over-HTTPS qua rustls |
| `windivert.rs` | 240 | Nạp `WinDivert64.dll` động qua libloading |
| `packet.rs` | 272 | Đọc/sửa IPv4/IPv6 + TCP/UDP ở mức byte |
| `driver.rs` | 156 | Chép driver ra thư mục cố định, sửa `ImagePath` |
| `supervisor.rs` | 165 | Giải nén + giám sát tiến trình sonicdpi |
| `steam.rs` | 134 | Phát hiện/tắt/mở lại Steam |
| `elevate.rs` | 108 | Kiểm tra admin + `ShellExecute runas` |
| `domains.rs` | 291 | 37 tên miền Steam + chẩn đoán |

Tổng ~2.100 dòng Rust (bản Python là 7.387 dòng).

---

## Những lỗi đã gặp và cách xử lý

Ghi lại để lần sau không vấp lại:

**1. `windivert` crate cần import library lúc build**
→ Không dùng crate; nạp `WinDivert64.dll` động bằng `libloading`, giống
pydivert. Cho phép tự quản đường dẫn driver.

**2. Driver trong `%TEMP%` → `WinError 2` lần sau**
→ Chép `WinDivert64.dll`/`.sys` vào `%LOCALAPPDATA%\TRUONGPHATTOOL\windivert`
và ghi đè `ImagePath` trong registry nếu service trỏ sai. **Không `sc delete`**
— nó làm service "marked for deletion" tới khi reboot (đã thử, hỏng nặng hơn).

**3. rustc tự nhúng manifest `asInvoker`**
→ Thêm manifest riêng thì linker báo `multiple non-default manifests`. Bỏ
nhúng, dùng `ShellExecuteW("runas")` lúc chạy.

**4. `pyrnnoise` kéo theo audiolab/av → EXE 109 MB** (bản Python)
→ Gọi thẳng `rnnoise.dll` qua ctypes.

**5. Font tiếng Việt**: egui mặc định thiếu dấu → "Bật" thành "B?t".
→ Nạp `C:\Windows\Fonts\segoeui.ttf` lúc khởi động (`load_vietnamese_font`).
Tắt bằng `TRUONGPHAT_NO_VNFONT=1` nếu máy lạ gặp sự cố.

**6. Font tiếng Việt dấu hiển thị sai**
→ Nạp Segoe UI từ `C:/Windows/Fonts/` — dùng dấu `/` không dùng `\`.

**7. Bật app lên là MẤT DNS toàn máy (`wsano_recovery` 11003, kể cả google.com)**
→ Cache DNS trong `dns_proxy.rs` khoá theo **tên miền**. Windows hỏi `A` rồi
hỏi `AAAA` cho cùng một tên; truy vấn `AAAA` nhận lại **bản trả lời A đã
cache** → sai loại bản ghi → Windows DNS Client coi là gói trả lời hỏng và trả
`WSANO_RECOVERY` cho **mọi** tên miền.
→ Cạm bẫy chẩn đoán: `nslookup` vẫn chạy (nó tự gửi truy vấn, không đi qua
cache của service) nên dễ kết luận nhầm là "DoH hỏng"; còn `curl`, `ping`,
trình duyệt thì chết hết.
→ Sửa: khoá cache = `(tên, QTYPE, QCLASS)` — thêm `packet::dns_qtype()`.

**8. `--selftest` luôn FAIL dù app chạy đúng**
→ Bản cũ chỉ chạy `sonicdpi` rồi kiểm tra DNS, nên `store.steampowered.com`
vẫn trả `127.0.0.1` (DoH không được bật) → FAIL giả.
→ Sửa: selftest mở **cả `Session`** (DoH udp/53 + SonicDPI tcp/443), flush DNS,
kiểm 37 tên miền, rồi `GET /` HTTPS thật tới `store.steampowered.com` và
`steamcommunity.com`.

**9. Build lại trên máy mới làm mất icon + version info**
→ `build.rs` chỉ chạy lại khi `assets/app.rc` đổi. Sau khi cài MinGW mới,
build script vẫn dùng kết quả cũ (lúc đó chưa có `windres`) → EXE mất
icon/version mà không báo lỗi. Biểu hiện: `build.ps1` in "thieu version info".
→ Sửa: `(Get-Item assets\app.rc).LastWriteTime = Get-Date` rồi build lại, hoặc
`cargo clean -p truongphatdpi`.

---

## Độ trễ DNS (tối ưu 2026-12-10)

DoH tốn ~150-250 ms/truy vấn, và Windows hỏi **cả A lẫn AAAA** cho mỗi tên
miền. Bản cũ trả lời tuần tự ⇒ tên miền mới tốn **~450-550 ms**, một trang
Store gọi 6-10 host là cộng thêm 3-5 giây.

Ba thay đổi trong `dns_proxy.rs` / `doh.rs` / `session.rs`:

1. **Thi chạy 2 nhà cung cấp DoH** (Cloudflare + Google, ai về trước thắng)
   thay vì thử lần lượt — cắt phần đuôi của phân phối độ trễ.
2. **Prefetch A↔AAAA chạy song song, phát TRƯỚC khi chờ câu trả lời của
   chính mình** — tổng thời gian = `max(A, AAAA)` thay vì `A + AAAA`.
   (Thread prefetch chỉ gọi DoH, **không** dùng WinDivert, nên vẫn giữ đúng
   ràng buộc "một luồng send" — xem mục lỗi #7.)
3. **Làm ấm cache khi bật engine** (`warm_cache`): hoi trước ~32 host Steam
   (Store/Community/API + CDN akamai/cloudflare/fastly) bằng 4 luồng.
   Cache TTL nâng 120 s → 600 s, thêm `cache_hit` vào log chẩn đoán.

Đo A/B (cùng máy, cùng tuyến, 5 tên miền lạ, mỗi tên 2 lượt):

| | Trước | Sau |
|---|---|---|
| DNS tên miền mới (cold) | ~397 ms (median) / 550 ms (max) | **~196 ms (median)** / 373 ms (max) |
| DNS host Steam đã làm ấm | ~550 ms | **~5 ms** |
| `--selftest` mục [4] kiểm 37 tên miền | 16,5 s | **2,3 s** |

Lưu ý: tổng thời gian mở trang Store (~0,55 s) phần lớn là TCP + TLS (đã tách
ClientHello) + máy chủ Akamai, không phải DNS — DNS chỉ còn ~5 ms.

---

**10. Steam "cứ lỗi" giữa chừng: engine sonicdpi PANIC và chết**
→ Triệu chứng: đang dùng bình thường, Steam mất kết nối (trang trắng, -102,
ảnh không tải) nhưng app vẫn hiện "Đang bật".
→ Nguyên nhân thật (bắt được trong `sonicdpi.log`):

```
thread 'main' panicked at crates\sonicdpi-engine\src\tls.rs:70:34:
index out of bounds: the len is 1440 but the index is 1440
```

`extract_sni()` thiếu kiểm tra biên: khi ClientHello bị chia qua nhiều TCP
segment (MSS = 1440), `payload` chỉ là segment đầu; parser nhảy tới
`server_name` rồi đọc `payload[1440]` khi mảng đúng 1440 byte → panic, **cả
tiến trình engine chết**. Một gói TLS dị dạng là đủ giết engine.
→ Đã **tái hiện tất định**: gửi ClientHello dài đúng 1440 byte với extension
`server_name` ở offset 1434, header dài giả 0xFFFF
(`_dl/repro_panic.py`). Bản cũ: panic y hệt log trên. Bản mới: sống, Store vẫn
HTTP 200.
→ Sửa 2 lớp:
1. Vá `_ref/sonicdpi-main/crates/sonicdpi-engine/src/tls.rs` — thêm
   `p + 3 <= payload.len()`; build lại engine và nhúng lại vào EXE
   (2.071.552 byte, trước 2.070.528).
2. **Watchdog trong GUI**: mỗi frame kiểm tra `Session::is_alive()`; nếu engine
   chết thì tự `restart_engine()` (tối đa 8 lần, cách nhau ≥ 8 s, reset sau
   60 s ổn định) và báo trên giao diện. Đã test: `taskkill` engine → 2 giây sau
   tự sống lại, log `watchdog: sonicdpi chet -> da khoi dong lai (lan 1)`.

Fuzz thêm 216 ClientHello dị dạng (cắt, chèn, sửa byte, phóng to 1,3-9,4 KB):
engine mới sống, Store vẫn 200.

---

## Giới hạn đã biết

- **Đã test end-to-end với quyền admin (2026-12-10): PASS.** `--selftest` báo
  6/6 tên miền lõi `Ok`, `store.steampowered.com` và `steamcommunity.com` trả
  **HTTP 200**, và **Steam client mở được tab STORE**. Số đo chi tiết:
  `docs/verify-2026-12-10.md`.
- **Phần âm thanh chưa port.** `audio_engine.py` (1.267 dòng) có bù lệch
  clock, chống underrun, trộn micro + RNNoise. Port sang Rust cần `cpal` và
  test lại toàn bộ timing.
- **Nhạc có giai điệu** không lọc sạch được bằng RNNoise (chỉ giảm ~15 dB) —
  giới hạn vật lý, không phải lỗi.

---

### Icon khay (system tray)

- Chuyển ứng dụng vẫn giữ cửa sổ trên thanh tác vụ và trong Alt+Tab.
- Bấm **−** để thu xuống khay và tiếp tục chạy nền. Bấm **X**, Alt+F4 hoặc **Thoát** trong menu khay để thoát hẳn.
- Menu chuột phải: Mở TRUONGPHATDPI · Bật/Tắt gỡ chặn · Kiểm tra cập nhật ·
  Thoát. Nhấp đôi icon = mở cửa sổ.
- Tooltip icon hiện trạng thái: `ĐANG BẬT (Steam vào được)` / `đang tắt`.
- Icon tự đăng ký lại nếu Explorer khởi động lại.

### Mức tiêu thụ CPU (đo trên máy 16 luồng)

| Trạng thái | CPU (1 nhân) |
|---|---|
| Cửa sổ mở, engine bật | ~0,3-0,9 % |
| Nằm trong khay | ~0 % |
| (bản 1.0.7 khi ẩn cửa sổ) | 14-100 % — đã sửa ở 1.0.8 |

Lý do: eframe/glow quay vòng vẽ khi cửa sổ ở trạng thái *invisible*; nên
"xuống khay" được làm bằng **thu nhỏ + `WS_EX_TOOLWINDOW`** (giữ cửa sổ
visible với Windows nhưng không hiện nút taskbar), kèm nhịp vẽ thưa (400-700 ms).

### Tự bật khi mở app / chạy cùng Windows

```powershell
TRUONGPHATDPI.exe --install-startup     # bật chạy cùng Windows (không UAC)
TRUONGPHATDPI.exe --startup-status      # xem đang bật bằng cách nào
TRUONGPHATDPI.exe --uninstall-startup   # gỡ
```

- Ưu tiên **Scheduled Task** `ONLOGON` + `RunLevel=HighestAvailable`: máy khởi
  động là app chạy sẵn quyền admin, **không hiện UAC**, engine tự bật.
- Nếu môi trường chặn `schtasks`, tự lùi về `HKCU\...\Run` (không cần admin,
  nhưng sẽ hiện UAC một lần lúc tự bật engine).
- Chế độ do Windows khởi động (`--autostart`) **không** mở trang promo và
  **không** mở Chrome — chỉ bật engine + mở Steam nếu chưa chạy.
- **Tự bật engine khi mở app** là mặc định; tắt bằng `TRUONGPHAT_AUTOON=0`.
- **Chỉ một bản chạy** (named mutex): mở lần hai sẽ báo "đang chạy sẵn" thay vì
  sinh engine thứ hai cùng mở WinDivert.

### Tự cập nhật (100% tự động)

App tự kiểm tra bản mới trên GitHub Releases:

- Lúc mở app và mỗi 6 giờ.
- Có bản mới → tải ngầm (~6,9 MB) vào
  `%LOCALAPPDATA%\TRUONGPHATTOOL\update\`.
- **Chỉ áp dụng khi engine đang TẮT** (để không cắt phiên Steam đang dùng):
  app ghi `update.cmd`, thoát, script đổi EXE cũ thành `.bak`, đưa EXE mới vào
  đúng chỗ cũ rồi mở lại — người dùng không phải làm gì.
- Tắt tự cập nhật: đặt biến môi trường `TRUONGPHAT_NO_AUTOUPDATE=1`.
- Kiểm tra tay: `TRUONGPHATDPI.exe --check-update`.
- Cập nhật ngay từ file có sẵn: `TRUONGPHATDPI.exe --apply-update <file.exe>`.

Cơ chế so phiên bản: `tag_name` (`v1.0.2`) so với `CARGO_PKG_VERSION` của bản
đang chạy, theo từng số (1.0.10 > 1.0.9). Không cần server riêng — dùng
GitHub Releases + `api.github.com` (60 request/giờ cho IP chưa đăng nhập, thừa
với tần suất này).

## Phát hành

File EXE 6,8 MB vừa giới hạn Cloudflare Pages (25 MiB). Nhưng nên dùng
**GitHub Releases** (2 GB/file, có tag version) hoặc **Cloudflare R2**.

### Trang tải tự cập nhật (GitHub Pages)

- Trang: **https://namhbcf1.github.io/TRUONGPHATDPI/** (nguồn: `docs/index.html`)
- Nút tải dùng URL cố định của GitHub:
  `…/releases/latest/download/TRUONGPHATDPI.exe` — **luôn trả về bản mới nhất**,
  không cần sửa web mỗi lần ra bản.
- Phiên bản / dung lượng / ngày / ghi chú lấy từ `api.github.com` (CORS mở).
- `docs/download.html` là trang "tải luôn" (meta-refresh) để gắn ở `/download`.
- Hướng dẫn dán vào website riêng (WordPress/hosting tĩnh): `docs/SITE.md`.

### Cập nhật phiên bản (quy trình cố định)

```powershell
.\scripts\bump-version.ps1 1.0.1    # sua Cargo.toml + assets/app.rc
cargo build --release               # build thu (build.rs tu chay lai)
git commit -am "v1.0.1"
git tag v1.0.1
git push --tags                     # CI build + tao Release kem EXE
```

`push tag v*` → GitHub Actions (`.github/workflows/build.yml`) build trên
`windows-latest` với MinGW, kiểm tra icon/version, upload artifact và tạo
Release có file `TRUONGPHATDPI.exe`.

### Giấy phép

MIT — xem `LICENSE`. Thành phần bên thứ ba: `THIRD_PARTY.md`.
Bản vá engine SonicDPI (chống panic ClientHello ≥ 1440 byte):
`patches/sonicdpi-tls-bounds.patch`.
