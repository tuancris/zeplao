# Phát hành bản mới

Bản phát hành được GitHub Actions build trên máy Windows và macOS của GitHub, nên không cần máy Mac.

1. Sửa `version` trong `Cargo.toml`, ví dụ `1.1.1`.
2. Thêm mục `## [1.1.1] - YYYY-MM-DD` vào đầu `CHANGELOG.md`. Nội dung mục này được dùng làm ghi chú phát hành.
3. Commit, tạo tag và đẩy lên:
   ```bash
   git commit -am "Release v1.1.1"
   git tag v1.1.1
   git push origin main --tags
   ```
4. Workflow **Release** (`.github/workflows/release.yml`) chạy test rồi build:
   - Windows: `ZepLao-1.1.1-windows-x64-setup.exe`, `-portable.exe`, `-portable.zip`
   - macOS: `ZepLao-1.1.1-macos-universal.dmg`
   - `SHA256SUMS.txt` và `latest.json`
5. Xong, trang [Releases](https://github.com/tuancris/zeplao/releases) có bản mới. ZepLao đang chạy trên
   máy người dùng sẽ tự thấy trong vòng 30 phút (hoặc ngay khi bấm **Cài đặt → Cập nhật → Kiểm tra**).

Tag phải khớp version trong `Cargo.toml`, nếu không workflow sẽ dừng.

## Lấy bản sửa mới từ ctdozlite

Khi Zalo đổi giao thức, dự án gốc thường sửa trước. Lịch sử git của ZepLao bắt đầu mới, không
nối với ctdozlite, nên lấy bản sửa bằng cách so sánh và chép tay từng thay đổi:

```bash
git clone https://github.com/ctdoteam1110/ctdozlite.git ../ctdozlite
cd ../ctdozlite && git log --oneline v0.1.5..origin/main   # xem họ đã sửa gì từ bản ZepLao dựa vào
git diff v0.1.5..origin/main -- src/                       # rồi áp dụng phần cần thiết vào ZepLao
```

Ghi lại phiên bản ctdozlite đã đồng bộ trong `CHANGELOG.md`.
