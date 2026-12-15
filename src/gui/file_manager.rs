use std::path::Path;

use anyhow::{anyhow, ensure, Context, Result};

fn can_launch(path: &Path) -> bool {
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    matches!(
        ext.as_str(),
        "pdf"
            | "doc"
            | "docx"
            | "xls"
            | "xlsx"
            | "xlsm"
            | "xlsb"
            | "ppt"
            | "pptx"
            | "odt"
            | "ods"
            | "odp"
            | "csv"
            | "tsv"
            | "rtf"
            | "txt"
            | "md"
            | "log"
            | "json"
            | "png"
            | "jpg"
            | "jpeg"
            | "webp"
            | "gif"
            | "mp3"
            | "mp4"
            | "wav"
            | "mov"
            | "zip"
            | "rar"
            | "7z"
    )
}

pub(super) fn open_download(path: &Path) -> Result<()> {
    ensure!(
        path.is_absolute() && path.is_file(),
        "Không tìm thấy tệp vừa tải"
    );
    ensure!(can_launch(path), "Định dạng này chỉ hỗ trợ lưu về máy");
    #[cfg(windows)]
    unsafe {
        use windows::Win32::System::Com::{
            CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED,
        };
        // Preserve Office Protected View for documents downloaded from the internet.
        let mut zone = path.as_os_str().to_owned();
        zone.push(":Zone.Identifier");
        std::fs::write(zone, b"[ZoneTransfer]\r\nZoneId=3\r\n")?;
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        let result = open_default(path);
        CoUninitialize();
        result
    }
    #[cfg(target_os = "macos")]
    open_default(path)
}

#[test]
fn launch_checks_the_final_extension() {
    for name in ["Bảng giá (1).XLSX", "a.pdf", "a.docx"] {
        assert!(can_launch(Path::new(name)));
    }
    for name in [
        "a.xlsx.exe",
        "a.pdf.lnk",
        "a.cmd",
        "a.command",
        "a.app",
        "a",
    ] {
        assert!(!can_launch(Path::new(name)));
    }
}

pub(super) fn reveal(path: &Path) -> Result<()> {
    #[cfg(windows)]
    use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};

    let parent = containing_folder(path)?;

    // The caller runs this on a dedicated thread so shell operations can use an STA.
    #[cfg(windows)]
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
    }
    let result = if path.is_file() && select_file(path).is_ok() {
        Ok(())
    } else {
        open_default(parent).with_context(|| format!("could not open {}", parent.display()))
    };
    #[cfg(windows)]
    unsafe {
        CoUninitialize();
    }
    result
}

fn containing_folder(path: &Path) -> Result<&Path> {
    ensure!(path.is_absolute(), "expected an absolute download path");
    let parent = path
        .parent()
        .ok_or_else(|| anyhow!("missing parent folder"))?;
    ensure!(
        parent.is_dir(),
        "folder no longer exists: {}",
        parent.display()
    );
    Ok(parent)
}

#[cfg(windows)]
fn select_file(path: &Path) -> Result<()> {
    use windows::core::PCWSTR;
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::UI::Shell::{SHOpenFolderAndSelectItems, SHParseDisplayName};

    let path = wide_path(path);
    unsafe {
        let mut item = std::ptr::null_mut();
        let result = SHParseDisplayName(PCWSTR(path.as_ptr()), None, &mut item, 0, None)
            .and_then(|()| SHOpenFolderAndSelectItems(item, None, 0));
        CoTaskMemFree(Some(item.cast()));
        result?;
    }
    Ok(())
}

#[cfg(windows)]
fn open_default(path: &Path) -> Result<()> {
    use windows::core::{w, PCWSTR};
    use windows::Win32::UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL};

    let path = wide_path(path);
    let result = unsafe {
        ShellExecuteW(
            None,
            w!("open"),
            PCWSTR(path.as_ptr()),
            None,
            None,
            SW_SHOWNORMAL,
        )
    };
    ensure!(result.0 > 32, "ShellExecuteW returned {}", result.0);
    Ok(())
}

#[cfg(windows)]
fn wide_path(path: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;

    path.as_os_str().encode_wide().chain([0]).collect()
}

#[cfg(target_os = "macos")]
fn select_file(path: &Path) -> Result<()> {
    let status = std::process::Command::new("/usr/bin/open")
        .arg("-R")
        .arg(path)
        .status()?;
    ensure!(status.success(), "Finder reveal failed: {status}");
    Ok(())
}

#[cfg(target_os = "macos")]
fn open_default(path: &Path) -> Result<()> {
    let status = std::process::Command::new("/usr/bin/open")
        .arg(path)
        .status()?;
    ensure!(status.success(), "Open failed: {status}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uses_the_saved_files_parent_even_if_the_file_was_moved() {
        let parent = std::env::temp_dir();
        let path = parent.join("Hướng dẫn Odoo, bản sao (1).pdf");
        assert_eq!(containing_folder(&path).unwrap(), parent);
    }

    #[test]
    fn rejects_relative_paths_and_missing_folders() {
        assert!(containing_folder(Path::new("file.pdf")).is_err());
        let missing = std::env::temp_dir().join(format!(
            "zeplao-missing-folder-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        assert!(containing_folder(&missing.join("file.pdf")).is_err());
    }
}
