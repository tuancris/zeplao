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
impl Icon {
    pub(super) fn from_badge(unread: usize, with_app_icon: bool, size: i32) -> Option<Self> {
        use image::ImageEncoder;
        use windows::Win32::UI::WindowsAndMessaging::{CreateIconFromResourceEx, LR_DEFAULTCOLOR};

        let mut badge = super::theme::render_unread_icon(unread, with_app_icon)?;
        if !with_app_icon {
            let rgba = image::RgbaImage::from_raw(badge.width, badge.height, badge.rgba)?;
            let square = image::imageops::crop_imm(&rgba, 8, 8, 48, 48).to_image();
            badge.rgba = image::imageops::resize(
                &square,
                size as u32,
                size as u32,
                image::imageops::FilterType::Lanczos3,
            )
            .into_raw();
            badge.width = size as u32;
            badge.height = size as u32;
        }
        let mut png = Vec::new();
        image::codecs::png::PngEncoder::new(&mut png)
            .write_image(
                &badge.rgba,
                badge.width,
                badge.height,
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
        .then(|| Icon::from_badge(unread, false, 16))
        .flatten();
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
    for unread in [1, 42, 100] {
        assert!(Icon::from_badge(unread, false, 16).is_some());
        assert!(Icon::from_badge(unread, true, 32).is_some());
    }
}
