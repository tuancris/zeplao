<p align="center">
  <img src="src/assets/app_icon.png" width="112" alt="ZepLao icon">
</p>

<h1 align="center">ZepLao</h1>

<p align="center">
  <b>A lightweight, multi-account desktop messenger for Windows and macOS, compatible with Zalo.</b><br>
  Written in Rust. No Electron, no embedded browser — it starts fast and uses very little RAM.
</p>

<p align="center">
  <a href="https://github.com/tuancris/zeplao/releases/latest"><img src="https://img.shields.io/github/v/release/tuancris/zeplao?label=download" alt="Download"></a>
  <a href="https://github.com/tuancris/zeplao/actions/workflows/ci.yml"><img src="https://github.com/tuancris/zeplao/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <img src="https://img.shields.io/badge/platform-Windows%20%7C%20macOS-blue" alt="Windows | macOS">
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-green" alt="MIT"></a>
</p>

> [!CAUTION]
> **ZepLao is not a product of VNG or Zalo.** It is not developed, sponsored, endorsed or supported by
> VNG Corporation or Zalo. It is an unofficial, open-source client. **Using ZepLao may cause Zalo to
> restrict or lock your account.** Please read the [Disclaimer](#disclaimer) before installing.

ZepLao is built on, and extends, **[ctdozlite](https://github.com/ctdoteam1110/ctdozlite)** by
ctdoteam1110. All of the work that talks to Zalo's servers — QR login, WebSocket, encryption,
history sync, calls — comes from ctdozlite. ZepLao focuses on the multi-account experience,
installation, auto-updates and bug fixes. See [Credits](#credits) and
[What ZepLao fixes in phone-history sync](#what-zeplao-fixes-in-phone-history-sync).

The source code is released under the **[MIT License](LICENSE)**. The license covers only the code
of ZepLao and ctdozlite. It **grants no rights whatsoever to VNG's Zalo software, trademarks or
services**. This repository and its releases **do not contain** the Zalo installer, any Zalo module
or any account data.

---

## Why ZepLao

Zalo PC is built on Electron, so every window carries a full Chromium browser, and a second account
needs a second copy of Zalo. ZepLao is a single native program: the UI is drawn with
[egui](https://github.com/emilk/egui) and messages are stored in SQLite.

| | ZepLao |
|---|---|
| RAM in active use (one account, chats and images open) | **~60–75 MB** |
| RAM while in the background (minimized, in the tray or another window focused) | **~10 MB** |
| CPU while idle | ~0% |
| Multiple accounts | One program, one window |

<sub>Measured with ZepLao 1.1.4 on Windows 11, one logged-in account, using the "Memory (active private
working set)" column in Task Manager. After about 20 seconds in the background ZepLao hands unused
memory back to Windows; it comes back instantly when you return to the window. Your numbers will vary
with the images, stickers and chats you have open.</sub>

### How it stays light

- **Native UI, no browser engine.** The interface is drawn with egui on the GPU; there is no Chromium,
  no Node.js and no per-account browser process.
- **Batched saves.** Bursts of incoming messages are coalesced into at most one database write every
  1.5 s instead of copying and rewriting the whole chat list on every event.
- **Windows Segment Heap** is enabled in the executable manifest, which returns freed memory to the OS
  and fragments less.
- **Background trim.** When the window is hidden or unfocused, caches are released and the working set
  is trimmed.
- **Bounded caches.** Decoded images and avatars are capped at 32 MB and reloaded from disk on demand.
- **No helper processes.** Notification sounds, folder pickers and voice playback run in-process.

## Features

- **Multiple accounts on one machine.** The active account runs fully; background accounts keep a light connection so you still get new-message alerts. Each account has its own data.
- **Messaging:** 1-on-1 chats, groups and "My Cloud"; send images (paste with `Ctrl+V`), files and stickers; reply, forward, react, pin, recall.
- **Voice messages** play inline: click to play, click again to stop.
- **Voice and video calls**, 1-on-1 (video needs [ffmpeg](#4-video-calls-need-ffmpeg)).
- **Sync old messages from your phone** (requires [Zalo PC installed](#requirements)).
- **Local message storage:** chats show up instantly on launch, no waiting to reload.
- **System tray and notifications:** close the window and keep receiving messages.
- **Auto-update** from the [Releases](https://github.com/tuancris/zeplao/releases) page.

> The app's interface is currently in Vietnamese.

## Requirements

| | |
|---|---|
| Operating system | Windows 10/11 (64-bit) or macOS 11+ (Apple Silicon and Intel) |
| **Official Zalo PC** | **Required to sync old messages from your phone.** It only needs to be installed — you don't have to open it or log in. Download at [zalo.me/pc](https://zalo.me/pc). |
| ffmpeg | Optional, only for video calls |

Why Zalo PC? History sync uses a decryption module that ships inside the Zalo PC installer.
ZepLao **does not redistribute that module**; it only reads it in place from the Zalo PC you
installed on your own machine. Without Zalo PC you can still log in, chat and receive new
messages — you just can't pull old history from your phone.

## Installation

Download the latest version from **[Releases](https://github.com/tuancris/zeplao/releases/latest)**.

### Windows 10 / 11

1. Run `ZepLao-x.y.z-windows-x64-setup.exe`.
2. If Windows shows **"Windows protected your PC"**, click **More info → Run anyway**. This appears because the installer is not code-signed.
3. If Setup asks whether to continue, click **Yes**. Choose the installer language (**English** or **Tiếng Việt**; it defaults to your Windows language).
4. Read the disclaimer, accept it, then click **Next → Install**. No admin rights needed.

Portable option: download `ZepLao-x.y.z-windows-x64-portable.zip`, extract it and run `ZepLao.exe`.

### macOS 11+

1. Open `ZepLao-x.y.z-macos-universal.dmg` and drag **ZepLao** into **Applications**.
2. The app is not notarized by Apple, so the first launch is blocked. Go to **System Settings → Privacy & Security** and click **Open Anyway**, or run:
   ```bash
   xattr -dr com.apple.quarantine /Applications/ZepLao.app
   ```

## Usage

### 1. Log in

Open ZepLao, scan the QR code with the Zalo app on your phone and confirm. Next time the app
opens straight into your chats.

### 2. Add another account

Choose **Add account** (in the account menu, or **Settings → Saved accounts**) and scan the QR code
with that account's phone. Switch between accounts from the same menu.

### 3. Sync old messages from your phone

1. Install [Zalo PC](https://zalo.me/pc) if it isn't installed yet (no need to log in).
2. Open Zalo on your phone and leave it on the home screen.
3. In ZepLao go to **Settings → Message sync → Start sync**.
4. Your phone may show a progress bar or a confirmation prompt. Let it finish.
5. **Do not log out or remove the account while waiting**, or the sync package can no longer be decrypted.

Group and "My Cloud" messages are also fetched from the server, so ZepLao's progress bar may keep
running after your phone is done.

After the first full sync, pressing **Start sync** again only asks the phone for what is missing
(time when ZepLao was closed or offline, and conversations from a session that failed last time).
If nothing is missing, ZepLao finishes immediately without bothering your phone. Use
**Sync everything again** (*Đồng bộ lại toàn bộ*) in the same screen to request the full history again.

#### What ZepLao fixes in phone-history sync

Syncing old messages is the part of ctdozlite that ZepLao reworked the most. In ctdozlite v0.1.5 the
Sync V2 request (WebSocket command `590`) is built differently from what Zalo PC sends, and in our
testing the server never answered it. The phone stayed silent, the app fell back to the older V1
path after 10 seconds, and the result was "sometimes it works, sometimes it imports 0 messages".

We compared it, field by field, with what Zalo PC 26.11.20 sends during a successful sync:

| | ctdozlite v0.1.5 | Zalo PC 26.11.20 | ZepLao 1.1.8 |
|---|---|---|---|
| Conversations per `590` request | **All of them in one request** (~500 → ~40 KB) | 30 | **30** |
| Order of sessions | One "everything" request | Conversation list → latest 10 chats (100 msgs) → all messages in batches | **Same as Zalo PC** |
| `ussidx` | Always `0` | 0, 1, 2… | **0, 1, 2…** |
| Keys | One key pair for everything | One per session | **One per session** |
| `limit` / `to` | `100000` / same max value for every chat | `2147483647` / last message time of each chat | **Same as Zalo PC** |
| Wait for the phone | 10 s, then switch to V1 | Up to 15 min | **45 s for first reply, then V1** |
| Second sync | Full history again (`syncType: 0`) every time | Only missing ranges; skipped if nothing missing | **Only missing ranges; skipped if nothing missing** |
| Sessions that fail | Lost | Retried | **Retried on the next sync** |
| Error lines in the log | Cut off when the log grows | — | **Kept in a separate `sync_errors.log`** |

Result on a real account: ctdozlite-based builds (ZepLao ≤ 1.1.6) imported **0 messages** over V2 in
repeated attempts. ZepLao 1.1.7 imported **157,359 messages** in about 3.5 minutes, entirely over V2,
with the server acknowledging every `590` request.

<sub>This comparison is based on reading the ctdozlite v0.1.5 source and testing builds derived from
it on one account with one phone. Results may differ on other accounts, phones or Zalo versions, and
Zalo can change its protocol at any time. Thanks to ctdozlite for the protocol work this is built on.</sub>

### 4. Video calls need ffmpeg

Voice calls work out of the box. Video calls need ffmpeg:

- Windows: `winget install Gyan.FFmpeg`, or put `ffmpeg.exe` next to `ZepLao.exe`.
- macOS: `brew install ffmpeg`.

### 5. Where your data lives

Everything stays on your machine. ZepLao has no server of its own.

| | Windows | macOS |
|---|---|---|
| Login session, messages, cache | `%LOCALAPPDATA%\ZepLao` | `~/Library/Application Support/ZepLao` |
| Program | `%LOCALAPPDATA%\Programs\ZepLao` | `/Applications/ZepLao.app` |

The data folder contains your login session. **Never share it with anyone**, including when
reporting bugs. See [docs/SESSION_SECURITY.md](docs/SESSION_SECURITY.md).

### 6. Uninstall

- Windows: **Settings → Apps → ZepLao → Uninstall**. To also remove messages and login, delete `%LOCALAPPDATA%\ZepLao`.
- macOS: delete `ZepLao.app` and `~/Library/Application Support/ZepLao`.

It is a good idea to also open **Zalo on your phone → Settings → Account & Security → Logged-in
devices** and log the ZepLao session out of your account.

## Disclaimer

Read carefully before installing or using ZepLao. By installing or using ZepLao you confirm that
you have read, understood and agree to the following.

1. **No affiliation with VNG/Zalo.** ZepLao is an independent community project. It is not a product
   of VNG Corporation or Zalo and is not developed, sponsored, endorsed or supported by them.
   "Zalo" and related names and logos are trademarks of their respective owners and are mentioned
   only to describe compatibility.
2. **Unofficial client.** ZepLao connects to Zalo's servers as a third-party client. Zalo may treat
   the use of third-party software as a violation of its terms of service and may **restrict,
   suspend or permanently lock** your account. You bear this risk entirely. Do not use ZepLao for
   an important account if you cannot accept that risk.
3. **No Zalo software is distributed.** This repository and its releases contain no Zalo PC source
   code, modules, installers or assets. History sync only reads the module that already exists in the
   copy of Zalo PC the user installed on their own machine.
4. **No warranty.** The software is provided "AS IS", without warranty of any kind, express or
   implied. ZepLao may stop working at any time when Zalo changes its systems.
5. **Limitation of liability.** The authors and contributors are not liable for any damage arising
   from the use of ZepLao, including loss of data or messages, locked accounts, business interruption
   or any other indirect damage.
6. **Lawful use only.** Do not use ZepLao to send spam, harass, defraud, collect other people's data
   without authorization, or otherwise violate Vietnamese law or Zalo's terms. Users are responsible
   for all activity on their own accounts.
7. **Personal data.** ZepLao has no server and collects no data. The app only connects to Zalo's
   servers, and to GitHub to check for updates. Optional integrations (e.g. AI assistant, Telegram)
   send data only to services you configure yourself.
8. **Takedown requests.** If you represent VNG/Zalo or another rights holder and believe any content
   in this repository infringes your rights, please [open an issue](https://github.com/tuancris/zeplao/issues)
   or contact the maintainer. The content will be reviewed and removed promptly.

## Credits

- **[ctdozlite](https://github.com/ctdoteam1110/ctdozlite)** by ctdoteam1110, TIPC1110,
  Đỗ Thành ([thanhdo1110](https://github.com/thanhdo1110)) and contributors, dual-licensed
  MIT OR Apache-2.0; ZepLao uses it under the MIT option. ZepLao inherits its entire protocol layer,
  egui UI, SQLite storage and calling stack. See [CHANGELOG.md](CHANGELOG.md) for what ZepLao changed.
- `vendor/egui-winit`: a patched copy of [egui-winit](https://github.com/emilk/egui), MIT OR Apache-2.0.
- Emoji: [Twemoji](https://github.com/jdecked/twemoji) (CC-BY 4.0).
- Fonts: [Be Vietnam Pro](https://github.com/bettergui/BeVietnamPro), [Open Sans](https://github.com/googlefonts/opensans), [Noto Emoji](https://github.com/googlefonts/noto-emoji) (SIL OFL 1.1); icons by [Lucide](https://lucide.dev) (ISC).

## Building from source

```bash
git clone https://github.com/tuancris/zeplao.git
cd zeplao
cargo run --release --bin ZepLao
```

Installers: `scripts\build-windows.ps1` on Windows, `bash scripts/build-macos.sh` on macOS.
Details in [docs/BUILDING.md](docs/BUILDING.md); release process in [docs/RELEASING.md](docs/RELEASING.md).

## Contributing

Bug reports and pull requests are welcome in [Issues](https://github.com/tuancris/zeplao/issues).
When reporting a bug, **do not attach** `session.json`, your data folder, or screenshots showing
private messages.

## License

[MIT](LICENSE). Copyright © 2026 ctdoteam1110 / thanhdo1110 and ZepLao contributors.
The license does not apply to Zalo/VNG software, trademarks or services.
