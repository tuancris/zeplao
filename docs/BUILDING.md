# Tự build ZepLao

## Yêu cầu chung

- [Rust](https://rustup.rs) bản stable mới nhất.
- [CMake](https://cmake.org) 3.15 trở lên, dùng để biên dịch tĩnh `libopus` và `sqlite3`.
- Muốn dùng đồng bộ tin nhắn cũ: cài [Zalo PC](https://zalo.me/pc) trên máy chạy thử.

Nếu dùng CMake 4.x và gặp lỗi phiên bản tối thiểu trong `opus-sys`, đặt
`CMAKE_POLICY_VERSION_MINIMUM=3.5`. File `.cargo/config.toml` đã đặt sẵn biến này.

## Windows

Cần **Visual Studio Build Tools** (chọn *Desktop development with C++*). Tạo bộ cài thì cần thêm
[Inno Setup 6](https://jrsoftware.org/isinfo.php) (`winget install JRSoftware.InnoSetup`).

```powershell
cargo run --release --bin ZepLao      # chạy thử
scripts\build-windows.bat             # hoặc: powershell -ExecutionPolicy Bypass -File scripts\build-windows.ps1
```

Script tự tăng số patch trong `Cargo.toml` (thêm `-NoBump` để giữ nguyên), rồi tạo trong `dist\`:

| File | |
|---|---|
| `ZepLao-<version>-windows-x64-setup.exe` | Bộ cài |
| `ZepLao-<version>-windows-x64-portable.exe` | Exe chạy ngay. App tự cập nhật bằng file này |
| `ZepLao-<version>-windows-x64-portable.zip` | Exe + giấy phép + tuyên bố miễn trừ trách nhiệm |

Trên máy build, script còn chép bản mới vào `%LOCALAPPDATA%\ZepLao\updates`. ZepLao đang mở sẽ
báo **"Có bản ZepLao mới"** trong khoảng 15 giây, bấm cập nhật là app tự thay exe và mở lại.
Ghi chú hiện trong hộp thoại cập nhật: `build-windows.ps1 -Notes "Sửa ..."`.

## macOS

Cần Xcode Command Line Tools (`xcode-select --install`) và CMake (`brew install cmake`).

```bash
rustup target add aarch64-apple-darwin x86_64-apple-darwin
cargo run --release --bin ZepLao      # chạy thử
./scripts/build-macos.sh              # tạo dist/ZepLao-<version>-macos-universal.dmg
```

App chỉ được ký ad-hoc (không có Apple Developer ID), nên lần mở đầu phải xác nhận trong
**System Settings → Privacy & Security**.

## Chạy test

```bash
cargo test --locked
```

## Biểu tượng

`src/assets/app_icon.png` và `app_icon.ico` được vẽ bằng `scripts/make_icon.py` (Python thuần,
không cần thư viện ngoài):

```bash
python scripts/make_icon.py
```

## Những gì không có trong repo

- `target/`, `dist/`: kết quả build, tạo lại bằng script hoặc tải ở Releases.
- Module, mã nguồn và tài nguyên của Zalo PC: ZepLao chỉ đọc chúng từ Zalo PC đã cài trên máy.
- Mọi dữ liệu tài khoản (`session.json`, `*.db`, khoá đồng bộ...). Xem `.gitignore`.
