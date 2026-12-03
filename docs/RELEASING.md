# Releasing

Releases are built by GitHub Actions on GitHub's Windows and macOS runners, so no Mac is needed.

1. Update `version` in `Cargo.toml`, e.g. `1.1.1`.
2. Add a `## [1.1.1] - YYYY-MM-DD` section at the top of `CHANGELOG.md`. Its content becomes the release notes.
3. Commit, tag and push:
   ```bash
   git commit -am "Release v1.1.1"
   git tag v1.1.1
   git push origin main --tags
   ```
4. The **Release** workflow (`.github/workflows/release.yml`) runs the tests and builds:
   - Windows: `ZepLao-1.1.1-windows-x64-setup.exe`, `-portable.exe`, `-portable.zip`
   - macOS: `ZepLao-1.1.1-macos-universal.dmg`
   - `SHA256SUMS.txt` and `latest.json`
5. The new version appears on the [Releases](https://github.com/tuancris/zeplao/releases) page.
   Running copies of ZepLao pick it up within 30 minutes (or immediately via
   **Settings → Update → Check for updates**).

The tag must match the version in `Cargo.toml`, otherwise the workflow stops.

## Pulling fixes from ctdozlite

When Zalo changes its protocol, the upstream project usually fixes it first. ZepLao's git history
starts fresh and is not connected to ctdozlite, so port fixes by comparing and applying changes by hand:

```bash
git clone https://github.com/ctdoteam1110/ctdozlite.git ../ctdozlite
cd ../ctdozlite && git log --oneline v0.1.5..origin/main   # what changed since the version ZepLao is based on
git diff v0.1.5..origin/main -- src/                       # then apply what's needed to ZepLao
```

Record the ctdozlite version you synced with in `CHANGELOG.md`.
