# Trang tải (site)

Trang này **không cần server, không cần build**: chỉ 2 file HTML tĩnh.

| File | Dùng để |
|---|---|
| `index.html` | Trang tải đầy đủ: hiện phiên bản mới nhất (gọi GitHub API), dung lượng, ngày phát hành, ghi chú thay đổi, nút tải |
| `download.html` | Trang "tải luôn": mở là chuyển ngay tới file EXE mới nhất |

## Vì sao luôn là bản mới nhất

Nút tải trỏ tới URL cố định của GitHub:

```
https://github.com/namhbcf1/TRUONGPHATDPI/releases/latest/download/TRUONGPHATDPI.exe
```

`releases/latest/download/<tên-file>` **tự trỏ tới release mới nhất** — không cần
API, không cần cập nhật gì khi ra bản mới. Phiên bản/ghi chú trên trang lấy từ
`api.github.com` (CORS mở, 60 request/giờ cho mỗi IP khách — quá đủ).

Nếu API lỗi (mất mạng, hết quota), trang vẫn hiện nút tải và vẫn trả bản mới nhất.

## Cách dùng

### 1. GitHub Pages (đang bật sẵn)

```
https://namhbcf1.github.io/TRUONGPHATDPI/
```

Bật/tắt trong *Settings → Pages* (source: branch `main`, thư mục `/docs`).

### 2. Dán vào website riêng (tpcomhn.com)

- **Hosting tĩnh / Cloudflare Pages:** copy nguyên `docs/` lên, trỏ `/download`
  tới `download.html`.
- **WordPress:** tạo trang mới → chế độ *HTML* → dán toàn bộ nội dung trong
  `<body>` của `index.html` (kèm `<style>` và `<script>`).
- **Chỉ cần một nút:** dùng trực tiếp link
  `https://github.com/namhbcf1/TRUONGPHATDPI/releases/latest/download/TRUONGPHATDPI.exe`
  — dán vào bất kỳ nút nào, không bao giờ lỗi thời.

## Lưu ý

- File EXE ~6,9 MB; GitHub Releases cho phép tải trực tiếp, không cần proxy.
- Nếu muốn **đếm lượt tải** hoặc **gắn tên miền riêng** (vd.
  `taive.tpcomhn.com`), cần một worker/proxy trung gian — nói để làm tiếp.
