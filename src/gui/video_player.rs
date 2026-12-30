//! Native in-app video + audio player built in Rust.
//!
//! On Windows, decodes MP4/MOV/MKV/WebM directly in-process via Windows Media Foundation
//! (`IMFSourceReader` -> RGB32 frames + f32 PCM audio -> `rodio` output + `egui` texture),
//! with zero external media player or `ffmpeg.exe` dependency.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::time::{Duration, Instant};

use eframe::egui;

/// Commands sent from the UI thread to the background video playback thread.
#[derive(Debug)]
enum PlayerCmd {
    SetPaused(bool),
    Seek(f64),
    SetVolume(f32),
    SetMuted(bool),
    Stop,
}

/// Decoded updates streamed from the playback thread back to the UI thread.
pub(super) enum PlayerUpdate {
    Ready {
        width: usize,
        height: usize,
        duration_secs: f64,
        has_audio: bool,
    },
    Frame {
        image: egui::ColorImage,
        position_secs: f64,
    },
    Position {
        position_secs: f64,
        ended: bool,
    },
    Error {
        message: String,
        corrupt_cache: bool,
    },
}

/// Live in-app playback state owned by `ZaloGuiApp` while `VideoPlayerModal` is open.
pub(crate) struct VideoPlaybackHandle {
    pub(super) url: String,
    #[allow(dead_code)]
    pub(super) path: PathBuf,
    pub(super) width: usize,
    pub(super) height: usize,
    pub(super) duration_secs: f64,
    pub(super) position_secs: f64,
    pub(super) paused: bool,
    pub(super) ended: bool,
    pub(super) has_audio: bool,
    pub(super) volume: f32,
    pub(super) muted: bool,
    pub(super) error: Option<String>,
    pub(super) texture: Option<egui::TextureHandle>,
    cmd_tx: Sender<PlayerCmd>,
    update_rx: Receiver<PlayerUpdate>,
    stop_flag: Arc<AtomicBool>,
}

impl Drop for VideoPlaybackHandle {
    fn drop(&mut self) {
        self.stop_flag.store(true, Ordering::Relaxed);
        let _ = self.cmd_tx.send(PlayerCmd::Stop);
    }
}

impl VideoPlaybackHandle {
    pub(super) fn start(url: String, path: PathBuf, ctx: egui::Context) -> Self {
        let (cmd_tx, cmd_rx) = mpsc::channel();
        let (update_tx, update_rx) = mpsc::channel();
        let stop_flag = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop_flag);
        let path_bg = path.clone();

        std::thread::Builder::new()
            .name("zeplao-video-player".into())
            .spawn(move || {
                run_playback_thread(&path_bg, cmd_rx, update_tx, stop_bg, ctx);
            })
            .ok();

        Self {
            url,
            path,
            width: 0,
            height: 0,
            duration_secs: 0.0,
            position_secs: 0.0,
            paused: false,
            ended: false,
            has_audio: false,
            volume: 1.0,
            muted: false,
            error: None,
            texture: None,
            cmd_tx,
            update_rx,
            stop_flag,
        }
    }

    pub(super) fn toggle_pause(&mut self) {
        if self.ended {
            self.ended = false;
            self.paused = false;
            self.position_secs = 0.0;
            let _ = self.cmd_tx.send(PlayerCmd::Seek(0.0));
            let _ = self.cmd_tx.send(PlayerCmd::SetPaused(false));
        } else {
            self.paused = !self.paused;
            let _ = self.cmd_tx.send(PlayerCmd::SetPaused(self.paused));
        }
    }

    pub(super) fn seek(&mut self, secs: f64) {
        let clamped = if self.duration_secs > 0.0 {
            secs.clamp(0.0, self.duration_secs)
        } else {
            secs.max(0.0)
        };
        self.position_secs = clamped;
        self.ended = false;
        let _ = self.cmd_tx.send(PlayerCmd::Seek(clamped));
    }

    pub(super) fn set_volume(&mut self, vol: f32) {
        self.volume = vol.clamp(0.0, 1.0);
        if self.volume > 0.0 && self.muted {
            self.muted = false;
            let _ = self.cmd_tx.send(PlayerCmd::SetMuted(false));
        }
        let _ = self.cmd_tx.send(PlayerCmd::SetVolume(self.volume));
    }

    pub(super) fn toggle_mute(&mut self) {
        self.muted = !self.muted;
        let _ = self.cmd_tx.send(PlayerCmd::SetMuted(self.muted));
    }

    /// Drain decoded frames and status updates from the playback thread.
    /// Returns `Some(true)` if the file appears corrupt/truncated so the caller can self-heal cache.
    pub(super) fn poll(&mut self, ctx: &egui::Context) -> Option<bool> {
        let mut latest_frame: Option<(egui::ColorImage, f64)> = None;
        let mut corrupt_cache = None;
        loop {
            match self.update_rx.try_recv() {
                Ok(PlayerUpdate::Ready {
                    width,
                    height,
                    duration_secs,
                    has_audio,
                }) => {
                    self.width = width;
                    self.height = height;
                    self.duration_secs = duration_secs;
                    self.has_audio = has_audio;
                    self.error = None;
                }
                Ok(PlayerUpdate::Frame {
                    image,
                    position_secs,
                }) => {
                    latest_frame = Some((image, position_secs));
                }
                Ok(PlayerUpdate::Position {
                    position_secs,
                    ended,
                }) => {
                    self.position_secs = position_secs;
                    if ended {
                        self.ended = true;
                        self.paused = true;
                    }
                }
                Ok(PlayerUpdate::Error {
                    message,
                    corrupt_cache: is_corrupt,
                }) => {
                    self.error = Some(message);
                    self.paused = true;
                    if is_corrupt {
                        corrupt_cache = Some(true);
                    }
                }
                Err(TryRecvError::Empty) | Err(TryRecvError::Disconnected) => break,
            }
        }
        if let Some((img, pos)) = latest_frame {
            self.position_secs = pos;
            if let Some(tex) = self.texture.as_mut() {
                tex.set(img, egui::TextureOptions::LINEAR);
            } else {
                self.texture = Some(ctx.load_texture(
                    "zeplao_video_frame",
                    img,
                    egui::TextureOptions::LINEAR,
                ));
            }
        }
        corrupt_cache
    }
}

/// Format seconds cleanly as `MM:SS` (or `H:MM:SS` for >= 1 hour).
pub(super) fn format_playback_time(secs: f64) -> String {
    let total = secs.max(0.0).round() as u64;
    let h = total / 3600;
    let m = (total % 3600) / 60;
    let s = total % 60;
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m:02}:{s:02}")
    }
}

/// Convert an RGB32 (BGRA) buffer with arbitrary signed stride into an `egui::ColorImage`,
/// optionally downsampling by 2x when wider than `max_width` so 4K videos upload smoothly.
fn bgra_stride_to_color_image(
    src: &[u8],
    width: usize,
    height: usize,
    stride: i32,
    max_width: usize,
) -> Option<egui::ColorImage> {
    if width == 0 || height == 0 {
        return None;
    }
    let abs_stride = stride.unsigned_abs() as usize;
    let row_bytes = width.checked_mul(4)?;
    if abs_stride < row_bytes || src.len() < abs_stride.checked_mul(height)? {
        return None;
    }
    let step = if max_width > 0 && width > max_width {
        (width / max_width).max(2)
    } else {
        1
    };
    let out_w = (width / step).max(1);
    let out_h = (height / step).max(1);
    let mut rgba = Vec::with_capacity(out_w.checked_mul(out_h)?.checked_mul(4)?);
    let bottom_up = stride < 0;
    for oy in 0..out_h {
        let sy = oy * step;
        let src_row_idx = if bottom_up { height - 1 - sy } else { sy };
        let row_start = src_row_idx * abs_stride;
        for ox in 0..out_w {
            let sx = ox * step;
            let i = row_start + sx * 4;
            rgba.push(src[i + 2]); // R
            rgba.push(src[i + 1]); // G
            rgba.push(src[i]); // B
            rgba.push(255); // A
        }
    }
    Some(egui::ColorImage::from_rgba_unmultiplied(
        [out_w, out_h],
        &rgba,
    ))
}

#[cfg(windows)]
fn clean_windows_path(path: &Path) -> String {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|d| d.join(path))
            .unwrap_or_else(|_| path.to_path_buf())
    };
    let s = abs.to_string_lossy();
    s.strip_prefix(r"\\?\").unwrap_or(&s).to_string()
}

/// Decode the first video frame directly using Windows Media Foundation (`IMFSourceReader`),
/// serving as a rock-solid fallback thumbnailer when `IShellItemImageFactory` declines.
#[cfg(windows)]
pub(crate) fn extract_first_frame_mf(path: &Path) -> Option<image::RgbaImage> {
    use windows::core::HSTRING;
    use windows::Win32::Media::MediaFoundation::{
        IMFAttributes, IMFSourceReader, MFCreateAttributes, MFCreateMediaType,
        MFCreateSourceReaderFromURL, MFShutdown, MFStartup, MFVideoFormat_RGB32,
        MFMediaType_Video, MFSTARTUP_LITE, MF_MT_DEFAULT_STRIDE, MF_MT_FRAME_SIZE,
        MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE, MF_SOURCE_READERF_ENDOFSTREAM,
        MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, MF_SOURCE_READER_FIRST_VIDEO_STREAM, MF_VERSION,
    };
    use windows::Win32::System::Com::{
        CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED,
    };

    let clean = clean_windows_path(path);
    let url = HSTRING::from(&clean);

    unsafe {
        let com_ok = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
        let mf_ok = MFStartup(MF_VERSION, MFSTARTUP_LITE).is_ok();
        struct Guard(bool, bool);
        impl Drop for Guard {
            fn drop(&mut self) {
                if self.1 {
                    let _ = unsafe { MFShutdown() };
                }
                if self.0 {
                    unsafe { CoUninitialize() };
                }
            }
        }
        let _guard = Guard(com_ok, mf_ok);
        if !mf_ok {
            return None;
        }

        let mut attrs: Option<IMFAttributes> = None;
        MFCreateAttributes(&mut attrs, 1).ok()?;
        let attrs = attrs?;
        let _ = attrs.SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1);

        let reader: IMFSourceReader = MFCreateSourceReaderFromURL(&url, &attrs).ok()?;
        let vstream = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
        let out_type = MFCreateMediaType().ok()?;
        out_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).ok()?;
        out_type.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32).ok()?;
        reader.SetCurrentMediaType(vstream, None, &out_type).ok()?;

        for _ in 0..12 {
            let mut flags = 0u32;
            let mut sample = None;
            if reader
                .ReadSample(vstream, 0, None, Some(&mut flags), None, Some(&mut sample))
                .is_err()
            {
                return None;
            }
            if (flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32) != 0 {
                break;
            }
            let Some(sample) = sample else {
                continue;
            };
            let cur_type = reader.GetCurrentMediaType(vstream).ok()?;
            let frame_size = cur_type.GetUINT64(&MF_MT_FRAME_SIZE).ok()?;
            let width = (frame_size >> 32) as usize;
            let height = (frame_size & 0xFFFF_FFFF) as usize;
            let stride = cur_type
                .GetUINT32(&MF_MT_DEFAULT_STRIDE)
                .map(|v| v as i32)
                .unwrap_or((width * 4) as i32);
            let buf = sample.ConvertToContiguousBuffer().ok()?;
            let mut ptr = std::ptr::null_mut();
            let mut cur_len = 0u32;
            buf.Lock(&mut ptr, None, Some(&mut cur_len)).ok()?;
            let bytes = std::slice::from_raw_parts(ptr, cur_len as usize);
            let col = bgra_stride_to_color_image(bytes, width, height, stride, 480);
            let _ = buf.Unlock();
            if let Some(col) = col {
                let raw: Vec<u8> = col
                    .pixels
                    .iter()
                    .flat_map(|c| [c.r(), c.g(), c.b(), 255])
                    .collect();
                return image::RgbaImage::from_raw(col.size[0] as u32, col.size[1] as u32, raw);
            }
        }
        None
    }
}

#[cfg(not(windows))]
pub(crate) fn extract_first_frame_mf(_path: &Path) -> Option<image::RgbaImage> {
    None
}

/// Probe basic metadata + decode 1 video frame (and optionally 1 audio chunk) silently without
/// opening any audio device or GUI window. Used by automated tests.
#[cfg(all(windows, test))]
pub(crate) fn probe_decode_mp4_silent(path: &Path) -> Result<(usize, usize, f64, bool), String> {
    use windows::core::HSTRING;
    use windows::Win32::Media::MediaFoundation::{
        IMFAttributes, IMFSourceReader, MFAudioFormat_Float, MFCreateAttributes,
        MFCreateMediaType, MFCreateSourceReaderFromURL, MFMediaType_Audio, MFMediaType_Video,
        MFShutdown, MFStartup, MFVideoFormat_RGB32, MFSTARTUP_LITE, MF_MT_DEFAULT_STRIDE,
        MF_MT_FRAME_SIZE, MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE, MF_PD_DURATION,
        MF_SOURCE_READERF_ENDOFSTREAM, MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING,
        MF_SOURCE_READER_FIRST_AUDIO_STREAM, MF_SOURCE_READER_FIRST_VIDEO_STREAM,
        MF_SOURCE_READER_MEDIASOURCE, MF_VERSION,
    };
    use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};

    let clean = clean_windows_path(path);
    let url = HSTRING::from(&clean);
    unsafe {
        let com_ok = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
        let mf_ok = MFStartup(MF_VERSION, MFSTARTUP_LITE).is_ok();
        struct Guard(bool, bool);
        impl Drop for Guard {
            fn drop(&mut self) {
                if self.1 {
                    let _ = unsafe { MFShutdown() };
                }
                if self.0 {
                    unsafe { CoUninitialize() };
                }
            }
        }
        let _guard = Guard(com_ok, mf_ok);
        if !mf_ok {
            return Err("MFStartup failed".into());
        }
        let mut attrs: Option<IMFAttributes> = None;
        MFCreateAttributes(&mut attrs, 1).map_err(|e| e.to_string())?;
        let attrs = attrs.ok_or("null attrs")?;
        let _ = attrs.SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1);
        let reader: IMFSourceReader =
            MFCreateSourceReaderFromURL(&url, &attrs).map_err(|e| e.to_string())?;
        let vstream = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
        let astream = MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32;

        let vtype = MFCreateMediaType().map_err(|e| e.to_string())?;
        vtype
            .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
            .map_err(|e| e.to_string())?;
        vtype
            .SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32)
            .map_err(|e| e.to_string())?;
        reader
            .SetCurrentMediaType(vstream, None, &vtype)
            .map_err(|e| e.to_string())?;

        let has_audio = (|| -> Option<bool> {
            let atype = MFCreateMediaType().ok()?;
            atype.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio).ok()?;
            atype.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_Float).ok()?;
            reader.SetCurrentMediaType(astream, None, &atype).ok()?;
            Some(true)
        })()
        .unwrap_or(false);

        let duration_secs = reader
            .GetPresentationAttribute(MF_SOURCE_READER_MEDIASOURCE.0 as u32, &MF_PD_DURATION)
            .ok()
            .and_then(|pv| u64::try_from(&pv).ok())
            .map(|hns| hns as f64 / 10_000_000.0)
            .unwrap_or(0.0);

        for _ in 0..10 {
            let mut flags = 0u32;
            let mut sample = None;
            reader
                .ReadSample(vstream, 0, None, Some(&mut flags), None, Some(&mut sample))
                .map_err(|e| e.to_string())?;
            if (flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32) != 0 {
                break;
            }
            if let Some(sample) = sample {
                let cur_type = reader
                    .GetCurrentMediaType(vstream)
                    .map_err(|e| e.to_string())?;
                let frame_size = cur_type
                    .GetUINT64(&MF_MT_FRAME_SIZE)
                    .map_err(|e| e.to_string())?;
                let width = (frame_size >> 32) as usize;
                let height = (frame_size & 0xFFFF_FFFF) as usize;
                let stride = cur_type
                    .GetUINT32(&MF_MT_DEFAULT_STRIDE)
                    .map(|v| v as i32)
                    .unwrap_or((width * 4) as i32);
                let buf = sample
                    .ConvertToContiguousBuffer()
                    .map_err(|e| e.to_string())?;
                let mut ptr = std::ptr::null_mut();
                let mut cur_len = 0u32;
                buf.Lock(&mut ptr, None, Some(&mut cur_len))
                    .map_err(|e| e.to_string())?;
                let bytes = std::slice::from_raw_parts(ptr, cur_len as usize);
                let img = bgra_stride_to_color_image(bytes, width, height, stride, 1280);
                let _ = buf.Unlock();
                if let Some(img) = img {
                    return Ok((img.size[0], img.size[1], duration_secs, has_audio));
                }
            }
        }
        Err("no video frame decoded".into())
    }
}

#[cfg(windows)]
fn run_playback_thread(
    path: &Path,
    cmd_rx: Receiver<PlayerCmd>,
    update_tx: Sender<PlayerUpdate>,
    stop_flag: Arc<AtomicBool>,
    ctx: egui::Context,
) {
    use windows::core::{GUID, HSTRING, PROPVARIANT};
    use windows::Win32::Media::MediaFoundation::{
        IMFAttributes, IMFSourceReader, MFAudioFormat_Float, MFCreateAttributes,
        MFCreateMediaType, MFCreateSourceReaderFromURL, MFMediaType_Audio, MFMediaType_Video,
        MFShutdown, MFStartup, MFVideoFormat_RGB32, MFSTARTUP_LITE, MF_MT_AUDIO_NUM_CHANNELS,
        MF_MT_AUDIO_SAMPLES_PER_SECOND, MF_MT_DEFAULT_STRIDE, MF_MT_FRAME_SIZE, MF_MT_MAJOR_TYPE,
        MF_MT_SUBTYPE, MF_PD_DURATION, MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED,
        MF_SOURCE_READERF_ENDOFSTREAM, MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING,
        MF_SOURCE_READER_FIRST_AUDIO_STREAM, MF_SOURCE_READER_FIRST_VIDEO_STREAM,
        MF_SOURCE_READER_MEDIASOURCE, MF_VERSION,
    };
    use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};

    let clean = clean_windows_path(path);
    let url = HSTRING::from(&clean);

    unsafe {
        let com_ok = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
        let mf_ok = MFStartup(MF_VERSION, MFSTARTUP_LITE).is_ok();
        struct Guard(bool, bool);
        impl Drop for Guard {
            fn drop(&mut self) {
                if self.1 {
                    let _ = unsafe { MFShutdown() };
                }
                if self.0 {
                    unsafe { CoUninitialize() };
                }
            }
        }
        let _guard = Guard(com_ok, mf_ok);
        if !mf_ok {
            let _ = update_tx.send(PlayerUpdate::Error {
                message: "Không khởi tạo được bộ giải mã video Windows Media Foundation.".into(),
                corrupt_cache: false,
            });
            ctx.request_repaint();
            return;
        }

        let mut attrs: Option<IMFAttributes> = None;
        if MFCreateAttributes(&mut attrs, 1).is_err() {
            let _ = update_tx.send(PlayerUpdate::Error {
                message: "Không tạo được cấu hình bộ giải mã video.".into(),
                corrupt_cache: false,
            });
            ctx.request_repaint();
            return;
        }
        let Some(attrs) = attrs else { return };
        let _ = attrs.SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1);

        let reader: IMFSourceReader = match MFCreateSourceReaderFromURL(&url, &attrs) {
            Ok(r) => r,
            Err(e) => {
                let code = e.code().0 as u32;
                // 0xC00D36E5 / 0xC00D36C4 / 0x8007000D etc. -> truncated or invalid cached file
                let corrupt_cache = matches!(
                    code,
                    0xC00D_36E5 | 0xC00D_36C4 | 0xC00D_36B2 | 0xC00D_36B4 | 0xC00D_36BE
                );
                let _ = update_tx.send(PlayerUpdate::Error {
                    message: format!("Không mở được tệp video (0x{code:08X}): {}", e.message()),
                    corrupt_cache,
                });
                ctx.request_repaint();
                return;
            }
        };

        let vstream = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
        let astream = MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32;

        // Configure video output -> RGB32 (hardware YUV->RGB32 + rotation via VIDEO_PROCESSING)
        let vtype = match MFCreateMediaType() {
            Ok(t) => t,
            Err(e) => {
                let _ = update_tx.send(PlayerUpdate::Error {
                    message: format!("Lỗi cấu hình luồng video: {e}"),
                    corrupt_cache: false,
                });
                ctx.request_repaint();
                return;
            }
        };
        let _ = vtype.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video);
        let _ = vtype.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32);
        if let Err(e) = reader.SetCurrentMediaType(vstream, None, &vtype) {
            let _ = update_tx.send(PlayerUpdate::Error {
                message: format!("Video dùng codec chưa được hỗ trợ ({e})"),
                corrupt_cache: true,
            });
            ctx.request_repaint();
            return;
        }

        let read_video_geom = |r: &IMFSourceReader| -> (usize, usize, i32) {
            if let Ok(mt) = r.GetCurrentMediaType(vstream) {
                if let Ok(fs) = mt.GetUINT64(&MF_MT_FRAME_SIZE) {
                    let w = (fs >> 32) as usize;
                    let h = (fs & 0xFFFF_FFFF) as usize;
                    let stride = mt
                        .GetUINT32(&MF_MT_DEFAULT_STRIDE)
                        .map(|v| v as i32)
                        .unwrap_or((w * 4) as i32);
                    return (w, h, stride);
                }
            }
            (0, 0, 0)
        };
        let (mut width, mut height, mut stride) = read_video_geom(&reader);

        // Configure optional audio stream -> 32-bit float PCM -> rodio
        let mut audio_channels: u16 = 2;
        let mut audio_rate: u32 = 48_000;
        let mut has_audio = false;
        if let Ok(atype) = MFCreateMediaType() {
            let _ = atype.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio);
            let _ = atype.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_Float);
            if reader.SetCurrentMediaType(astream, None, &atype).is_ok() {
                if let Ok(cur_a) = reader.GetCurrentMediaType(astream) {
                    audio_channels = cur_a
                        .GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS)
                        .unwrap_or(2)
                        .clamp(1, 8) as u16;
                    audio_rate = cur_a
                        .GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND)
                        .unwrap_or(48_000)
                        .max(8_000);
                    has_audio = true;
                }
            }
        }

        let duration_secs = reader
            .GetPresentationAttribute(MF_SOURCE_READER_MEDIASOURCE.0 as u32, &MF_PD_DURATION)
            .ok()
            .and_then(|pv| u64::try_from(&pv).ok())
            .map(|hns| hns as f64 / 10_000_000.0)
            .unwrap_or(0.0);

        let _ = update_tx.send(PlayerUpdate::Ready {
            width,
            height,
            duration_secs,
            has_audio,
        });
        ctx.request_repaint();

        let audio_output = if has_audio {
            rodio::OutputStream::try_default().ok()
        } else {
            None
        };
        let mut audio_sink = audio_output
            .as_ref()
            .and_then(|(_, handle)| rodio::Sink::try_new(handle).ok());

        let mut paused = false;
        let mut volume: f32 = 1.0;
        let mut muted = false;
        let mut audio_eof = !has_audio || audio_sink.is_none();
        let mut video_eof = false;
        let mut audio_pts_secs: f64 = 0.0;
        let mut last_video_pts: f64 = 0.0;
        let mut clock_anchor: Option<(Instant, f64)> = None;

        // Helper to decode and push a few audio buffers ahead of the current video PTS.
        let pump_audio = |reader: &IMFSourceReader,
                          sink_opt: &Option<rodio::Sink>,
                          audio_eof: &mut bool,
                          audio_pts_secs: &mut f64,
                          target_pts: f64,
                          audio_channels: &mut u16,
                          audio_rate: &mut u32| {
            let Some(sink) = sink_opt.as_ref() else {
                *audio_eof = true;
                return;
            };
            while !*audio_eof && (*audio_pts_secs < target_pts + 0.45 || sink.len() < 3) && sink.len() < 12 {
                let mut flags = 0u32;
                let mut ts_hns = 0i64;
                let mut sample = None;
                if reader
                    .ReadSample(
                        astream,
                        0,
                        None,
                        Some(&mut flags),
                        Some(&mut ts_hns),
                        Some(&mut sample),
                    )
                    .is_err()
                {
                    *audio_eof = true;
                    break;
                }
                if (flags & MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0 as u32) != 0 {
                    if let Ok(cur_a) = reader.GetCurrentMediaType(astream) {
                        *audio_channels = cur_a
                            .GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS)
                            .unwrap_or(2)
                            .clamp(1, 8) as u16;
                        *audio_rate = cur_a
                            .GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND)
                            .unwrap_or(48_000)
                            .max(8_000);
                    }
                }
                if (flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32) != 0 {
                    *audio_eof = true;
                    break;
                }
                let Some(sample) = sample else {
                    continue;
                };
                if let Ok(buf) = sample.ConvertToContiguousBuffer() {
                    let mut ptr = std::ptr::null_mut();
                    let mut cur_len = 0u32;
                    if buf.Lock(&mut ptr, None, Some(&mut cur_len)).is_ok() {
                        let n_floats = (cur_len as usize) / 4;
                        let mut samples = Vec::with_capacity(n_floats);
                        let raw = std::slice::from_raw_parts(ptr, n_floats * 4);
                        for chunk in raw.chunks_exact(4) {
                            samples.push(f32::from_le_bytes([
                                chunk[0], chunk[1], chunk[2], chunk[3],
                            ]));
                        }
                        let _ = buf.Unlock();
                        if !samples.is_empty() {
                            let sample_dur = samples.len() as f64
                                / ((*audio_channels as f64) * (*audio_rate as f64));
                            let pts = (ts_hns.max(0) as f64) / 10_000_000.0;
                            let end_pts = pts + sample_dur;
                            *audio_pts_secs = end_pts;
                            // Skip audio chunks strictly behind the seek/video target so audio stays aligned.
                            if end_pts + 0.15 >= target_pts {
                                sink.append(rodio::buffer::SamplesBuffer::new(
                                    *audio_channels,
                                    *audio_rate,
                                    samples,
                                ));
                            }
                        }
                    }
                }
            }
        };

        let decode_one_video_frame =
            |reader: &IMFSourceReader,
             width: &mut usize,
             height: &mut usize,
             stride: &mut i32,
             video_eof: &mut bool|
             -> Option<(egui::ColorImage, f64)> {
                loop {
                    let mut flags = 0u32;
                    let mut ts_hns = 0i64;
                    let mut sample = None;
                    if reader
                        .ReadSample(
                            vstream,
                            0,
                            None,
                            Some(&mut flags),
                            Some(&mut ts_hns),
                            Some(&mut sample),
                        )
                        .is_err()
                    {
                        *video_eof = true;
                        return None;
                    }
                    if (flags & MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0 as u32) != 0 {
                        let (w, h, s) = read_video_geom(reader);
                        if w > 0 && h > 0 {
                            *width = w;
                            *height = h;
                            *stride = s;
                        }
                    }
                    if (flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32) != 0 {
                        *video_eof = true;
                        return None;
                    }
                    let Some(sample) = sample else {
                        continue;
                    };
                    let Ok(buf) = sample.ConvertToContiguousBuffer() else {
                        continue;
                    };
                    let mut ptr = std::ptr::null_mut();
                    let mut cur_len = 0u32;
                    if buf.Lock(&mut ptr, None, Some(&mut cur_len)).is_err() {
                        continue;
                    }
                    let bytes = std::slice::from_raw_parts(ptr, cur_len as usize);
                    let img = bgra_stride_to_color_image(bytes, *width, *height, *stride, 1280);
                    let _ = buf.Unlock();
                    if let Some(img) = img {
                        let pts = (ts_hns.max(0) as f64) / 10_000_000.0;
                        return Some((img, pts));
                    }
                }
            };

        while !stop_flag.load(Ordering::Relaxed) {
            // Drain control commands
            let mut seek_target: Option<f64> = None;
            loop {
                match cmd_rx.try_recv() {
                    Ok(PlayerCmd::Stop) => return,
                    Ok(PlayerCmd::SetPaused(p)) => {
                        paused = p;
                        if let Some(ref sink) = audio_sink {
                            if paused {
                                sink.pause();
                            } else {
                                sink.play();
                            }
                        }
                        if paused {
                            clock_anchor = None;
                        } else {
                            clock_anchor = Some((Instant::now(), last_video_pts));
                        }
                    }
                    Ok(PlayerCmd::Seek(secs)) => {
                        seek_target = Some(secs);
                    }
                    Ok(PlayerCmd::SetVolume(v)) => {
                        volume = v.clamp(0.0, 1.0);
                        if let Some(ref sink) = audio_sink {
                            sink.set_volume(if muted { 0.0 } else { volume });
                        }
                    }
                    Ok(PlayerCmd::SetMuted(m)) => {
                        muted = m;
                        if let Some(ref sink) = audio_sink {
                            sink.set_volume(if muted { 0.0 } else { volume });
                        }
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => return,
                }
            }

            if let Some(secs) = seek_target {
                let hns = (secs.max(0.0) * 10_000_000.0) as i64;
                let prop = PROPVARIANT::from(hns);
                if reader.SetCurrentPosition(&GUID::zeroed(), &prop).is_ok() {
                    video_eof = false;
                    audio_eof = !has_audio || audio_output.is_none();
                    audio_pts_secs = secs;
                    last_video_pts = secs;
                    // Rebuild fresh rodio sink to drop stale queued audio immediately.
                    if let Some(old) = audio_sink.take() {
                        old.stop();
                    }
                    audio_sink = audio_output
                        .as_ref()
                        .and_then(|(_, handle)| rodio::Sink::try_new(handle).ok());
                    if let Some(ref sink) = audio_sink {
                        sink.set_volume(if muted { 0.0 } else { volume });
                        if paused {
                            sink.pause();
                        }
                    }
                    if let Some((img, pts)) = decode_one_video_frame(
                        &reader,
                        &mut width,
                        &mut height,
                        &mut stride,
                        &mut video_eof,
                    ) {
                        last_video_pts = pts;
                        audio_pts_secs = pts;
                        let _ = update_tx.send(PlayerUpdate::Frame {
                            image: img,
                            position_secs: pts,
                        });
                        ctx.request_repaint();
                    }
                    clock_anchor = (!paused).then(|| (Instant::now(), last_video_pts));
                }
            }

            if paused || video_eof {
                std::thread::sleep(Duration::from_millis(15));
                continue;
            }

            pump_audio(
                &reader,
                &audio_sink,
                &mut audio_eof,
                &mut audio_pts_secs,
                last_video_pts,
                &mut audio_channels,
                &mut audio_rate,
            );

            let Some((img, pts)) = decode_one_video_frame(
                &reader,
                &mut width,
                &mut height,
                &mut stride,
                &mut video_eof,
            ) else {
                let _ = update_tx.send(PlayerUpdate::Position {
                    position_secs: duration_secs.max(last_video_pts),
                    ended: true,
                });
                ctx.request_repaint();
                paused = true;
                clock_anchor = None;
                continue;
            };

            let (anchor_instant, anchor_pts) = *clock_anchor.get_or_insert((Instant::now(), pts));
            let target_delta = (pts - anchor_pts).max(0.0);
            let mut seeked = false;
            while !stop_flag.load(Ordering::Relaxed) {
                let elapsed = anchor_instant.elapsed().as_secs_f64();
                let remain = target_delta - elapsed;
                if remain <= 0.002 {
                    break;
                }
                // Check for pause/seek/stop while waiting for frame presentation timestamp.
                if let Ok(cmd) = cmd_rx.recv_timeout(Duration::from_secs_f64(remain.min(0.015))) {
                    match cmd {
                        PlayerCmd::Stop => return,
                        PlayerCmd::SetPaused(p) => {
                            paused = p;
                            if let Some(ref sink) = audio_sink {
                                if paused {
                                    sink.pause();
                                } else {
                                    sink.play();
                                }
                            }
                            if paused {
                                clock_anchor = None;
                                break;
                            }
                        }
                        PlayerCmd::Seek(secs) => {
                            let hns = (secs.max(0.0) * 10_000_000.0) as i64;
                            let prop = PROPVARIANT::from(hns);
                            if reader.SetCurrentPosition(&GUID::zeroed(), &prop).is_ok() {
                                video_eof = false;
                                audio_eof = !has_audio || audio_output.is_none();
                                audio_pts_secs = secs;
                                last_video_pts = secs;
                                if let Some(old) = audio_sink.take() {
                                    old.stop();
                                }
                                audio_sink = audio_output
                                    .as_ref()
                                    .and_then(|(_, handle)| rodio::Sink::try_new(handle).ok());
                                if let Some(ref sink) = audio_sink {
                                    sink.set_volume(if muted { 0.0 } else { volume });
                                }
                                clock_anchor = Some((Instant::now(), secs));
                                seeked = true;
                            }
                            break;
                        }
                        PlayerCmd::SetVolume(v) => {
                            volume = v.clamp(0.0, 1.0);
                            if let Some(ref sink) = audio_sink {
                                sink.set_volume(if muted { 0.0 } else { volume });
                            }
                        }
                        PlayerCmd::SetMuted(m) => {
                            muted = m;
                            if let Some(ref sink) = audio_sink {
                                sink.set_volume(if muted { 0.0 } else { volume });
                            }
                        }
                    }
                }
            }

            if paused || seeked {
                continue;
            }
            last_video_pts = pts;
            let _ = update_tx.send(PlayerUpdate::Frame {
                image: img,
                position_secs: pts,
            });
            ctx.request_repaint();
        }
    }
}

#[cfg(not(windows))]
fn run_playback_thread(
    _path: &Path,
    _cmd_rx: Receiver<PlayerCmd>,
    update_tx: Sender<PlayerUpdate>,
    _stop_flag: Arc<AtomicBool>,
    ctx: egui::Context,
) {
    let _ = update_tx.send(PlayerUpdate::Error {
        message: "Trình phát video tích hợp hiện hỗ trợ trên Windows; hãy bấm \"Mở trình phát máy\".".into(),
        corrupt_cache: false,
    });
    ctx.request_repaint();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_playback_time_handles_seconds_minutes_and_hours() {
        assert_eq!(format_playback_time(0.0), "00:00");
        assert_eq!(format_playback_time(7.4), "00:07");
        assert_eq!(format_playback_time(125.0), "02:05");
        assert_eq!(format_playback_time(3665.0), "1:01:05");
    }

    #[test]
    fn bgra_stride_conversion_swaps_channels_and_handles_negative_stride() {
        // 2x2 BGRA image: row 0 = blue(0,0,255), green(0,255,0); row 1 = red(255,0,0), white
        let raw = vec![
            255, 0, 0, 0, 0, 255, 0, 0, // row 0 (BGRA)
            0, 0, 255, 0, 255, 255, 255, 0, // row 1 (BGRA)
        ];
        let top_down = bgra_stride_to_color_image(&raw, 2, 2, 8, 1280).expect("top-down");
        assert_eq!(top_down.pixels[0], egui::Color32::from_rgb(0, 0, 255));
        assert_eq!(top_down.pixels[2], egui::Color32::from_rgb(255, 0, 0));

        let bottom_up = bgra_stride_to_color_image(&raw, 2, 2, -8, 1280).expect("bottom-up");
        assert_eq!(bottom_up.pixels[0], egui::Color32::from_rgb(255, 0, 0));
        assert_eq!(bottom_up.pixels[2], egui::Color32::from_rgb(0, 0, 255));
    }

    #[cfg(windows)]
    #[test]
    fn media_foundation_rejects_corrupt_truncated_mp4_silently() {
        let tmp = std::env::temp_dir().join(format!(
            "zeplao_corrupt_mp4_test_{}.mp4",
            std::process::id()
        ));
        // Fake truncated ftyp box without moov atom (mirrors 0xC00D36E5 truncated cache)
        let fake_mp4 = b"\x00\x00\x00\x18ftypmp42\x00\x00\x00\x00mp42isom\x00\x00\x01\x00mdat0123456789";
        std::fs::write(&tmp, fake_mp4).expect("write fake truncated mp4");
        let res = probe_decode_mp4_silent(&tmp);
        let _ = std::fs::remove_file(&tmp);
        assert!(res.is_err(), "corrupt/truncated MP4 must fail cleanly");
    }

    #[cfg(windows)]
    #[test]
    fn media_foundation_decodes_real_mp4_silently_when_sample_provided() {
        let Ok(sample) = std::env::var("ZEPLAO_TEST_MP4_PATH") else {
            return;
        };
        let path = PathBuf::from(sample);
        let (w, h, dur, has_audio) =
            probe_decode_mp4_silent(&path).expect("Media Foundation should decode real MP4");
        assert!(w >= 64 && h >= 64, "decoded size {w}x{h}");
        assert!(dur > 0.5, "decoded duration {dur}");
        let _ = has_audio;
        let thumb = extract_first_frame_mf(&path).expect("MF first-frame thumbnail");
        assert!(thumb.width() >= 64 && thumb.height() >= 64);
    }
}
