# Nhật ký thay đổi

Định dạng theo [Keep a Changelog](https://keepachangelog.com/vi/1.1.0/). Phiên bản theo [SemVer](https://semver.org/lang/vi/).

## [1.1.0] - 2026-12-03

Bản công khai đầu tiên của ZepLao, học hỏi và mở rộng từ
[ctdozlite](https://github.com/ctdoteam1110/ctdozlite) v0.1.5.

### Thay đổi so với ctdozlite

- **Tên và nhận diện:** app đổi tên thành ZepLao, có biểu tượng chữ Z mới.
- **Thư mục dữ liệu:** `%LOCALAPPDATA%\ZepLao` trên Windows và `~/Library/Application Support/ZepLao` trên macOS, nên exe đặt ở đâu cũng được và cập nhật không đụng vào dữ liệu.
- **Bộ cài Windows tiếng Việt** (Inno Setup), không cần quyền Admin, có trang tuyên bố miễn trừ trách nhiệm.
- **Cập nhật:** đọc GitHub Releases của ZepLao. Trên máy build, bản build local được ưu tiên.
- **Đồng bộ tin nhắn cũ từ điện thoại:**
  - Đọc module đồng bộ trực tiếp từ Zalo PC bản mới (đóng gói trong `app.asar`).
  - Gói đồng bộ về muộn vẫn được nạp. Gói không mở được thì báo máy chủ xoá, không bị gửi lại mãi.
  - Khoá đồng bộ lưu tách khỏi thư mục tài khoản nên không mất khi đăng xuất.
  - Đọc được định dạng sao lưu ZDB4.0 bản 1.
  - Chỉ theo dõi đúng phiên đồng bộ đang chạy, không đóng nhầm phiên của thiết bị khác.
  - Log chi tiết hơn cho từng bước đồng bộ.
- **Đăng nhập:** mã QR hiện ngay, không còn chờ tác vụ của tài khoản cũ (có lúc tới 2 phút).
- **Tin nhắn thoại** phát ngay trong khung chat, bấm lần nữa để dừng. Tin thoại cũ không còn bị nhận nhầm thành video.
- **Giao diện:** nút gọi video dạng biểu tượng camera; làm lại hộp thoại Đăng xuất và Cập nhật.
- **Sửa lỗi khởi động lại sau cập nhật:** bản mới chờ bản cũ thoát hẳn rồi mới mở.

### Không kèm theo

- Không đóng gói module, mã nguồn hay tài nguyên của Zalo PC. Đồng bộ tin nhắn cũ cần Zalo PC đã cài trên máy.
