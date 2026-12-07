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
fn unread_label(unread: usize) -> String {
    if unread > 99 {
        "99+".to_owned()
    } else {
        unread.to_string()
    }
}

/// Anti-aliased coverage (0..=1) of a glyph or label, cropped to its ink.
#[cfg(windows)]
struct Ink {
    width: u32,
    height: u32,
    /// Top of the ink relative to the text cell, so glyphs of one size share a baseline.
    top: i32,
    coverage: Vec<f32>,
}

/// Rasterise `ch` in bold Segoe UI with GDI. GDI applies the font's TrueType hinting, so
/// stems and horizontal strokes snap to whole pixels like other Windows UI text.
#[cfg(windows)]
fn rasterize(ch: char, em: i32) -> Option<Ink> {
    use std::ptr::null_mut;
    use windows_sys::Win32::Graphics::Gdi::{
        CreateCompatibleDC, CreateDIBSection, CreateFontW, DeleteDC, DeleteObject, GdiFlush,
        SelectObject, SetBkMode, SetTextColor, TextOutW, ANTIALIASED_QUALITY, BITMAPINFO,
        BITMAPINFOHEADER, BI_RGB, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DEFAULT_PITCH,
        DIB_RGB_COLORS, FW_BOLD, OUT_TT_PRECIS, TRANSPARENT,
    };

    let cell = em * 2 + 4;
    let origin = (em / 2, em / 2);
    let mut text = [0u16; 2];
    let text = ch.encode_utf16(&mut text);
    let face: Vec<u16> = "Segoe UI".encode_utf16().chain([0]).collect();
    let mut pixels = vec![0u8; (cell * cell * 4) as usize];

    // SAFETY: every GDI object created here is selected out and deleted before returning,
    // and the DIB bits are copied while the bitmap is still alive.
    unsafe {
        let dc = CreateCompatibleDC(null_mut());
        if dc.is_null() {
            return None;
        }
        let mut info: BITMAPINFO = std::mem::zeroed();
        info.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
        info.bmiHeader.biWidth = cell;
        info.bmiHeader.biHeight = -cell;
        info.bmiHeader.biPlanes = 1;
        info.bmiHeader.biBitCount = 32;
        info.bmiHeader.biCompression = BI_RGB;
        let mut bits = null_mut();
        let bitmap = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
        let font = CreateFontW(
            -em,
            0,
            0,
            0,
            FW_BOLD as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET as u32,
            OUT_TT_PRECIS as u32,
            CLIP_DEFAULT_PRECIS as u32,
            ANTIALIASED_QUALITY as u32,
            DEFAULT_PITCH as u32,
            face.as_ptr(),
        );
        if !bitmap.is_null() && !bits.is_null() && !font.is_null() {
            let old_bitmap = SelectObject(dc, bitmap);
            let old_font = SelectObject(dc, font);
            SetBkMode(dc, TRANSPARENT as i32);
            SetTextColor(dc, 0x00FF_FFFF);
            TextOutW(dc, origin.0, origin.1, text.as_ptr(), text.len() as i32);
            GdiFlush();
            let len = pixels.len();
            pixels.copy_from_slice(std::slice::from_raw_parts(bits as *const u8, len));
            SelectObject(dc, old_font);
            SelectObject(dc, old_bitmap);
        }
        if !font.is_null() {
            DeleteObject(font);
        }
        if !bitmap.is_null() {
            DeleteObject(bitmap);
        }
        DeleteDC(dc);
    }

    let cell = cell as u32;
    let value = |x: u32, y: u32| {
        let i = ((y * cell + x) * 4) as usize;
        pixels[i].max(pixels[i + 1]).max(pixels[i + 2]) as f32 / 255.0
    };
    let (mut x0, mut y0, mut x1, mut y1) = (u32::MAX, u32::MAX, 0, 0);
    for y in 0..cell {
        for x in 0..cell {
            if value(x, y) > 0.0 {
                (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x + 1), y1.max(y + 1));
            }
        }
    }
    if x0 >= x1 {
        return None;
    }
    let coverage = (y0..y1)
        .flat_map(|y| (x0..x1).map(move |x| (x, y)))
        .map(|(x, y)| value(x, y))
        .collect();
    Some(Ink {
        width: x1 - x0,
        height: y1 - y0,
        top: y0 as i32 - origin.1,
        coverage,
    })
}

/// A plus sign drawn on whole pixels, sized to sit centred beside digits `digits` tall.
/// Hinted font glyphs for "+" blur at badge sizes; solid bars stay sharp.
#[cfg(windows)]
fn plus_sign(digits: u32) -> Ink {
    let thickness = ((digits as f32) / 6.0).round().max(1.0) as u32;
    let mut size = ((digits as f32) * 0.7).round().max(3.0) as u32;
    if (size - thickness) % 2 == 1 {
        size += 1;
    }
    let bar = (size - thickness) / 2;
    let coverage = (0..size * size)
        .map(|i| {
            let (x, y) = (i % size, i / size);
            let on_bar = |v: u32| (bar..bar + thickness).contains(&v);
            if on_bar(x) || on_bar(y) { 1.0 } else { 0.0 }
        })
        .collect();
    Ink { width: size, height: size, top: 0, coverage }
}

/// Lay out `label` with digits at font size `em` and one pixel between glyphs.
#[cfg(windows)]
fn compose_label(label: &str, em: i32) -> Option<Ink> {
    let digits: Vec<(char, Ink)> = label
        .chars()
        .filter(|ch| ch.is_ascii_digit())
        .map(|ch| rasterize(ch, em).map(|ink| (ch, ink)))
        .collect::<Option<_>>()?;
    let top = digits.iter().map(|(_, ink)| ink.top).min()?;
    let bottom = digits.iter().map(|(_, ink)| ink.top + ink.height as i32).max()?;
    let height = (bottom - top) as u32;
    let plus = label.contains('+').then(|| plus_sign(height));

    let mut glyphs: Vec<(Ink, i32)> = Vec::new();
    for ch in label.chars() {
        if ch == '+' {
            let ink = plus.as_ref()?;
            let y = (height as i32 - ink.height as i32 + 1) / 2;
            glyphs.push((Ink { width: ink.width, height: ink.height, top: 0, coverage: ink.coverage.clone() }, y));
        } else {
            let (_, ink) = digits.iter().find(|(digit, _)| *digit == ch)?;
            glyphs.push((Ink { width: ink.width, height: ink.height, top: 0, coverage: ink.coverage.clone() }, ink.top - top));
        }
    }
    let gap = 1;
    let width = glyphs.iter().map(|(ink, _)| ink.width).sum::<u32>() + gap * (glyphs.len() as u32 - 1);
    let mut coverage = vec![0.0_f32; (width * height) as usize];
    let mut x = 0;
    for (ink, y) in &glyphs {
        for gy in 0..ink.height {
            let ty = *y + gy as i32;
            if !(0..height as i32).contains(&ty) {
                continue;
            }
            for gx in 0..ink.width {
                let cell = &mut coverage[(ty as u32 * width + x + gx) as usize];
                *cell = cell.max(ink.coverage[(gy * ink.width + gx) as usize]);
            }
        }
        x += ink.width + gap;
    }
    Some(Ink { width, height, top: 0, coverage })
}

/// A red pill with a centred white number, placed on whole pixels.
#[cfg(windows)]
struct BadgeShape {
    left: u32,
    top: u32,
    width: u32,
    height: u32,
    radius: f32,
    label: Ink,
}

/// Digits shorter than this are not legible on a taskbar, whatever the display scale.
#[cfg(windows)]
const MIN_THREE_GLYPH_DIGITS: u32 = 7;

#[cfg(windows)]
impl BadgeShape {
    fn new(unread: usize, canvas: u32, tray: bool) -> Option<Self> {
        // The taskbar overlay is its own image drawn over the app icon, so the badge can
        // use most of it. In the tray, the logo must stay visible above the badge.
        let height = if tray {
            ((canvas as f32) * 0.62).round() as u32
        } else {
            ((canvas as f32) * 0.8).round() as u32
        };
        let tallest = ((height as f32) * 0.64).round().max(5.0) as u32;
        // Use the largest font whose digits fit the badge height and whose label fits the
        // canvas width. Hinted sizes jump by whole pixels, so try every size.
        let fit = |label: &str, padding: u32| {
            let mut chosen = None;
            for em in (4..=(height as i32 * 2)).rev() {
                let Some(ink) = compose_label(label, em) else { continue };
                if ink.height > tallest {
                    continue;
                }
                let fits = ink.width + 2 * padding <= canvas;
                chosen = Some(ink);
                if fits {
                    break;
                }
            }
            chosen
        };

        // "1".."99" sit in a round pill. "99+" needs the full width, so it gets a rounded
        // rectangle with a slim margin. If even that leaves the digits too small (the 16-20 px
        // badges at 100-125 % scaling), show "9+"; the window title keeps the exact count.
        let pill_padding = ((height as f32) * 0.15).round().max(1.0) as u32;
        let mut shape = None;
        if unread > 99 {
            let padding = (canvas / 16).max(1);
            if let Some(label) = fit("99+", padding) {
                if label.height >= MIN_THREE_GLYPH_DIGITS {
                    let radius = (height as f32 * 0.32).round();
                    shape = Some((label, padding, radius));
                }
            }
        }
        let (label, padding, radius) = match shape {
            Some(shape) => shape,
            None => {
                let text = if unread > 99 { "9+".to_owned() } else { unread_label(unread) };
                (fit(&text, pill_padding)?, pill_padding, height as f32 / 2.0)
            }
        };
        let width = (label.width + 2 * padding).max(height).min(canvas);
        let (left, top) = if tray {
            (canvas - width, canvas - height)
        } else {
            ((canvas - width) / 2, (canvas - height) / 2)
        };
        Some(Self { left, top, width, height, radius, label })
    }

    /// Whether (x, y) lies inside the badge grown by `grow` pixels.
    fn contains(&self, x: f32, y: f32, grow: f32) -> bool {
        let radius = self.radius.min(self.height as f32 / 2.0);
        let (left, top) = (self.left as f32, self.top as f32);
        let (right, bottom) = (left + self.width as f32, top + self.height as f32);
        let cx = x.clamp(left + radius, (right - radius).max(left + radius));
        let cy = y.clamp(top + radius, (bottom - radius).max(top + radius));
        let (dx, dy) = (x - cx, y - cy);
        dx * dx + dy * dy <= (radius + grow) * (radius + grow)
    }
}

/// Samples per axis for the pill edge and the cut-out ring.
#[cfg(windows)]
const SAMPLES: u32 = 8;

#[cfg(windows)]
fn draw_badge(canvas: &mut image::RgbaImage, badge: &BadgeShape, cutout: f32) {
    let size = canvas.width();
    let label_left = badge.left as i32 + (badge.width as i32 - badge.label.width as i32) / 2;
    let label_top = badge.top as i32 + (badge.height as i32 - badge.label.height as i32 + 1) / 2;
    let ink_at = |x: u32, y: u32| {
        let (lx, ly) = (x as i32 - label_left, y as i32 - label_top);
        if (0..badge.label.width as i32).contains(&lx) && (0..badge.label.height as i32).contains(&ly) {
            badge.label.coverage[(ly as u32 * badge.label.width + lx as u32) as usize]
        } else {
            0.0
        }
    };

    const RED: [f32; 3] = [255.0, 59.0, 48.0];
    let total = (SAMPLES * SAMPLES) as f32;
    for y in 0..size {
        for x in 0..size {
            let (mut fill, mut cut) = (0u32, 0u32);
            for sy in 0..SAMPLES {
                for sx in 0..SAMPLES {
                    let fx = x as f32 + (sx as f32 + 0.5) / SAMPLES as f32;
                    let fy = y as f32 + (sy as f32 + 0.5) / SAMPLES as f32;
                    fill += u32::from(badge.contains(fx, fy, 0.0));
                    cut += u32::from(cutout > 0.0 && badge.contains(fx, fy, cutout));
                }
            }
            let fill = fill as f32 / total;
            let cut = cut as f32 / total;
            let ink = ink_at(x, y);
            let pixel = canvas.get_pixel_mut(x, y);
            // A thin transparent ring separates the badge from the logo underneath.
            let below = pixel[3] as f32 / 255.0 * (1.0 - cut.max(fill));
            let above = fill.max(ink);
            let alpha = above + below;
            if alpha <= 0.0 {
                *pixel = image::Rgba([0, 0, 0, 0]);
                continue;
            }
            let mut out = [0u8; 4];
            for c in 0..3 {
                let badge_color = RED[c] + (255.0 - RED[c]) * ink;
                out[c] = ((badge_color * above + pixel[c] as f32 * below) / alpha).round() as u8;
            }
            out[3] = (alpha * 255.0).round().min(255.0) as u8;
            *pixel = image::Rgba(out);
        }
    }
}

#[cfg(windows)]
fn render_icon(unread: usize, with_app_icon: bool, pixels: u32) -> Option<image::RgbaImage> {
    use image::imageops::{self, FilterType};

    let badge = BadgeShape::new(unread, pixels, with_app_icon)?;
    let mut icon = if with_app_icon {
        let app = image::load_from_memory(super::theme::APP_ICON_PNG).ok()?.into_rgba8();
        imageops::resize(&app, pixels, pixels, FilterType::Lanczos3)
    } else {
        image::RgbaImage::new(pixels, pixels)
    };
    let cutout = if with_app_icon { (pixels as f32 / 16.0).max(1.0) } else { 0.0 };
    draw_badge(&mut icon, &badge, cutout);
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

/// Writes enlarged previews of every badge size to `ZEPLAO_BADGE_PREVIEW`.
#[cfg(all(test, windows))]
#[test]
fn writes_badge_previews_when_requested() {
    let Some(dir) = std::env::var_os("ZEPLAO_BADGE_PREVIEW") else { return };
    let dir = std::path::PathBuf::from(dir);
    std::fs::create_dir_all(&dir).unwrap();
    for (tray, sizes) in [(false, [16u32, 20, 24, 32]), (true, [16, 20, 24, 32])] {
        for size in sizes {
            for unread in [1usize, 7, 42, 99, 150] {
                let icon = render_icon(unread, tray, size).unwrap();
                let zoom = image::imageops::resize(&icon, size * 12, size * 12, image::imageops::FilterType::Nearest);
                let kind = if tray { "tray" } else { "overlay" };
                zoom.save(dir.join(format!("{kind}-{size}-{unread}.png"))).unwrap();
            }
        }
    }
}
