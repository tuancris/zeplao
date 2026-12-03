<p align="center">
  <img src="src/assets/app_icon.png" width="112" alt="Biểu tượng ZepLao">
</p>

<h1 align="center">ZepLao</h1>

<p align="center">
  <b>Ứng dụng nhắn tin nhiều tài khoản cho Windows và macOS, tương thích với Zalo.</b><br>
  Viết bằng Rust, không dùng Electron hay trình duyệt nhúng, nên mở nhanh và tốn ít RAM.
</p>

<p align="center">
  <a href="https://github.com/tuancris/zeplao/releases/latest"><img src="https://img.shields.io/github/v/release/tuancris/zeplao?label=t%E1%BA%A3i%20v%E1%BB%81" alt="Tải về"></a>
  <a href="https://github.com/tuancris/zeplao/actions/workflows/ci.yml"><img src="https://github.com/tuancris/zeplao/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <img src="https://img.shields.io/badge/n%E1%BB%81n%20t%E1%BA%A3ng-Windows%20%7C%20macOS-blue" alt="Windows | macOS">
  <a href="#giấy-phép"><img src="https://img.shields.io/badge/gi%E1%BA%A5y%20ph%C3%A9p-MIT%20%2F%20Apache--2.0-green" alt="MIT / Apache-2.0"></a>
</p>

> [!CAUTION]
> **ZepLao không phải sản phẩm của VNG hay Zalo**, không được VNG/Zalo phát triển, tài trợ hay chứng thực.
> Đây là phần mềm mã nguồn mở không chính thức. Dùng ZepLao, tài khoản Zalo của bạn **có thể bị Zalo
> hạn chế hoặc khoá**. Hãy đọc [Tuyên bố miễn trừ trách nhiệm](#tuyên-bố-miễn-trừ-trách-nhiệm) trước khi cài.

ZepLao được học hỏi và mở rộng từ **[ctdozlite](https://github.com/ctdoteam1110/ctdozlite)**
của nhóm ctdoteam1110. Toàn bộ phần giao tiếp với máy chủ Zalo (đăng nhập QR, WebSocket, mã hoá,
đồng bộ lịch sử, gọi thoại) là thành quả của ctdozlite. ZepLao tập trung vào trải nghiệm dùng
nhiều tài khoản trên một máy, cách cài đặt, cập nhật và sửa lỗi. Chi tiết ở mục [Ghi công](#ghi-công).

Mã nguồn phát hành theo **MIT hoặc Apache-2.0**. Giấy phép này chỉ áp dụng cho mã của ZepLao và
ctdozlite, **không cấp bất kỳ quyền nào đối với phần mềm, nhãn hiệu hay dịch vụ Zalo của VNG**.
Repository và các bản phát hành **không chứa** bộ cài Zalo, module của Zalo hay dữ liệu tài khoản.

---

## Vì sao có ZepLao

Zalo PC chạy trên Electron, tức là mỗi cửa sổ kéo theo cả một trình duyệt Chromium. Mở thêm
tài khoản thứ hai lại cần thêm một bản Zalo nữa. ZepLao là một chương trình native duy nhất,
vẽ giao diện bằng [egui](https://github.com/emilk/egui) và lưu tin nhắn bằng SQLite.

| | ZepLao |
|---|---|
| RAM khi đã đăng nhập, đang mở nhóm có ảnh | **~84 MB** |
| RAM ở màn hình quét QR | ~82 MB |
| Mở nhiều tài khoản | Một chương trình, một cửa sổ |

<sub>Đo trên Windows 11, 1 tài khoản, cột "Memory (private working set)" của Task Manager. Số của bạn sẽ khác tuỳ số ảnh, sticker và cuộc trò chuyện đang mở.</sub>

## Tính năng

- **Nhiều tài khoản trên một máy.** Tài khoản đang mở chạy đầy đủ. Tài khoản phụ chỉ giữ một kết nối nhẹ để vẫn báo tin mới. Mỗi tài khoản có dữ liệu riêng.
- **Nhắn tin**: chat 1-1, nhóm, Cloud của tôi; gửi ảnh (dán thẳng bằng `Ctrl+V`), file, sticker; trả lời, chuyển tiếp, thả cảm xúc, ghim, thu hồi.
- **Tin nhắn thoại** phát ngay trong khung chat: bấm để nghe, bấm lần nữa để dừng.
- **Gọi thoại và gọi video** 1-1 (gọi video cần [ffmpeg](#gọi-video-cần-ffmpeg)).
- **Đồng bộ tin nhắn cũ từ điện thoại** (cần [Zalo PC đã cài](#yêu-cầu)).
- **Lưu tin nhắn trên máy**: mở app là thấy ngay danh sách chat, không phải chờ tải lại.
- **Khay hệ thống và thông báo**: đóng cửa sổ vẫn nhận tin.
- **Tự cập nhật** từ trang [Releases](https://github.com/tuancris/zeplao/releases).

## Yêu cầu

| | |
|---|---|
| Hệ điều hành | Windows 10/11 (64-bit) hoặc macOS 11 trở lên (Apple Silicon và Intel) |
| **Zalo PC chính chủ** | **Cần cài sẵn để đồng bộ tin nhắn cũ từ điện thoại.** Chỉ cần cài, không phải mở hay đăng nhập Zalo PC. Tải tại [zalo.me/pc](https://zalo.me/pc). |
| ffmpeg | Tuỳ chọn, chỉ cần cho gọi video |

Vì sao cần Zalo PC? Bước đồng bộ lịch sử dùng một module giải mã nằm trong bộ cài Zalo PC.
ZepLao **không đóng gói lại module đó**. App chỉ đọc nó tại chỗ từ Zalo PC bạn đã cài trên chính máy
mình. Không có Zalo PC, bạn vẫn đăng nhập, nhắn tin và nhận tin mới bình thường, chỉ không kéo được
lịch sử cũ từ điện thoại.

## Cài đặt

Tải bản mới nhất ở **[Releases](https://github.com/tuancris/zeplao/releases/latest)**.

### Windows 10 / 11

1. Chạy `ZepLao-x.y.z-windows-x64-setup.exe`.
2. Nếu Windows hiện **"Windows protected your PC"**, bấm **More info → Run anyway**. Màn này hiện vì bộ cài chưa được ký số.
3. Đọc tuyên bố miễn trừ trách nhiệm, chọn **Tôi đồng ý**, rồi bấm **Tiếp → Cài đặt**. Không cần quyền Admin.

Muốn chạy không cần cài: tải `ZepLao-x.y.z-windows-x64-portable.zip`, giải nén rồi mở `ZepLao.exe`.

### macOS 11+

1. Mở `ZepLao-x.y.z-macos-universal.dmg` và kéo **ZepLao** vào **Applications**.
2. App chưa được Apple notarize nên lần đầu sẽ bị chặn. Vào **System Settings → Privacy & Security** và bấm **Open Anyway**, hoặc chạy:
   ```bash
   xattr -dr com.apple.quarantine /Applications/ZepLao.app
   ```

## Hướng dẫn sử dụng

### 1. Đăng nhập

Mở ZepLao, dùng app Zalo trên điện thoại quét mã QR rồi xác nhận. Lần sau mở app sẽ vào thẳng,
không phải quét lại.

### 2. Thêm tài khoản khác

Chọn **Thêm tài khoản** (trong menu tài khoản, hoặc **Cài đặt → Danh sách tài khoản đã lưu**), rồi
quét QR bằng điện thoại của tài khoản đó. Chọn tài khoản trong cùng menu để chuyển qua lại.

### 3. Đồng bộ tin nhắn cũ từ điện thoại

1. Cài [Zalo PC](https://zalo.me/pc) nếu máy chưa có (không cần đăng nhập).
2. Mở Zalo trên điện thoại và để ở màn hình chính.
3. Trong ZepLao vào **Cài đặt → Đồng bộ tin nhắn → Bắt đầu đồng bộ**.
4. Điện thoại có thể hiện thanh tiến độ hoặc hộp xác nhận. Cứ để điện thoại chạy hết.
5. **Đừng đăng xuất hay xoá tài khoản trong lúc chờ**, nếu không gói đồng bộ sẽ không mở được nữa.

Tin nhắn nhóm và Cloud của tôi còn được tải thêm từ máy chủ, nên thanh tiến độ trong ZepLao có
thể chạy tiếp sau khi điện thoại đã xong.

### 4. Gọi video cần ffmpeg

Gọi thoại chạy sẵn. Gọi video cần thêm ffmpeg:

- Windows: `winget install Gyan.FFmpeg`, hoặc đặt `ffmpeg.exe` cạnh `ZepLao.exe`.
- macOS: `brew install ffmpeg`.

### 5. Dữ liệu nằm ở đâu

Mọi thứ chỉ nằm trên máy bạn. ZepLao không có máy chủ riêng.

| | Windows | macOS |
|---|---|---|
| Phiên đăng nhập, tin nhắn, cache | `%LOCALAPPDATA%\ZepLao` | `~/Library/Application Support/ZepLao` |
| Chương trình | `%LOCALAPPDATA%\Programs\ZepLao` | `/Applications/ZepLao.app` |

Thư mục dữ liệu chứa phiên đăng nhập. **Đừng gửi nó cho ai**, kể cả khi báo lỗi. Xem thêm
[docs/SESSION_SECURITY.md](docs/SESSION_SECURITY.md).

### 6. Gỡ cài đặt

- Windows: **Settings → Apps → ZepLao → Uninstall**. Muốn xoá luôn tin nhắn và đăng nhập thì xoá thêm thư mục `%LOCALAPPDATA%\ZepLao`.
- macOS: xoá `ZepLao.app` và thư mục `~/Library/Application Support/ZepLao`.

Nên vào **Zalo trên điện thoại → Cài đặt → Tài khoản và bảo mật → Thiết bị đã đăng nhập** để
đăng xuất phiên ZepLao khỏi tài khoản.

## Tuyên bố miễn trừ trách nhiệm

Đọc kỹ trước khi cài đặt hoặc sử dụng. Bằng việc cài đặt hoặc sử dụng ZepLao, bạn xác nhận đã
đọc, hiểu và đồng ý với các điểm dưới đây.

1. **Không liên kết với VNG/Zalo.** ZepLao là dự án cộng đồng, độc lập. ZepLao không phải sản phẩm
   của Công ty Cổ phần VNG hay Zalo, và không được VNG/Zalo phát triển, tài trợ, chứng thực hay hỗ trợ.
   "Zalo" và các nhãn hiệu, logo liên quan thuộc về chủ sở hữu tương ứng. Tên Zalo chỉ được nhắc tới
   để mô tả khả năng tương thích.
2. **Client không chính thức.** ZepLao kết nối tới máy chủ Zalo như một client bên thứ ba. Zalo có
   thể coi việc dùng phần mềm bên thứ ba là vi phạm điều khoản sử dụng, và có thể **hạn chế, tạm
   khoá hoặc khoá vĩnh viễn** tài khoản. Bạn tự chịu hoàn toàn rủi ro này. Không nên dùng ZepLao cho
   tài khoản quan trọng nếu bạn không chấp nhận được rủi ro đó.
3. **Không phân phối phần mềm của Zalo.** Repository và các bản phát hành không chứa mã nguồn, module,
   bộ cài hay tài nguyên của Zalo PC. Tính năng đồng bộ lịch sử chỉ đọc module có sẵn trong bản Zalo PC
   mà chính người dùng đã cài trên máy của họ.
4. **Không bảo đảm.** Phần mềm được cung cấp "NGUYÊN TRẠNG" (AS IS), không kèm bất kỳ bảo đảm nào,
   rõ ràng hay ngụ ý. ZepLao có thể ngừng hoạt động bất cứ lúc nào khi Zalo thay đổi hệ thống.
5. **Giới hạn trách nhiệm.** Tác giả và những người đóng góp không chịu trách nhiệm cho bất kỳ thiệt
   hại nào phát sinh từ việc sử dụng ZepLao, bao gồm mất dữ liệu, mất tin nhắn, tài khoản bị khoá,
   gián đoạn kinh doanh hoặc thiệt hại gián tiếp khác.
6. **Sử dụng hợp pháp.** Không dùng ZepLao để gửi tin rác, quấy rối, lừa đảo, thu thập dữ liệu người
   khác trái phép hay bất kỳ hành vi vi phạm pháp luật Việt Nam hoặc điều khoản của Zalo nào. Người dùng
   chịu trách nhiệm về mọi hoạt động trên tài khoản của mình.
7. **Dữ liệu cá nhân.** ZepLao không có máy chủ riêng và không thu thập dữ liệu. App chỉ kết nối tới
   máy chủ Zalo, và tới GitHub để kiểm tra bản cập nhật. Các tích hợp tuỳ chọn (ví dụ trợ lý AI,
   Telegram) chỉ gửi dữ liệu tới dịch vụ mà bạn tự cấu hình.
8. **Yêu cầu gỡ bỏ.** Nếu bạn là đại diện của VNG/Zalo hoặc chủ sở hữu quyền và cho rằng nội dung nào
   trong repository xâm phạm quyền của mình, vui lòng [mở issue](https://github.com/tuancris/zeplao/issues)
   hoặc liên hệ người duy trì. Nội dung liên quan sẽ được xem xét và gỡ bỏ kịp thời.

## Ghi công

- **[ctdozlite](https://github.com/ctdoteam1110/ctdozlite)** của ctdoteam1110, TIPC1110,
  Đỗ Thành ([thanhdo1110](https://github.com/thanhdo1110)) và các cộng tác viên, giấy phép
  MIT OR Apache-2.0. ZepLao kế thừa toàn bộ phần giao thức, giao diện egui, lưu trữ SQLite và gọi điện.
  Xem thêm những gì ZepLao thay đổi trong [CHANGELOG.md](CHANGELOG.md).
- Emoji: [Twemoji](https://github.com/jdecked/twemoji) (CC-BY 4.0).
- Font: [Be Vietnam Pro](https://github.com/bettergui/BeVietnamPro), [Open Sans](https://github.com/googlefonts/opensans), [Noto Emoji](https://github.com/googlefonts/noto-emoji) (SIL OFL 1.1), biểu tượng [Lucide](https://lucide.dev) (ISC).

## Tự build từ mã nguồn

```bash
git clone https://github.com/tuancris/zeplao.git
cd ZepLao
cargo run --release --bin ZepLao
```

Tạo bộ cài: `scripts\build-windows.ps1` trên Windows, `./scripts/build-macos.sh` trên macOS.
Chi tiết ở [docs/BUILDING.md](docs/BUILDING.md). Cách phát hành bản mới ở [docs/RELEASING.md](docs/RELEASING.md).

## Đóng góp

Báo lỗi và pull request đều được chào đón ở [Issues](https://github.com/tuancris/zeplao/issues).
Khi báo lỗi, **đừng đính kèm** `session.json`, thư mục dữ liệu hay ảnh chụp có nội dung tin nhắn riêng tư.

## Giấy phép

Mã nguồn phát hành theo [MIT](LICENSE-MIT) hoặc [Apache-2.0](LICENSE-APACHE), tuỳ bạn chọn, giống
dự án gốc ctdozlite. Giấy phép không áp dụng cho phần mềm, nhãn hiệu hay dịch vụ của Zalo/VNG.
