# Changelog

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project
follows [Semantic Versioning](https://semver.org/).

## [1.1.51] - 2026-12-31

### Fixed

- Sửa lỗi bôi đen một đoạn chữ trong tin nhắn rồi nhấn chuột phải bị mất vùng bôi đen và không sao chép được đúng đoạn đã chọn: giữ nguyên vùng chọn xuyên suốt thao tác chuột phải (kể cả khi nhấn vào vùng đệm bong bóng, rung chuột nhẹ hoặc khi ô soạn thảo đang giữ focus) và bổ sung mục **Copy đoạn đã chọn** ngay phía trên **Copy tin nhắn** trong menu chuột phải.

## [1.1.50] - 2026-12-30

### Added

- Xây dựng trình phát video tích hợp trực tiếp bằng Rust ngay bên trong ZepLao (giải mã phần cứng qua Windows Media Foundation `IMFSourceReader` + phát âm thanh bằng `rodio` + hiển thị khung hình GPU trực tiếp trong `egui`), không phụ thuộc trình phát Media Player của hệ điều hành; hỗ trợ bấm/Space để phát & tạm dừng, thanh tua thời gian, âm lượng, tắt tiếng và lưu tệp về máy.

### Fixed

- Sửa triệt để lỗi `0xC00D36E5` không mở được tệp video đã lưu tạm: không còn lưu bản tải cắt ngắn 25 MB của luồng tạo thumbnail vào bộ nhớ đệm phát video, kiểm tra đủ `Content-Length`, chặn trang lỗi HTML/JSON và tự động xóa + tải lại một lần nếu gặp tệp cache cũ bị hỏng.

## [1.1.49] - 2026-12-30

### Fixed

- Sửa lỗi cuộc gọi đến bị nhỡ lại hiện thêm một bong bóng giả bên phải kiểu **Cuộc gọi video đi / Người nhận không nghe máy** dù người dùng không hề gọi lại; tách riêng `GuiEvent::CallLogMessage` để giữ đúng chiều cuộc gọi và không xóa bản nháp đang soạn.
- Sửa lỗi video gửi dạng tệp `.mp4` không hiển thị ảnh xem trước (trích xuất thumbnail trực tiếp bằng Windows Shell `IShellItemImageFactory`, không cần `ffmpeg`, có lưu cache trên đĩa và không gán nhầm URL `.mp4` vào `link_thumb`).
- Sửa luồng phát video khi bấm xem: toàn bộ khung video 16:9 và tên tệp đều bấm được, phát ngay trong 1 lần bấm khi đã cache, tải streaming không giới hạn timeout 60 giây (kèm tiến độ %/MB, ghi tệp nguyên tử `.part`, nút **Xem ngay** và nút **Thử tải lại** khi có lỗi).

## [1.1.48] - 2026-12-29

### Fixed

- Sửa lỗi tin nhắn dài có chứa link/domain bị cắt cụt xuống 95 ký tự (`...`) do `link_title` trùng nội dung tin nhắn bị lọc bỏ phần nội dung chính.
- Giữ nguyên đầy đủ đoạn văn, dòng trống và `@mention` cho tin nhắn dài kèm liên kết, đồng thời mở rộng độ rộng khung tin nhắn theo chiều rộng văn bản chuẩn.

## [1.1.47] - 2026-12-28

### Fixed

- Sửa lỗi không hiện thông báo và không đếm tin chưa đọc trên Windows khi đang mở cửa sổ ZepLao (xem cuộc trò chuyện khác) mà có tin nhắn thời gian thực mới từ người lạ hoặc hội thoại mới chưa có lịch sử trước đó.

## [1.1.46] - 2026-12-28

### Fixed

- Sửa lỗi cuộc gọi thoại/video đã nghe trên điện thoại vẫn bị hiển thị nhầm là **Cuộc gọi nhỡ** / **Bạn bị nhỡ**: bỏ tạo tin gọi nhỡ giả khi cuộc gọi được trả lời hoặc kết thúc trên thiết bị khác, phân tích đầy đủ thời lượng và loại thoại/video cho tin cuộc gọi từ máy chủ Zalo.
- Đồng bộ trạng thái **đã xem** từ điện thoại theo thời gian thực qua `clearUnreads`, sự kiện tự xem (`seen` / `seenMsgs`) và tin nhắn trả lời gửi từ điện thoại, tự động xóa số tin chưa đọc và lưu mốc đã đọc xuống SQLite.

## [1.1.45] - 2026-12-28

### Added

- Thêm popup **Kết bạn** cho phép nhập hoặc chỉnh sửa lời nhắn chào mừng (tối đa 150 ký tự, tùy chọn bỏ trống để dùng lời chào mặc định) khi gửi lời mời kết bạn mới từ khung chat người lạ, tìm số điện thoại và thẻ liên hệ.

### Fixed

- Sửa lỗi badge số tin chưa đọc (thanh điều hướng trái, tiêu đề cửa sổ, khay hệ thống, taskbar và thư mục chat) bị lệch với danh sách **Chưa đọc** do cộng cả tin chưa đọc của các cuộc trò chuyện đang ẩn.
- Đồng bộ lại số tin chưa đọc khi tin nhắn được đọc trên thiết bị khác, khi mở khoá hội thoại ẩn hoặc khi đánh dấu đã đọc thủ công.

## [1.1.44] - 2026-12-25

### Fixed

- Khôi phục nút **Đã ghim** trên thanh hội thoại (tính cả **Cloud của tôi** và các hội thoại người dùng đã ghim).
- Bấm **Đã ghim** bật/tắt chế độ lọc danh sách chỉ hiển thị các hội thoại đã ghim, hiển thị rõ trạng thái đang lọc giống nút **Chưa đọc**.

## [1.1.43] - 2026-12-25

### Fixed

- Made the **Đã ghim** sidebar count clickable to list pinned messages from local message history, with navigation to the matching conversation.

## [1.1.42] - 2026-12-24

### Fixed

- The unread filter now searches across conversation types and folders, and includes manually marked unread conversations after loading.
- Incoming notification popups no longer take keyboard focus away from the message composer when they appear.
- Removed unread badge entries for conversations that no longer exist after thread merging.

## [1.1.41] - 2026-12-24

### Added

- Nút **Chưa đọc** trên danh sách hội thoại, dùng kết hợp được với Tất cả, Cá nhân, Nhóm và thư mục chat. Hội thoại vừa mở vẫn nằm trong danh sách cho đến khi mở hội thoại khác.

### Fixed

- Rê chuột lên biểu cảm để xem tên người thả và số lượt của từng người.
- Căn số hội thoại đã ghim thẳng hàng với nút lọc, không còn lệch so với các tab.

## [1.1.40] - 2026-12-22

### Fixed

- Show a phone number and its matching Zalo contact in one bubble, without a second avatar and raw JSON. Standalone contacts still appear separately.

## [1.1.39] - 2026-12-21

### Added

- Bảng Emoji trước các nhãn dán. Chọn biểu tượng để chèn tại con trỏ hoặc thay đoạn đang chọn trong tin nhắn.

## [1.1.38] - 2026-12-21

- Sửa lỗi Zalo trên điện thoại hiển thị lượt nhắc trong nhóm dưới dạng chữ thường. Khi chọn thành viên từ danh sách hoặc trả lời tin nhắn, ZepLao gửi kèm mã thành viên và vị trí được nhắc, kể cả khi phía trước có emoji.

## [1.1.37] - 2026-12-18

- Hiển thị danh thiếp Zalo thay cho liên kết chứa dữ liệu thô. Nhận diện số di động Việt Nam trong tin nhắn đang xem và cho phép nhắn tin, kết bạn hoặc sao chép số ngay trong cuộc trò chuyện.

## [1.1.36] - 2026-12-18

- Sao chép ảnh để dán trực tiếp vào ứng dụng khác. Copy tin nhắn ảnh kèm cả chú thích nếu có.

## [1.1.35] - 2026-12-17

- Sửa lỗi ảnh PNG hợp lệ bị nhận nhầm là SVG và hiện ô Lỗi ảnh.
- Hiển thị và xử lý các nút chọn trên thẻ tin nhắn Zalo OA dạng ZInstant.
- Cảm ơn [nthuc](https://github.com/nthuc) đã phân tích nguyên nhân và đề xuất hai bản vá trong [issue #3](https://github.com/tuancris/zeplao/issues/3).

## [1.1.34] - 2026-12-17

- Thêm Chặn, Bỏ chặn và Hủy kết bạn. Quản lý danh sách đã chặn trong Cài đặt → Quyền riêng tư. ([#1](https://github.com/tuancris/zeplao/issues/1))
- Hiển thị ảnh vừa gửi trong khung chat, kể cả ảnh gửi theo album. Giữ ảnh xem trước khi tin nhắn được cập nhật từ Zalo. ([#2](https://github.com/tuancris/zeplao/issues/2))
- Cho phép từng hồ sơ ZepLao đăng ký khởi động cùng Windows, đồng thời khôi phục các kết nối nền của tài khoản đã lưu. ([#2](https://github.com/tuancris/zeplao/issues/2))
- Hiển thị các nút có trong dữ liệu tin nhắn Zalo OA và mở liên kết được hỗ trợ. Một số thao tác OA chỉ có trên Zalo điện thoại. ([#2](https://github.com/tuancris/zeplao/issues/2))

## [1.1.33] - 2026-12-16

- Nhật ký chỉ hiển thị bài đăng từ dữ liệu Nhật ký trên máy. Ảnh trò chuyện, ảnh đại diện và tiểu sử không còn được ghép thành bài đăng.
- Lọc tường theo tài khoản và gộp ảnh trùng đường dẫn trong kho ảnh trò chuyện.
- Đặt nút tìm số điện thoại dưới thông tin tra cứu để tránh che số.


## [1.1.32] - 2026-12-16

- Show the total group size even when Zalo limits which members you can see. Refresh the list when visibility changes and update the count when members leave.

## [1.1.31] - 2026-12-16

- Highlight selected text in blue in dark mode so the selection is visible in both sent and received messages.

## [1.1.30] - 2026-12-15

- Start a direct chat from a group member name, a profile, a mention or a phone lookup, even before the first message. Recipient privacy settings still apply. Switch back to Messages and preserve the previous draft.
- Show group owner and admin roles below the name and reserve room for member actions. Hover over a shortened name to see it in full.

## [1.1.29] - 2026-12-15

- Open downloads the attachment to your configured folder and launches the saved document in its default desktop app. Save remains download-only. In-chat preview and the full viewer are still available via Preview.
- Unsupported file types are saved without launching automatically.

## [1.1.28] - 2026-12-15

- Open supported attachments directly in ZepLao. Preview Excel files faster and browse full sheets with virtual scrolling, search and copy.
- Open a private, local browser view from the document window and download the original file. PDF uses the browser viewer, Word shows extracted text and spreadsheets show cell values.

## [1.1.27] - 2026-12-15

- Reconcile incoming messages stored under a legacy client ID with live packets carrying both IDs, including when reopening cached conversations. Keep distinct server messages separate.

## [1.1.26] - 2026-12-15

- Reconcile replayed messages and existing duplicate cache entries when phone history and live delivery use different sender identifiers. Preserve separate messages with distinct server IDs.
- Choose a download folder from Data Management or General Settings. Files, photos and videos use that destination, including cached videos. Default downloads follow relocated storage under Zalo Received Files. Custom folders are preserved and existing downloads stay in place.

## [1.1.25] - 2026-12-14

### Fixed

- Place the caret after the automatic @mention when replying to a group message on Windows and macOS, so typing continues after the recipient's name.

## [1.1.24] - 2026-12-11

### Fixed

- Show group member names in synced phone history on Windows and macOS. Opening a group also repairs names in previously synced messages when Zalo can resolve the sender. No new sync is needed.
- Warn when a file type such as .exe cannot be sent directly through Zalo. If a supported attachment fails to send, show the error and keep the failed file available to retry in the open conversation.

## [1.1.23] - 2026-12-11

### Fixed

- Open the actual download folder and select the saved file from the download notification on Windows and macOS, including paths with spaces and Vietnamese names. If the file can no longer be selected, open its containing folder when available.

## [1.1.22] - 2026-12-10

### Fixed

- Refresh posting permissions when opening a group and while viewing it on Windows and macOS. The message composer follows the latest group settings after an owner unlocks or locks posting.
- Include the saved-session renewal, mention picker, and sign-in screen fixes from local builds 1.1.19 through 1.1.21.

## [1.1.21] - 2026-12-09

### Fixed

- Stay signed in across days. ZepLao now keeps the refresh token (`zpw_kt`) that Zalo returns at login and renews `zpw_sek` through `/api/exta/rnw` like Zalo PC: at startup, every 30 minutes while running, and when a background account starts listening. Before, only `zpw_sek` was saved, so the session died on the server after one to two days and the next start showed the QR screen.
- When Zalo has revoked a saved session, "Đăng nhập" on the saved-account screen requests a QR code right away instead of showing an error.
- Log WebSocket close frames so a session signed out from another device can be diagnosed.

## [1.1.19] - 2026-12-07

### Fixed

- Close the mention picker after inserting a group member so the next Enter sends the message in the default keyboard mode.
- Use a consistent trash icon for removing a saved account on the sign-in screen.

## [1.1.18] - 2026-12-07

### Fixed

- Redraw the Windows unread badge on the taskbar and in the notification area with hinted Segoe UI Bold, so the number is as sharp as other Windows text. Counts above 99 show "99+" at 125 % display scaling and above, and "9+" on the 16 px badge at 100 %. macOS is unchanged.

## [1.1.17] - 2026-12-07

### Fixed

- Draw larger, high-contrast unread counts at the Windows taskbar and notification-area icon sizes.

## [1.1.16] - 2026-12-07

### Fixed

- Reopen the last signed-in account after a restart or update. Preserve the session when Zalo cannot be reached, and request a new QR code only when selected on the saved-account screen.
- Show readable Windows unread counts on both the taskbar and the notification-area icon.

## [1.1.15] - 2026-12-06

### Fixed

- Preserve available photo links when importing phone backups, and fill in missing links on previously imported messages when syncing again.
- Show when an imported photo has no source in the synced data.

## [1.1.14] - 2026-12-05

### Fixed

- Install in-app macOS updates in place and reopen ZepLao without opening Finder.
- Update the macOS Dock badge for live messages in new conversations, even with notification alerts disabled.

### Changed

- Map the macOS system CJK fallback font from disk and avoid cloning chat history during incoming message merges.

## [1.1.13] - 2026-12-05

### Changed

- Decode chat images near the visible scroll area on macOS to reduce image and GPU memory.
- Pause chat painting and release cached textures when macOS fully covers or hides the window. Message processing continues in the background.

## [1.1.12] - 2026-12-05

### Fixed

- Keep chat bubbles inset and fit the send button beside the composer at narrow and full-screen sizes.
- Show the unread count on the macOS Dock and Windows taskbar or tray independently of notification alerts.

### Changed

- Reduce the macOS image texture budget and release unused memory when the window is idle, while keeping message delivery running.

## [1.1.11] - 2026-12-05

### Fixed

- Use the native macOS window controls and system resizing for the main window.
- Keep the login QR at a stable size as the macOS window opens, resizes, or enters full screen.

## [1.1.10] - 2026-12-05

### Fixed

- The macOS installer places ZepLao on the left and Applications on the right, with a drag arrow between them.
- The mounted installer uses the ZepLao icon in Finder and on the desktop.

## [1.1.9] - 2026-12-03

### Fixed

- A single paste shortcut adds clipboard images or files to the composer only once.

## [1.1.8] - 2026-12-03

### Added

- **Incremental phone sync, like Zalo PC.** After the first full sync, ZepLao only asks the phone for
  missing ranges: time when the app was closed or offline, and conversations from sessions that failed.
  If nothing is missing, sync finishes immediately without contacting the phone.
- **Settings → Message sync → Sync everything again** to request the full history on demand.
- Per-account sync state in `accounts/<uin>_sync_state.json`.

### Fixed

- Conversations in a failed sync session are retried on the next sync instead of being lost.
- Sync error lines, error codes and the conversations of failed sessions are copied to
  `sync_errors.log`, so they are no longer lost when `sync_debug.log` is trimmed.

### Performance

- Imported messages are written in batches and the chat list is saved at most every 4 s during sync.

## [1.1.7] - 2026-12-03

### Fixed

- **Phone-history sync (Sync V2) rewritten to match Zalo PC 26.11.20.** The request inherited from
  ctdozlite put every conversation (~500) into a single `590` command, which the server never answered.
  ZepLao now follows Zalo PC: conversation list first, then the latest 10 chats, then all messages in
  sessions of 30 conversations, with increasing `ussidx`, a separate key pair per session,
  `limit 2147483647`, a per-chat `to` timestamp and `priority 2`. Tested: 157,359 messages imported
  over V2 in about 3.5 minutes.
- Waits 45 s for the phone's first reply before falling back to V1 (was 10 s).

## [1.1.6] - 2026-12-03

### Fixed

- The first phone-history sync loads conversation IDs before requesting messages, even when started immediately after QR login.
- A manual phone-history sync can be requested while the automatic server-history sync is running. The completion message reports how many messages came from the phone.

## [1.1.5] - 2026-12-03

### Fixed

- Hidden conversations now sync from Zalo, including hidden groups. If the request fails, ZepLao keeps the previously known hidden list.
- Locked conversations stay out of the chat list and regular name and message search results. Enter your Zalo PIN in the search box to reveal them.

## [1.1.4] - 2026-12-03

### Performance

- **Much lower RAM:** about 60–75 MB in active use and about 10 MB in the background on Windows 11 (previously 200–280 MB with one account).
- Chat-list saves are batched (at most once every 1.5 s) instead of cloning and rewriting the whole list on every event; pending changes are flushed on logout, account switch and exit.
- Windows Segment Heap enabled via the application manifest.
- Memory is trimmed after ~20 s in the background (minimized, in the tray or unfocused).
- Image and avatar cache limit reduced from 64 MB to 32 MB.
- Idle CPU usage is now close to 0%. Added `perf:` log lines that report when the UI redraws more often than expected.
- Notification sounds play in-process instead of spawning PowerShell (~60 MB per sound).

### Fixed

- **Choosing a folder** opens the native Explorer folder picker instantly (it used to start PowerShell and freeze the app for up to a minute), opens at the current folder, and no longer flashes white.
- Moving the data folder runs in the background without freezing the UI.
- **Downloaded files** now go to **Settings → General → Download folder** (default `Downloads\Zalo Received Files`, like Zalo PC) instead of `Documents\media\<account id>\files`.
- QR login card: square frame that hugs the code, with less white border.

## [1.1.0] - 2026-12-03

First public release of ZepLao, built on and extending
[ctdozlite](https://github.com/ctdoteam1110/ctdozlite) v0.1.5.

### Changes from ctdozlite

- **Name and branding:** the app is renamed ZepLao, with a new "Z" icon.
- **Data folder:** `%LOCALAPPDATA%\ZepLao` on Windows and `~/Library/Application Support/ZepLao` on macOS, so the executable can live anywhere and updates never touch your data.
- **Windows installer** (Inno Setup, English and Vietnamese UI with a language picker), no admin rights required, with a disclaimer page.
- **Updates:** checks ZepLao's GitHub Releases. On the build machine, local builds take priority.
- **Syncing old messages from the phone:**
  - Reads the sync module directly from newer Zalo PC versions (packed inside `app.asar`).
  - Late-arriving sync packages are still imported. Packages that cannot be decrypted are deleted on the server instead of being re-sent forever.
  - Sync keys are stored outside the account folder, so logging out no longer loses them.
  - Supports the ZDB4.0 version 1 backup format.
  - Only tracks the sync session it started; no longer closes sessions belonging to other devices.
  - More detailed logging for every sync step.
- **Login:** the QR code appears immediately instead of waiting (sometimes up to 2 minutes) for the previous account's tasks.
- **Voice messages** play inline in the chat; click again to stop. Old voice messages are no longer misdetected as videos.
- **UI:** camera icon button for video calls; redesigned Log out and Update dialogs.
- **Restart-after-update fix:** the new version waits for the old one to exit fully before starting.
- **License:** distributed under the MIT License (ctdozlite is MIT OR Apache-2.0; ZepLao uses the MIT option).

### Not included

- No Zalo PC modules, source code or assets are bundled. Syncing old messages requires Zalo PC to be installed on the machine.
