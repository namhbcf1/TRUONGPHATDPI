# TRUONGPHATDPI — Kế hoạch thiết kế UI/UX

Mục tiêu: giao diện tối, hiện đại, **cân đối** và không mâu thuẫn với cách
Windows vẽ khung cửa sổ. Mọi thay đổi dưới đây đều giữ nguyên hành vi DPI và
âm thanh.

## 1. Khung cửa sổ

| Hạng mục | Quyết định |
|---|---|
| Thanh tiêu đề | Dùng thanh tiêu đề **chuẩn Windows**, không tự vẽ. |
| Nút hệ thống | `[–][X]` cạnh nhau như mọi app Windows; **bỏ nút phóng to** (app không cần). |
| `–` và `X` | Cả hai đưa cửa sổ **xuống khay**, không thoát. Thoát thật qua menu chuột phải icon khay. |
| Không nút trong app | Không có "Thu nhỏ" trong nội dung; dòng phụ ghi `v1.1.2 · – / X = xuống khay`. |
| Kích thước | Mặc định 780×720, tối thiểu 700×620, cho phép kéo giãn. |

Lý do: người dùng quen `[–][X]` ở góc phải; nút tuỳ biến đặt trong nội dung
gây khó đoán và lệch với chuẩn hệ điều hành.

## 2. Lưới và nhịp

- Lề nội dung 20 pt; khoảng cách dọc giữa các khối **14 pt**; bên trong khối **8 pt**.
- Card: bo 14 pt, padding 16×14, viền 1 pt, một đường sáng 1 pt ở mép trên.
- Tiêu đề trang 19 pt; phụ đề 11–12 pt; nhãn nhỏ 10–10.5 pt; thân 13 pt.
- Mọi hàng điều khiển có chiều cao tối thiểu 24 pt để dễ bấm.

## 3. Màu (theme tối)

| Vai trò | Mã |
|---|---|
| Nền canvas | `#0B1018`, phía trên chuyển sắc từ `#141B2A` |
| Card | `#161D2B` (nổi `#1D2637`) |
| Viền | `#2A3548` |
| Chữ chính / phụ | `#EAEEF6` / `#8B98AD` |
| Nhấn (tab, liên kết) | `#608CFA` |
| Bật / cảnh báo / lỗi | `#22C55E` / `#FBBF24` / `#F05555` |

Độ tương phản chữ chính trên nền ≥ 7:1, chữ phụ ≥ 4.5:1.

## 4. Thành phần

- **Header:** logo TP gradient 34 pt + tên app + phụ đề, bên phải là version và nhắc phím.
- **Tab dạng pill:** "Gỡ chặn DPI" / "Âm thanh", tab đang chọn tô màu nhấn.
- **Nút BẬT/TẮT:** 280×78, 2 tầng màu, đổ bóng mềm, nâng 2 pt khi hover, có vòng focus
  khi dùng bàn phím (Space/Enter kích hoạt).
- **Badge trạng thái:** viên thuốc màu theo trạng thái thay cho chữ trơn.
- **Lỗi:** hộp nền đỏ nhạt + viền đỏ 35% thay vì dòng chữ đỏ trôi nổi.
- **Card thử mic:** nhóm nút [Thu 5 giây] [Huỷ] [Nghe Raw] [Nghe đã khử ồn], trạng thái
  hiển thị ngay dưới, thu chỉ nằm trong RAM.

## 5. Kiểm tra trước khi phát hành

1. Build `cargo build --release --target x86_64-pc-windows-gnu` không lỗi.
2. `cargo test --release` toàn bộ pass.
3. `--version` và `--packet-test` PASS (không đổi hành vi DPI).
4. Chụp màn hình ở 100% và 150% DPI: không cắt chữ, không tràn card, logo căn giữa.
5. Kiểm tra thanh tiêu đề chỉ có `[–][X]`, cả hai đưa xuống khay và icon khay mở lại được.
6. Kiểm tra bàn phím: Tab tới nút BẬT, Space/Enter kích hoạt, có vòng focus.
