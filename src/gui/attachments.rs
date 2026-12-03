//! Composer attachment queue: native multi-file / folder pickers, clipboard file lists and
//! thumbnail preparation for the pending-attachment strip above the composer.

use std::path::{Path, PathBuf};

use eframe::egui;

/// Upper bound on queued attachments, matching the official Zalo PC composer limit.
pub const MAX_PENDING_ATTACHMENTS: usize = 50;

/// Longest edge (px) of the decoded preview kept for each queued image.
const THUMB_EDGE: u32 = 128;

/// Which native dialog the attach controls open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PickMode {
    /// Multi-select dialog filtered to image types.
    Images,
    /// Multi-select dialog for any file type.
    Files,
    /// Folder dialog; every visible top-level file inside it is queued.
    Folder,
}

/// A file ready to be queued, with an optional decoded preview produced off the UI thread.
pub struct PreparedAttachment {
    pub path: PathBuf,
    /// `(width, height, thumbnail)` when the file decodes as an image.
    pub preview: Option<(u32, u32, egui::ColorImage)>,
}

/// A file waiting in the composer strip until the user presses Enter.
pub struct PendingAttachment {
    pub path: PathBuf,
    /// Original pixel size for images.
    pub dims: Option<(u32, u32)>,
    pub thumb: Option<egui::TextureHandle>,
}

/// Result of resolving a pick or paste into queueable files.
pub struct PreparedBatch {
    pub items: Vec<PreparedAttachment>,
    /// Files dropped because the batch exceeded [`MAX_PENDING_ATTACHMENTS`].
    pub truncated: usize,
}

/// Lowercase extensions sent as photos rather than generic files.
pub fn is_image_path(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .is_some_and(|e| matches!(e.as_str(), "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp"))
}

pub fn is_video_path(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .is_some_and(|e| matches!(e.as_str(), "mp4" | "mov" | "mkv" | "webm" | "avi" | "m4v"))
}

/// Still-photo types Zalo groups into an album; GIFs are sent standalone like Zalo Web.
fn is_album_photo(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .is_some_and(|e| matches!(e.as_str(), "png" | "jpg" | "jpeg" | "webp" | "bmp"))
}

/// For each path, its `(index, total)` slot in the album, or `None` when it is sent
/// standalone. An album forms only when at least two still photos are queued.
pub fn plan_album_slots(paths: &[PathBuf]) -> Vec<Option<(u32, u32)>> {
    let total = paths.iter().filter(|p| is_album_photo(p)).count();
    if total < 2 {
        return vec![None; paths.len()];
    }
    let total = total as u32;
    let mut next = 0u32;
    paths
        .iter()
        .map(|p| {
            is_album_photo(p).then(|| {
                let slot = next;
                next += 1;
                (slot, total)
            })
        })
        .collect()
}

/// Reorder a queue so its album photos are sent back to back, starting where the first one
/// was queued; everything else keeps its relative order. Album members must be consecutive
/// in the conversation to render as one grid, so a document or GIF queued between two photos
/// is sent right after the album instead of splitting it.
pub fn album_send_order(paths: Vec<PathBuf>) -> Vec<PathBuf> {
    if paths.iter().filter(|p| is_album_photo(p)).count() < 2 {
        return paths;
    }
    let Some(first) = paths.iter().position(|p| is_album_photo(p)) else {
        return paths;
    };
    let (photos, others): (Vec<PathBuf>, Vec<PathBuf>) =
        paths.into_iter().partition(|p| is_album_photo(p));
    let mut others = others.into_iter();
    let mut out: Vec<PathBuf> = others.by_ref().take(first).collect();
    out.extend(photos);
    out.extend(others);
    out
}

/// Split a Win32 `GetOpenFileNameW` multi-select buffer into absolute paths.
///
/// With `OFN_ALLOWMULTISELECT | OFN_EXPLORER` the buffer is either one full path
/// (`C:\a\b.png\0\0`) or the directory followed by bare names (`C:\a\0b.png\0c.png\0\0`).
/// Only the Win32 dialog produces this format; tests exercise it on every platform.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn parse_multiselect_buffer(buf: &[u16]) -> Vec<PathBuf> {
    let mut parts: Vec<String> = Vec::new();
    for chunk in buf.split(|&c| c == 0) {
        if chunk.is_empty() {
            break;
        }
        parts.push(String::from_utf16_lossy(chunk));
    }
    match parts.len() {
        0 => Vec::new(),
        1 => vec![PathBuf::from(parts.remove(0))],
        _ => {
            let dir = PathBuf::from(parts.remove(0));
            parts.into_iter().map(|name| dir.join(name)).collect()
        }
    }
}

/// Split newline-separated dialog output (zenity, kdialog, osascript) into paths.
#[cfg_attr(windows, allow(dead_code))]
pub fn parse_line_paths(stdout: &str) -> Vec<PathBuf> {
    stdout
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(PathBuf::from)
        .collect()
}

/// Parse a `text/uri-list` clipboard payload into local file paths, skipping comments,
/// non-`file://` URIs and undecodable entries.
#[cfg_attr(any(windows, target_os = "macos"), allow(dead_code))]
pub fn parse_uri_list(payload: &str) -> Vec<PathBuf> {
    payload
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .filter_map(|l| l.strip_prefix("file://"))
        .map(|rest| {
            // `file://host/path` → drop the authority; `file:///path` has an empty one.
            match rest.find('/') {
                Some(idx) => &rest[idx..],
                None => rest,
            }
        })
        .filter_map(percent_decode)
        .map(PathBuf::from)
        .collect()
}

/// Decode `%XX` escapes in a URI path; `None` on a malformed escape or non-UTF-8 result.
#[cfg_attr(any(windows, target_os = "macos"), allow(dead_code))]
fn percent_decode(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = s.get(i + 1..i + 3)?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// List the visible, non-empty regular files directly inside `dir`, sorted by name
/// (case-insensitive). Subfolders are not descended into.
///
/// # Errors
/// Returns an error when `dir` cannot be read.
pub fn list_folder_files(dir: &Path) -> std::io::Result<Vec<PathBuf>> {
    let mut files: Vec<PathBuf> = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let Ok(entry) = entry else { continue };
        let path = entry.path();
        let hidden_name = entry.file_name().to_string_lossy().starts_with('.');
        if hidden_name {
            continue;
        }
        // `fs::metadata` follows symlinks so linked files are included like Explorer does.
        let Ok(meta) = std::fs::metadata(&path) else {
            continue;
        };
        if !meta.is_file() || meta.len() == 0 || is_os_hidden(&meta) {
            continue;
        }
        files.push(path);
    }
    files.sort_by_key(|p| {
        p.file_name()
            .map(|n| n.to_string_lossy().to_lowercase())
            .unwrap_or_default()
    });
    Ok(files)
}

/// Whether Explorer hides this entry (hidden or system attribute).
#[cfg(windows)]
fn is_os_hidden(meta: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
    const FILE_ATTRIBUTE_SYSTEM: u32 = 0x4;
    meta.file_attributes() & (FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM) != 0
}

/// Unix has no hidden attribute; dot-files are filtered by name instead.
#[cfg(not(windows))]
fn is_os_hidden(_meta: &std::fs::Metadata) -> bool {
    false
}

/// Append `incoming` to `queue`, skipping paths already queued and anything beyond
/// `capacity`. Returns `(added, rejected)`.
pub fn merge_into_queue(
    queue: &mut Vec<PathBuf>,
    incoming: Vec<PathBuf>,
    capacity: usize,
) -> (usize, usize) {
    let mut added = 0;
    let mut rejected = 0;
    for path in incoming {
        if queue.contains(&path) {
            continue;
        }
        if queue.len() >= capacity {
            rejected += 1;
            continue;
        }
        queue.push(path);
        added += 1;
    }
    (added, rejected)
}

/// Decode a small preview for image files; other files return `None`.
pub fn prepare_one(path: PathBuf) -> PreparedAttachment {
    let preview = if is_image_path(&path) {
        image::open(&path).ok().map(|img| {
            let rgba = img.to_rgba8();
            let (w, h) = rgba.dimensions();
            let thumb = if w > THUMB_EDGE || h > THUMB_EDGE {
                image::imageops::thumbnail(&rgba, THUMB_EDGE, THUMB_EDGE)
            } else {
                rgba
            };
            let (tw, th) = thumb.dimensions();
            let col = egui::ColorImage::from_rgba_unmultiplied(
                [tw as usize, th as usize],
                thumb.as_raw(),
            );
            (w, h, col)
        })
    } else {
        None
    };
    PreparedAttachment { path, preview }
}

/// Resolve paths into a capped batch with previews. Blocking: call from a worker thread.
pub fn prepare_batch(paths: Vec<PathBuf>) -> PreparedBatch {
    let truncated = paths.len().saturating_sub(MAX_PENDING_ATTACHMENTS);
    let items = paths
        .into_iter()
        .take(MAX_PENDING_ATTACHMENTS)
        .map(prepare_one)
        .collect();
    PreparedBatch { items, truncated }
}

/// Open the native dialog for `mode`. Returns `None` when the user cancels; a chosen
/// folder with no eligible files yields `Some(vec![])`. Blocking: call from a worker thread.
pub fn pick_attachments(mode: PickMode) -> Option<Vec<PathBuf>> {
    let picked = match mode {
        PickMode::Images => pick_native_files(true, true),
        PickMode::Files => pick_native_files(false, true),
        PickMode::Folder => {
            let dir = pick_native_folder()?;
            return Some(list_folder_files(&dir).unwrap_or_else(|e| {
                crate::logger::log_error("gui::pick_folder", &format!("{}: {e}", dir.display()));
                Vec::new()
            }));
        }
    };
    (!picked.is_empty()).then_some(picked)
}

/// Single-file native dialog for settings flows (history import). Blocking.
pub fn pick_single_file() -> Option<PathBuf> {
    pick_native_files(false, false).into_iter().next()
}

/// Copied files on the clipboard (Explorer / Finder / file managers), in clipboard order.
pub fn read_clipboard_file_list() -> Vec<PathBuf> {
    #[cfg(target_os = "windows")]
    {
        win::clipboard_hdrop_paths()
    }
    #[cfg(target_os = "macos")]
    {
        // Finder puts every copied file on the pasteboard as an NSURL; JXA reads them all.
        let script = "ObjC.import('AppKit');\
            var pb = $.NSPasteboard.generalPasteboard;\
            var urls = pb.readObjectsForClassesOptions($([$.NSURL]), $({}));\
            var out = [];\
            if (urls) { for (var i = 0; i < urls.count; i++) {\
              var u = urls.objectAtIndex(i); if (u.isFileURL) out.push(ObjC.unwrap(u.path)); } }\
            out.join('\\n');";
        std::process::Command::new("osascript")
            .args(["-l", "JavaScript", "-e", script])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| parse_line_paths(&String::from_utf8_lossy(&o.stdout)))
            .unwrap_or_default()
            .into_iter()
            .filter(|p| p.is_file())
            .collect()
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        for (prog, args) in [
            ("wl-paste", &["--no-newline", "--type", "text/uri-list"][..]),
            (
                "xclip",
                &["-selection", "clipboard", "-t", "text/uri-list", "-o"][..],
            ),
        ] {
            if let Ok(out) = std::process::Command::new(prog).args(args).output() {
                if out.status.success() {
                    let paths: Vec<PathBuf> = parse_uri_list(&String::from_utf8_lossy(&out.stdout))
                        .into_iter()
                        .filter(|p| p.is_file())
                        .collect();
                    if !paths.is_empty() {
                        return paths;
                    }
                }
            }
        }
        Vec::new()
    }
}

/// Win32 open-file dialog; `multi` enables multi-select. Empty on cancel.
#[cfg(target_os = "windows")]
fn pick_native_files(images_only: bool, multi: bool) -> Vec<PathBuf> {
    win::open_file_dialog(images_only, multi)
}

/// Win32 folder browser; `None` on cancel.
#[cfg(target_os = "windows")]
fn pick_native_folder() -> Option<PathBuf> {
    win::pick_folder("Chọn thư mục để gửi qua Zalo", None, 0)
        .ok()
        .flatten()
}

/// AppleScript `choose file`, optionally multi-select and image-only. Empty on cancel.
#[cfg(target_os = "macos")]
fn pick_native_files(images_only: bool, multi: bool) -> Vec<PathBuf> {
    let (prompt, of_type) = if images_only {
        (
            "Chọn hình ảnh để gửi qua Zalo",
            " of type {\"public.image\"}",
        )
    } else {
        ("Chọn tập tin đính kèm để gửi qua Zalo", "")
    };
    let multi_clause = if multi {
        " with multiple selections allowed"
    } else {
        ""
    };
    let script = format!(
        "set fs to (choose file with prompt \"{prompt}\"{of_type}{multi_clause})\n\
         if class of fs is not list then set fs to {{fs}}\n\
         set out to \"\"\n\
         repeat with f in fs\n\
         set out to out & POSIX path of f & linefeed\n\
         end repeat\n\
         return out"
    );
    run_dialog_command("osascript", &["-e", &script]).unwrap_or_default()
}

/// AppleScript `choose folder`; `None` on cancel.
#[cfg(target_os = "macos")]
fn pick_native_folder() -> Option<PathBuf> {
    run_dialog_command(
        "osascript",
        &[
            "-e",
            "POSIX path of (choose folder with prompt \"Chọn thư mục để gửi qua Zalo\")",
        ],
    )
    .unwrap_or_default()
    .into_iter()
    .next()
}

/// zenity file dialog, falling back to kdialog when zenity is missing or cannot open.
/// Empty on cancel.
#[cfg(not(any(target_os = "windows", target_os = "macos")))]
fn pick_native_files(images_only: bool, multi: bool) -> Vec<PathBuf> {
    pick_files_with_helpers(run_dialog_command, images_only, multi)
}

/// zenity → kdialog file-picker dispatch over an injectable helper runner. `run` returns
/// `None` when a helper could not open (try the next one) and `Some(paths)` otherwise,
/// where an empty list is a cancel and must not fall through to kdialog.
#[cfg_attr(any(target_os = "windows", target_os = "macos"), allow(dead_code))]
fn pick_files_with_helpers(
    mut run: impl FnMut(&str, &[&str]) -> Option<Vec<PathBuf>>,
    images_only: bool,
    multi: bool,
) -> Vec<PathBuf> {
    let mut zenity_args = vec!["--file-selection"];
    if multi {
        zenity_args.extend(["--multiple", "--separator=\n"]);
    }
    if images_only {
        zenity_args.push("--file-filter=Images | *.png *.jpg *.jpeg *.webp *.gif *.bmp");
    }
    // Fall back to kdialog only when zenity is missing or cannot open, never after a cancel.
    if let Some(picked) = run("zenity", &zenity_args) {
        return picked;
    }
    let mut kdialog_args = vec!["--getopenfilename"];
    if multi || images_only {
        // kdialog takes the start dir before the filter; "." keeps its default location.
        kdialog_args.push(".");
    }
    if images_only {
        kdialog_args.push("*.png *.jpg *.jpeg *.webp *.gif *.bmp|Images");
    }
    if multi {
        kdialog_args.extend(["--multiple", "--separate-output"]);
    }
    match run("kdialog", &kdialog_args) {
        Some(picked) => picked,
        None => {
            crate::logger::log_error(
                "gui::file_dialog",
                "Không mở được hộp thoại chọn tệp: thiếu zenity và kdialog. Hãy cài đặt một trong hai gói (ví dụ: sudo apt install zenity).",
            );
            Vec::new()
        }
    }
}

/// zenity directory dialog, falling back to kdialog; `None` on cancel.
#[cfg(not(any(target_os = "windows", target_os = "macos")))]
fn pick_native_folder() -> Option<PathBuf> {
    run_dialog_command("zenity", &["--file-selection", "--directory"])
        .or_else(|| run_dialog_command("kdialog", &["--getexistingdirectory"]))?
        .into_iter()
        .next()
}

/// Run a dialog helper and parse the chosen paths. `None` means the helper is missing or
/// could not open (try another helper); `Some(empty)` means the user cancelled.
#[cfg(not(target_os = "windows"))]
fn run_dialog_command(prog: &str, args: &[&str]) -> Option<Vec<PathBuf>> {
    match std::process::Command::new(prog).args(args).output() {
        Ok(out) if out.status.success() => {
            Some(parse_line_paths(&String::from_utf8_lossy(&out.stdout)))
        }
        Ok(out) => {
            let stderr = String::from_utf8_lossy(&out.stderr);
            if dialog_failed_to_open(out.status.code(), &stderr) {
                crate::logger::log_error(
                    "gui::file_dialog",
                    &format!("{prog} failed ({:?}): {}", out.status.code(), stderr.trim()),
                );
                None
            } else {
                Some(Vec::new())
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            crate::logger::log_error("gui::file_dialog", &format!("{prog}: {e} (permission denied)"));
            None
        }
        Err(e) => {
            crate::logger::log_error("gui::file_dialog", &format!("{prog}: {e}"));
            None
        }
    }
}

/// Whether a non-zero dialog exit is a failure to open rather than a cancel. zenity and
/// kdialog exit with 1 on cancel; any other code, a signal, or a display error means the
/// dialog never appeared.
#[cfg_attr(windows, allow(dead_code))]
fn dialog_failed_to_open(code: Option<i32>, stderr: &str) -> bool {
    let stderr = stderr.to_ascii_lowercase();
    const DISPLAY_ERRORS: [&str; 3] = [
        "cannot open display",
        "could not connect to display",
        // GTK's gtk_init failure text, printed by zenity before exiting with status 1.
        "failed to open display",
    ];
    code != Some(1) || DISPLAY_ERRORS.iter().any(|e| stderr.contains(e))
}

#[cfg(target_os = "windows")]
pub(super) mod win {
    use std::ffi::c_void;
    use std::path::PathBuf;

    /// Characters reserved for `GetOpenFileNameW` results: 50 long paths fit comfortably.
    const MULTISELECT_BUF_CHARS: usize = 64 * 1024;

    #[repr(C)]
    struct OpenFileNameW {
        l_struct_size: u32,
        hwnd_owner: *mut c_void,
        h_instance: *mut c_void,
        lpstr_filter: *const u16,
        lpstr_custom_filter: *mut u16,
        n_max_cust_filter: u32,
        n_filter_index: u32,
        lpstr_file: *mut u16,
        n_max_file: u32,
        lpstr_file_title: *mut u16,
        n_max_file_title: u32,
        lpstr_initial_dir: *const u16,
        lpstr_title: *const u16,
        flags: u32,
        n_file_offset: u16,
        n_file_extension: u16,
        lpstr_def_ext: *const u16,
        l_cust_data: usize,
        lpfn_hook: *const c_void,
        lp_template_name: *const u16,
        pv_reserved: *mut c_void,
        dw_reserved: u32,
        flags_ex: u32,
    }

    #[link(name = "comdlg32")]
    extern "system" {
        fn GetOpenFileNameW(lpofn: *mut OpenFileNameW) -> i32;
        fn CommDlgExtendedError() -> u32;
    }
    #[link(name = "shell32")]
    extern "system" {
        fn DragQueryFileW(h_drop: *mut c_void, i_file: u32, lpsz_file: *mut u16, cch: u32) -> u32;
    }
    #[link(name = "ole32")]
    extern "system" {
        fn CoInitializeEx(pv_reserved: *mut c_void, dw_co_init: u32) -> i32;
        fn CoUninitialize();
        fn CoTaskMemFree(pv: *mut c_void);
    }
    #[link(name = "user32")]
    extern "system" {
        fn IsClipboardFormatAvailable(format: u32) -> i32;
        fn OpenClipboard(h_wnd_new_owner: *mut c_void) -> i32;
        fn CloseClipboard() -> i32;
        fn GetClipboardData(u_format: u32) -> *mut c_void;
    }

    /// NUL-terminated UTF-16 for Win32 wide-string parameters.
    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// Show `GetOpenFileNameW` and return the chosen paths; logs dialog errors, empty on cancel.
    pub(super) fn open_file_dialog(images_only: bool, multi: bool) -> Vec<PathBuf> {
        let filter_raw = if images_only {
            "Image Files (*.png;*.jpg;*.jpeg;*.webp;*.gif;*.bmp)\0*.png;*.jpg;*.jpeg;*.webp;*.gif;*.bmp\0All Files (*.*)\0*.*\0"
        } else {
            "All Files (*.*)\0*.*\0Video & Media (*.mp4;*.mov;*.mkv;*.mp3;*.wav)\0*.mp4;*.mov;*.mkv;*.mp3;*.wav\0Documents (*.pdf;*.zip;*.docx;*.xlsx;*.txt)\0*.pdf;*.zip;*.docx;*.xlsx;*.txt\0"
        };
        let title = match (images_only, multi) {
            (true, _) => "Chọn hình ảnh để gửi qua Zalo (có thể chọn nhiều)",
            (false, true) => "Chọn tập tin đính kèm để gửi qua Zalo (có thể chọn nhiều)",
            (false, false) => "Chọn tập tin",
        };
        // `wide` appends the final NUL, giving the double-NUL the filter list requires.
        let filter_u16 = wide(filter_raw);
        let title_u16 = wide(title);
        let mut file_buf = vec![0u16; MULTISELECT_BUF_CHARS];
        const OFN_NOCHANGEDIR: u32 = 0x0000_0008;
        const OFN_ALLOWMULTISELECT: u32 = 0x0000_0200;
        const OFN_PATHMUSTEXIST: u32 = 0x0000_0800;
        const OFN_FILEMUSTEXIST: u32 = 0x0000_1000;
        const OFN_EXPLORER: u32 = 0x0008_0000;
        let mut ofn = OpenFileNameW {
            l_struct_size: std::mem::size_of::<OpenFileNameW>() as u32,
            hwnd_owner: std::ptr::null_mut(),
            h_instance: std::ptr::null_mut(),
            lpstr_filter: filter_u16.as_ptr(),
            lpstr_custom_filter: std::ptr::null_mut(),
            n_max_cust_filter: 0,
            n_filter_index: 1,
            lpstr_file: file_buf.as_mut_ptr(),
            n_max_file: file_buf.len() as u32,
            lpstr_file_title: std::ptr::null_mut(),
            n_max_file_title: 0,
            lpstr_initial_dir: std::ptr::null(),
            lpstr_title: title_u16.as_ptr(),
            flags: OFN_EXPLORER
                | (if multi { OFN_ALLOWMULTISELECT } else { 0 })
                | OFN_FILEMUSTEXIST
                | OFN_PATHMUSTEXIST
                | OFN_NOCHANGEDIR,
            n_file_offset: 0,
            n_file_extension: 0,
            lpstr_def_ext: std::ptr::null(),
            l_cust_data: 0,
            lpfn_hook: std::ptr::null(),
            lp_template_name: std::ptr::null(),
            pv_reserved: std::ptr::null_mut(),
            dw_reserved: 0,
            flags_ex: 0,
        };
        // SAFETY: every pointer in `ofn` references a buffer that outlives this call.
        let ok = unsafe { GetOpenFileNameW(&mut ofn) };
        if ok == 0 {
            // SAFETY: plain query of the thread-local common dialog error code.
            let code = unsafe { CommDlgExtendedError() };
            if code != 0 {
                crate::logger::log_error(
                    "gui::file_dialog",
                    &format!("GetOpenFileNameW failed: 0x{code:04X}"),
                );
            }
            return Vec::new();
        }
        super::parse_multiselect_buffer(&file_buf)
    }

    #[repr(C)]
    struct Guid {
        data1: u32,
        data2: u16,
        data3: u16,
        data4: [u8; 8],
    }
    const CLSID_FILE_OPEN_DIALOG: Guid = Guid {
        data1: 0xDC1C_5A9C,
        data2: 0xE88A,
        data3: 0x4DDE,
        data4: [0xA5, 0xA1, 0x60, 0xF8, 0x2A, 0x20, 0xAE, 0xF7],
    };
    const IID_IFILE_OPEN_DIALOG: Guid = Guid {
        data1: 0xD57C_7288,
        data2: 0xD4AD,
        data3: 0x4768,
        data4: [0xBE, 0x02, 0x9D, 0x96, 0x95, 0x32, 0xD9, 0x60],
    };
    const IID_ISHELL_ITEM: Guid = Guid {
        data1: 0x4382_6D1E,
        data2: 0xE718,
        data3: 0x42EE,
        data4: [0xBC, 0x55, 0xA1, 0xE2, 0x61, 0xC3, 0x7B, 0xFE],
    };

    type Hr = i32;
    type ComFn = unsafe extern "system" fn(*mut c_void) -> u32;

    /// `IFileOpenDialog` vtable up to the methods we call (IUnknown -> IModalWindow -> IFileDialog).
    #[repr(C)]
    struct FileDialogVtbl {
        query_interface: *const c_void,
        add_ref: *const c_void,
        release: ComFn,
        show: unsafe extern "system" fn(*mut c_void, *mut c_void) -> Hr,
        set_file_types: *const c_void,
        set_file_type_index: *const c_void,
        get_file_type_index: *const c_void,
        advise: *const c_void,
        unadvise: *const c_void,
        set_options: unsafe extern "system" fn(*mut c_void, u32) -> Hr,
        get_options: unsafe extern "system" fn(*mut c_void, *mut u32) -> Hr,
        set_default_folder: *const c_void,
        set_folder: unsafe extern "system" fn(*mut c_void, *mut c_void) -> Hr,
        get_folder: *const c_void,
        get_current_selection: *const c_void,
        set_file_name: *const c_void,
        get_file_name: *const c_void,
        set_title: unsafe extern "system" fn(*mut c_void, *const u16) -> Hr,
        set_ok_button_label: *const c_void,
        set_file_name_label: *const c_void,
        get_result: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> Hr,
    }

    #[repr(C)]
    struct ShellItemVtbl {
        query_interface: *const c_void,
        add_ref: *const c_void,
        release: ComFn,
        bind_to_handler: *const c_void,
        get_parent: *const c_void,
        get_display_name: unsafe extern "system" fn(*mut c_void, u32, *mut *mut u16) -> Hr,
    }

    #[link(name = "ole32")]
    extern "system" {
        fn CoCreateInstance(
            rclsid: *const Guid,
            outer: *mut c_void,
            cls_context: u32,
            riid: *const Guid,
            ppv: *mut *mut c_void,
        ) -> Hr;
    }
    #[link(name = "shell32")]
    extern "system" {
        fn SHCreateItemFromParsingName(
            path: *const u16,
            pbc: *mut c_void,
            riid: *const Guid,
            ppv: *mut *mut c_void,
        ) -> Hr;
    }

    /// SAFETY: `obj` must be a live COM interface pointer whose vtable layout starts like `T`.
    unsafe fn vtbl<'a, T>(obj: *mut c_void) -> &'a T {
        &**(obj as *mut *const T)
    }

    /// Modern Explorer-style folder picker (`IFileOpenDialog` + `FOS_PICKFOLDERS`), opened at
    /// `initial` when it exists and owned by `owner` (HWND as isize, 0 = none).
    /// `Ok(None)` on cancel, `Err` when the dialog itself could not be created.
    pub(in crate::gui) fn pick_folder(
        title: &str,
        initial: Option<&std::path::Path>,
        owner: isize,
    ) -> Result<Option<PathBuf>, String> {
        const COINIT_APARTMENTTHREADED: u32 = 0x2;
        const CLSCTX_INPROC_SERVER: u32 = 0x1;
        const FOS_NOCHANGEDIR: u32 = 0x8;
        const FOS_PICKFOLDERS: u32 = 0x20;
        const FOS_FORCEFILESYSTEM: u32 = 0x40;
        const FOS_PATHMUSTEXIST: u32 = 0x800;
        const SIGDN_FILESYSPATH: u32 = 0x8005_8000;
        const HR_CANCELLED: Hr = 0x8007_04C7_u32 as i32;

        // SAFETY: standard COM usage on this thread; every interface obtained is released
        // exactly once and the CoTaskMem string is freed with CoTaskMemFree.
        unsafe {
            let init = CoInitializeEx(std::ptr::null_mut(), COINIT_APARTMENTTHREADED);
            let com_owned = init >= 0;
            let result = (|| {
                let mut dlg: *mut c_void = std::ptr::null_mut();
                let hr = CoCreateInstance(
                    &CLSID_FILE_OPEN_DIALOG,
                    std::ptr::null_mut(),
                    CLSCTX_INPROC_SERVER,
                    &IID_IFILE_OPEN_DIALOG,
                    &mut dlg,
                );
                if hr < 0 || dlg.is_null() {
                    return Err(format!(
                        "Không tạo được hộp chọn thư mục (0x{:08X})",
                        hr as u32
                    ));
                }
                let v = vtbl::<FileDialogVtbl>(dlg);
                let mut opts = 0u32;
                (v.get_options)(dlg, &mut opts);
                (v.set_options)(
                    dlg,
                    opts | FOS_PICKFOLDERS
                        | FOS_FORCEFILESYSTEM
                        | FOS_PATHMUSTEXIST
                        | FOS_NOCHANGEDIR,
                );
                let title_w = wide(title);
                (v.set_title)(dlg, title_w.as_ptr());
                if let Some(dir) = initial.filter(|d| d.is_dir()) {
                    let dir_w = wide(&dir.display().to_string());
                    let mut item: *mut c_void = std::ptr::null_mut();
                    if SHCreateItemFromParsingName(
                        dir_w.as_ptr(),
                        std::ptr::null_mut(),
                        &IID_ISHELL_ITEM,
                        &mut item,
                    ) >= 0
                        && !item.is_null()
                    {
                        (v.set_folder)(dlg, item);
                        (vtbl::<ShellItemVtbl>(item).release)(item);
                    }
                }
                let hr = (v.show)(dlg, owner as *mut c_void);
                let mut out = Ok(None);
                if hr == HR_CANCELLED {
                    // User pressed Cancel / closed the dialog.
                } else if hr < 0 {
                    out = Err(format!("Hộp chọn thư mục lỗi (0x{:08X})", hr as u32));
                } else {
                    let mut item: *mut c_void = std::ptr::null_mut();
                    if (v.get_result)(dlg, &mut item) >= 0 && !item.is_null() {
                        let iv = vtbl::<ShellItemVtbl>(item);
                        let mut psz: *mut u16 = std::ptr::null_mut();
                        if (iv.get_display_name)(item, SIGDN_FILESYSPATH, &mut psz) >= 0
                            && !psz.is_null()
                        {
                            let mut len = 0usize;
                            while *psz.add(len) != 0 {
                                len += 1;
                            }
                            let s =
                                String::from_utf16_lossy(std::slice::from_raw_parts(psz, len));
                            CoTaskMemFree(psz as *mut c_void);
                            if !s.is_empty() {
                                out = Ok(Some(PathBuf::from(s)));
                            }
                        }
                        (iv.release)(item);
                    }
                }
                (v.release)(dlg);
                out
            })();
            if com_owned {
                CoUninitialize();
            }
            result
        }
    }

    /// Open the Windows clipboard without sleeping on the UI thread.
    pub(in crate::gui) unsafe fn try_open_clipboard() -> bool {
        for _ in 0..32 {
            if OpenClipboard(std::ptr::null_mut()) != 0 {
                return true;
            }
            std::thread::yield_now();
        }
        false
    }

    /// Every path in the clipboard's `CF_HDROP` list, in order; empty when absent or locked.
    pub(super) fn clipboard_hdrop_paths() -> Vec<PathBuf> {
        const CF_HDROP: u32 = 15;
        const QUERY_COUNT: u32 = 0xFFFF_FFFF;
        // SAFETY: the clipboard is opened and closed on this thread; DragQueryFileW copies
        // each name into an owned buffer before the handle is released.
        unsafe {
            if IsClipboardFormatAvailable(CF_HDROP) == 0 {
                return Vec::new();
            }
            if !try_open_clipboard() {
                return Vec::new();
            }
            let mut paths = Vec::new();
            let hdrop = GetClipboardData(CF_HDROP);
            if !hdrop.is_null() {
                let count = DragQueryFileW(hdrop, QUERY_COUNT, std::ptr::null_mut(), 0);
                for idx in 0..count {
                    let needed = DragQueryFileW(hdrop, idx, std::ptr::null_mut(), 0) as usize;
                    if needed == 0 {
                        continue;
                    }
                    let mut buf = vec![0u16; needed + 1];
                    let got =
                        DragQueryFileW(hdrop, idx, buf.as_mut_ptr(), buf.len() as u32) as usize;
                    if got > 0 && got <= needed {
                        paths.push(PathBuf::from(String::from_utf16_lossy(&buf[..got])));
                    }
                }
            }
            CloseClipboard();
            paths
        }
    }
}
