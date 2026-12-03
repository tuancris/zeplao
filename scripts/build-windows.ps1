# Builds ZepLao for Windows into dist\:
#   ZepLao-<version>-windows-x64-setup.exe     bộ cài Inno Setup
#   ZepLao-<version>-windows-x64-portable.exe  exe chạy ngay (bản app tự cập nhật dùng file này)
#   ZepLao-<version>-windows-x64-portable.zip  exe + giấy phép + tuyên bố miễn trừ trách nhiệm
#
# Outside CI it also publishes the build to the local update feed (%LOCALAPPDATA%\ZepLao\updates):
# ZepLao running on this machine shows "Có bản ZepLao mới" within ~15 seconds.
#
# Usage: double-click scripts\build-windows.bat, or
#   powershell -ExecutionPolicy Bypass -File scripts\build-windows.ps1 [-Notes "Sửa ..."] [-NoBump]
#
# -NoBump   keep the version in Cargo.toml (by default the patch number goes up by one,
#           otherwise the app would not see the build as newer).
# -Notes    text shown in the update dialog.
param(
    [switch]$NoBump,
    [string]$Notes = ''
)
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [System.Text.Encoding]::UTF8
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root

$cargoToml = Join-Path $root 'Cargo.toml'
$text = [System.IO.File]::ReadAllText($cargoToml)
$m = [regex]::Match($text, '(?m)^version = "(\d+)\.(\d+)\.(\d+)"')
if (-not $m.Success) { throw 'Không đọc được version trong Cargo.toml' }
$version = "$($m.Groups[1].Value).$($m.Groups[2].Value).$($m.Groups[3].Value)"
if (-not $NoBump) {
    $version = "$($m.Groups[1].Value).$($m.Groups[2].Value).$([int]$m.Groups[3].Value + 1)"
    $text = $text.Substring(0, $m.Index) + "version = `"$version`"" + $text.Substring($m.Index + $m.Length)
    [System.IO.File]::WriteAllText($cargoToml, $text, (New-Object System.Text.UTF8Encoding($false)))
}
Write-Host "== ZepLao $version ==" -ForegroundColor Cyan

$cargo = Get-Command cargo -ErrorAction SilentlyContinue
if ($cargo) { $cargo = $cargo.Source } else {
    $cargo = Join-Path $env:USERPROFILE '.cargo\bin\cargo.exe'
    if (-not (Test-Path $cargo)) { throw 'Không tìm thấy cargo (Rust). Cài Rust tại https://rustup.rs' }
}
# opus/sqlite are built with CMake; pip installs it under the user Scripts folder.
if (-not (Get-Command cmake -ErrorAction SilentlyContinue)) {
    $pyScripts = Get-ChildItem (Join-Path $env:APPDATA 'Python') -Directory -ErrorAction SilentlyContinue |
        ForEach-Object { Join-Path $_.FullName 'Scripts' } | Where-Object { Test-Path (Join-Path $_ 'cmake.exe') } |
        Select-Object -First 1
    if ($pyScripts) { $env:PATH = "$pyScripts;$env:PATH" }
}

Write-Host '-- cargo build --release --bin ZepLao' -ForegroundColor Cyan
# cargo ghi tiến độ ra stderr; với 'Stop' PowerShell 5.1 coi đó là lỗi khi output bị chuyển hướng.
$ErrorActionPreference = 'Continue'
& $cargo build --release --bin ZepLao 2>&1 | ForEach-Object { "$_" }
$ErrorActionPreference = 'Stop'
if ($LASTEXITCODE -ne 0) { throw "cargo build lỗi (mã $LASTEXITCODE)" }
$exe = Join-Path $root 'target\release\ZepLao.exe'
if (-not (Test-Path $exe)) { throw "Không thấy $exe" }

# Copy into dist\ next to the source.
$dist = Join-Path $root 'dist'
New-Item -ItemType Directory -Force -Path $dist | Out-Null
Get-ChildItem $dist -Filter 'ZepLao-*' -ErrorAction SilentlyContinue | Remove-Item -Force
$named = "ZepLao-$version.exe"
Copy-Item $exe (Join-Path $dist "ZepLao-$version-windows-x64-portable.exe") -Force
$zipStage = Join-Path $dist 'zip-stage'
New-Item -ItemType Directory -Force -Path $zipStage | Out-Null
Copy-Item $exe (Join-Path $zipStage 'ZepLao.exe') -Force
Copy-Item (Join-Path $root 'LICENSE') (Join-Path $zipStage 'LICENSE.txt') -Force
Copy-Item (Join-Path $root 'packaging\windows\disclaimer.en.txt') (Join-Path $zipStage 'DISCLAIMER.txt') -Force
Copy-Item (Join-Path $root 'packaging\windows\disclaimer.vi.txt') (Join-Path $zipStage 'DISCLAIMER.vi.txt') -Force
Compress-Archive -Path (Join-Path $zipStage '*') -DestinationPath (Join-Path $dist "ZepLao-$version-windows-x64-portable.zip") -Force
Remove-Item $zipStage -Recurse -Force

# Bộ cài next-next (Inno Setup): dist\ZepLao-<version>-windows-x64-setup.exe
$iscc = @(
    (Join-Path $env:LOCALAPPDATA 'Programs\Inno Setup 6\ISCC.exe'),
    (Join-Path ${env:ProgramFiles(x86)} 'Inno Setup 6\ISCC.exe'),
    (Join-Path $env:ProgramFiles 'Inno Setup 6\ISCC.exe')
) | Where-Object { $_ -and (Test-Path $_) } | Select-Object -First 1
$setup = $null
if ($iscc) {
    Write-Host '-- Inno Setup: tạo bộ cài' -ForegroundColor Cyan
    & $iscc /Q "/DMyAppVersion=$version" (Join-Path $root 'packaging\windows\ZepLao.iss')
    if ($LASTEXITCODE -ne 0) { throw "Inno Setup lỗi (mã $LASTEXITCODE)" }
    $setup = Join-Path $dist "ZepLao-$version-windows-x64-setup.exe"
} else {
    if ($env:CI) { throw 'Thiếu Inno Setup (ISCC.exe)' }
    Write-Host 'Không thấy Inno Setup (winget install JRSoftware.InnoSetup) - bỏ qua bộ cài.' -ForegroundColor Yellow
}

# GitHub Actions: chỉ cần các file trong dist\, không đụng tới thư mục cập nhật của máy build.
if ($env:CI) { Write-Host "XONG: ZepLao $version"; exit 0 }

# Publish to the in-app update feed. Exe and notes first, version file last, so the app never
# sees a version whose exe is still being copied.
$feed = Join-Path $env:LOCALAPPDATA 'ZepLao\updates'
New-Item -ItemType Directory -Force -Path $feed | Out-Null
Copy-Item $exe (Join-Path $feed $named) -Force
Get-ChildItem $feed -Filter 'ZepLao-*.exe' | Where-Object { $_.Name -ne $named } | Remove-Item -Force
if (-not $Notes) { $Notes = "Bản build ngày $(Get-Date -Format 'dd/MM/yyyy HH:mm')" }
[System.IO.File]::WriteAllText((Join-Path $feed 'release-notes.txt'), $Notes, (New-Object System.Text.UTF8Encoding($false)))
Set-Content -Path (Join-Path $feed 'latest-version') -Value $version -Encoding ascii

$size = [math]::Round((Get-Item $exe).Length / 1MB, 1)
Write-Host ''
Write-Host "XONG: ZepLao $version ($size MB) đã sẵn sàng cập nhật." -ForegroundColor Green
if ($setup) { Write-Host "Bộ cài: $setup" -ForegroundColor Green }
Write-Host "Mở ZepLao -> app tự báo 'Có bản ZepLao mới' trong ~15 giây (hoặc Cài đặt -> Kiểm tra cập nhật)."
