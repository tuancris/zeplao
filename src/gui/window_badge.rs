#[cfg(target_os = "macos")]
pub(super) fn set_dock(unread: usize) {
    let Some(main_thread) = objc2::MainThreadMarker::new() else {
        return;
    };
    let label = (unread != 0).then(|| {
        let text = if unread > 99 {
            "99+".to_owned()
        } else {
            unread.to_string()
        };
        objc2_foundation::NSString::from_str(&text)
    });
    let tile = objc2_app_kit::NSApplication::sharedApplication(main_thread).dockTile();
    tile.setBadgeLabel(label.as_deref());
    tile.display();
}

#[cfg(target_os = "macos")]
pub(super) fn app_is_active() -> bool {
    objc2::MainThreadMarker::new().is_some_and(|main_thread| {
        objc2_app_kit::NSApplication::sharedApplication(main_thread).isActive()
    })
}

#[cfg(windows)]
pub(super) struct Icon(windows::Win32::UI::WindowsAndMessaging::HICON);

#[cfg(windows)]
fn render_badge(unread: usize, tray: bool, pixels: u32) -> image::RgbaImage {
    use image::{Rgba, RgbaImage};

    let label = if unread > 99 {
        "99+".to_owned()
    } else {
        unread.to_string()
    };
    let (digit_width, digit_height) = match (tray, label.len()) {
        (true, 1) => (4, 6),
        (true, _) => (3, 5),
        (false, 1) => (6, 10),
        (false, _) => (4, 8),
    };
    let scale = |value| (value * pixels + 8) / 16;
    let border = scale(1);
    let padding = scale(2);
    let gap = scale(1);
    let digit_height = scale(digit_height);
    let glyph_width = |ch| scale(if ch == '+' { 3 } else { digit_width });
    let text_width = label.chars().map(glyph_width).sum::<u32>() + gap * (label.len() as u32 - 1);
    let width = (text_width + 2 * padding).min(pixels);
    let height = digit_height + 2 * padding;
    let left = if tray {
        pixels - width
    } else {
        (pixels - width) / 2
    };
    let top = if tray {
        pixels - height
    } else {
        (pixels - height) / 2
    };
    let mut badge = RgbaImage::new(pixels, pixels);

    // Keep the number and background on whole pixels at the requested shell size.
    // Only the outer corners are transparent.
    for y in 0..height {
        for x in 0..width {
            let side = x.min(width - 1 - x);
            let end = y.min(height - 1 - y);
            if side + end < padding {
                continue;
            }
            let color = if side < border || end < border {
                Rgba([96, 9, 28, 255])
            } else {
                Rgba([184, 15, 44, 255])
            };
            badge.put_pixel(left + x, top + y, color);
        }
    }

    let mut start_x = left + (width - text_width) / 2;
    for ch in label.chars() {
        let rows = super::theme::unread_glyph_rows(ch);
        let width = glyph_width(ch);
        for y in 0..digit_height {
            let row = rows[(((2 * y + 1) * 5) / (2 * digit_height)) as usize];
            for x in 0..width {
                let column = ((2 * x + 1) * 3) / (2 * width);
                if row & (1 << (2 - column)) != 0 {
                    badge.put_pixel(start_x + x, top + padding + y, Rgba([255, 255, 255, 255]));
                }
            }
        }
        start_x += width + gap;
    }
    badge
}

#[cfg(windows)]
fn render_icon(unread: usize, with_app_icon: bool, pixels: u32) -> Option<image::RgbaImage> {
    use image::imageops::{self, FilterType};

    let badge = render_badge(unread, with_app_icon, pixels);
    if !with_app_icon {
        return Some(badge);
    }
    let app = image::load_from_memory(super::theme::APP_ICON_PNG)
        .ok()?
        .into_rgba8();
    let logo_size = (pixels * 13 + 8) / 16;
    let logo = imageops::resize(&app, logo_size, logo_size, FilterType::Lanczos3);
    let mut icon = image::RgbaImage::new(pixels, pixels);
    imageops::overlay(&mut icon, &logo, 0, 0);
    imageops::overlay(&mut icon, &badge, 0, 0);
    Some(icon)
}

#[cfg(windows)]
impl Icon {
    pub(super) fn from_badge(unread: usize, with_app_icon: bool, size: i32) -> Option<Self> {
        use image::ImageEncoder;
        use windows::Win32::UI::WindowsAndMessaging::{CreateIconFromResourceEx, LR_DEFAULTCOLOR};

        let pixels = u32::try_from(size).ok().filter(|size| *size >= 16)?;
        let icon = render_icon(unread, with_app_icon, pixels)?;
        let mut png = Vec::new();
        image::codecs::png::PngEncoder::new(&mut png)
            .write_image(
                icon.as_raw(),
                pixels,
                pixels,
                image::ExtendedColorType::Rgba8,
            )
            .ok()?;
        // The encoded PNG is a supported icon resource, and remains alive during the call.
        unsafe { CreateIconFromResourceEx(&png, true, 0x0003_0000, size, size, LR_DEFAULTCOLOR) }
            .ok()
            .map(Self)
    }

    pub(super) fn raw(&self) -> windows_sys::Win32::UI::WindowsAndMessaging::HICON {
        self.0 .0 as _
    }
}

#[cfg(windows)]
impl Drop for Icon {
    fn drop(&mut self) {
        // The shell copies icons passed to the tray and taskbar APIs.
        let _ = unsafe { windows::Win32::UI::WindowsAndMessaging::DestroyIcon(self.0) };
    }
}

#[cfg(windows)]
pub(super) fn load_app_icon(size: i32) -> windows_sys::Win32::UI::WindowsAndMessaging::HICON {
    use windows_sys::Win32::{
        System::LibraryLoader::GetModuleHandleW,
        UI::WindowsAndMessaging::{LoadImageW, IMAGE_ICON, LR_SHARED},
    };

    // Group resource 1 contains the app's individual icon sizes. LR_SHARED owns the handle.
    unsafe {
        LoadImageW(
            GetModuleHandleW(std::ptr::null()),
            1 as _,
            IMAGE_ICON,
            size,
            size,
            LR_SHARED,
        )
    }
}

#[cfg(windows)]
pub(super) fn set_window_icons(hwnd: usize) {
    use windows_sys::Win32::UI::{
        HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi},
        WindowsAndMessaging::{
            SendMessageW, ICON_BIG, ICON_SMALL, SM_CXICON, SM_CXSMICON, WM_SETICON,
        },
    };

    let hwnd = hwnd as _;
    unsafe {
        let dpi = GetDpiForWindow(hwnd);
        for (kind, metric) in [(ICON_SMALL, SM_CXSMICON), (ICON_BIG, SM_CXICON)] {
            let icon = load_app_icon(GetSystemMetricsForDpi(metric, dpi));
            if !icon.is_null() {
                SendMessageW(hwnd, WM_SETICON, kind as _, icon as _);
            }
        }
    }
}

#[cfg(windows)]
fn small_icon_size(hwnd: windows_sys::Win32::Foundation::HWND) -> i32 {
    use windows_sys::Win32::UI::{
        HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi},
        WindowsAndMessaging::SM_CXSMICON,
    };

    unsafe { GetSystemMetricsForDpi(SM_CXSMICON, GetDpiForWindow(hwnd)) }.max(16)
}

#[cfg(windows)]
pub(super) fn set_taskbar(hwnd: usize, unread: usize) -> windows::core::Result<()> {
    use windows::{
        core::PCWSTR,
        Win32::{
            Foundation::HWND,
            System::Com::{
                CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER,
                COINIT_APARTMENTTHREADED,
            },
            UI::{
                Shell::{ITaskbarList3, TaskbarList},
                WindowsAndMessaging::HICON,
            },
        },
    };

    let icon = (unread != 0)
        .then(|| {
            let size = small_icon_size(hwnd as _);
            Icon::from_badge(unread, false, size)
                .ok_or_else(|| windows::core::Error::from(windows::Win32::Foundation::E_FAIL))
        })
        .transpose()?;
    let description: Vec<u16> = format!("{unread} tin nhắn chưa đọc")
        .encode_utf16()
        .chain([0])
        .collect();
    // Work on the UI thread. Balance this call only when it incremented the apartment count.
    unsafe {
        let initialized = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
        let result = (|| {
            let taskbar: ITaskbarList3 =
                CoCreateInstance(&TaskbarList, None, CLSCTX_INPROC_SERVER)?;
            taskbar.HrInit()?;
            let handle = icon.as_ref().map_or(HICON::default(), |icon| icon.0);
            taskbar.SetOverlayIcon(HWND(hwnd as isize), handle, PCWSTR(description.as_ptr()))
        })();
        if initialized {
            CoUninitialize();
        }
        result
    }
}

#[cfg(all(test, windows))]
#[test]
fn creates_native_icons_for_unread_badges() {
    for unread in [1, 9, 10, 42, 99, 100] {
        assert!(Icon::from_badge(unread, false, 16).is_some());
        for tray_size in [16, 20, 24, 32] {
            assert!(Icon::from_badge(unread, true, tray_size).is_some());
        }
    }
}
