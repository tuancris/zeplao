# Changelog

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project
follows [Semantic Versioning](https://semver.org/).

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
