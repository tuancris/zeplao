pub(super) fn write(pixels: image::RgbaImage, caption: Option<&str>) -> Result<(), ()> {
    let mut clipboard = arboard::Clipboard::new().map_err(|_| ())?;
    clipboard
        .set_image(arboard::ImageData {
            width: pixels.width() as usize,
            height: pixels.height() as usize,
            bytes: pixels.into_raw().into(),
        })
        .map_err(|_| ())?;
    if let Some(text) = caption {
        #[cfg(windows)]
        {
            let _lock = clipboard_win::Clipboard::new_attempts(10).map_err(|_| ())?;
            clipboard_win::raw::set_string_with(text, clipboard_win::options::NoClear)
                .map_err(|_| ())?;
        }
        #[cfg(target_os = "macos")]
        {
            use objc2_app_kit::{NSPasteboard, NSPasteboardTypeString};
            let board = NSPasteboard::generalPasteboard();
            let value = objc2_foundation::NSString::from_str(text);
            // AppKit exports this constant as an extern static.
            if !board.setString_forType(&value, unsafe { NSPasteboardTypeString }) {
                return Err(());
            }
        }
        #[cfg(not(any(windows, target_os = "macos")))]
        let _ = text;
    }
    Ok(())
}

#[cfg(all(test, windows))]
#[test]
#[ignore = "requires an interactive desktop and replaces the system clipboard"]
fn clipboard_roundtrip() {
    for caption in [Some("Chú thích ảnh"), None] {
        let image = image::RgbaImage::from_pixel(334, 720, image::Rgba([10, 140, 200, 255]));
        write(image.clone(), caption).unwrap();
        let mut reader = arboard::Clipboard::new().unwrap();
        let data = reader.get_image().unwrap();
        assert_eq!((data.width, data.height), (334, 720));
        assert_eq!(data.bytes.as_ref(), image.as_raw());
        assert_eq!(reader.get_text().ok().as_deref(), caption);
    }
}
