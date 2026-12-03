//! Downloads one voice attachment and plays it through the native audio output.

use std::io::Cursor;
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::Arc;
use std::time::Duration;

use eframe::egui;
use rodio::Source;
use tokio::sync::{oneshot, Mutex};

use super::{WorkerCmd, ZaloGuiApp, WORKER_TX};

/// Latest state reported by the native voice playback task.
#[derive(Clone, Copy)]
pub enum VoiceStatus {
    /// The attachment is being fetched and decoded.
    Loading,
    /// The audio output is playing the recording.
    Playing {
        /// Position reported by the audio output.
        elapsed: Duration,
        /// Total duration if the decoder can determine it.
        duration: Option<Duration>,
    },
}

pub(super) struct VoicePlayback {
    account: String,
    thread_id: String,
    message_id: String,
    status: VoiceStatus,
    updates: Receiver<Result<VoiceStatus, String>>,
    _stop: oneshot::Sender<()>,
}

impl VoicePlayback {
    pub(super) fn status(&self, thread_id: &str, message_id: &str) -> Option<VoiceStatus> {
        (self.thread_id == thread_id && self.message_id == message_id).then_some(self.status)
    }
}

impl ZaloGuiApp {
    pub(super) fn toggle_voice_playback(
        &mut self,
        thread_id: &str,
        message_id: String,
        url: String,
    ) {
        if self
            .voice_playback
            .take()
            .is_some_and(|playback| playback.status(thread_id, &message_id).is_some())
        {
            return;
        }

        let (updates, receiver) = mpsc::channel();
        let (stop, cancelled) = oneshot::channel();
        if WORKER_TX.get().is_some_and(|tx| {
            tx.send(WorkerCmd::PlayVoice {
                url,
                cancelled,
                updates,
            })
            .is_ok()
        }) {
            self.voice_playback = Some(VoicePlayback {
                account: self.user_uin.clone(),
                thread_id: thread_id.to_owned(),
                message_id,
                status: VoiceStatus::Loading,
                updates: receiver,
                _stop: stop,
            });
        } else {
            self.show_toast("Không thể mở trình phát tin nhắn thoại.");
        }
    }

    pub(super) fn update_voice_playback(&mut self) {
        let Some(playback) = self.voice_playback.as_mut() else {
            return;
        };
        let thread = self.threads.get(self.selected_thread_index);
        if self.app_locked
            || !self.is_logged_in
            || playback.account != self.user_uin
            || !thread.is_some_and(|thread| thread.id == playback.thread_id)
        {
            self.voice_playback = None;
            return;
        }
        loop {
            match playback.updates.try_recv() {
                Ok(Ok(status)) => playback.status = status,
                Ok(Err(error)) => {
                    self.voice_playback = None;
                    self.show_toast(error);
                    return;
                }
                Err(TryRecvError::Empty) => return,
                Err(TryRecvError::Disconnected) => {
                    self.voice_playback = None;
                    return;
                }
            }
        }
    }
}

pub(super) async fn run(
    session: Arc<Mutex<crate::session::Session>>,
    url: String,
    mut cancelled: oneshot::Receiver<()>,
    updates: Sender<Result<VoiceStatus, String>>,
    ctx: egui::Context,
) {
    let bytes = tokio::select! {
        biased;
        _ = &mut cancelled => return,
        result = async {
            let client = tokio::time::timeout(Duration::from_secs(5), session.lock())
                .await
                .map_err(|_| "Phiên đang bận. Hãy thử phát tin nhắn thoại lại.")?
                .http
                .clone();
            download(&client, &url).await
        } => result,
    };
    let play_updates = updates.clone();
    let play_ctx = ctx.clone();
    let result = match bytes {
        Ok(bytes) => {
            tokio::task::spawn_blocking(move || play(bytes, cancelled, &play_updates, &play_ctx))
                .await
                .unwrap_or_else(|_| Err("Trình phát tin nhắn thoại bị gián đoạn.".into()))
        }
        Err(error) => Err(error),
    };
    if let Err(error) = result {
        let _ = updates.send(Err(error));
    }
    drop(updates);
    ctx.request_repaint();
}

async fn download(client: &reqwest::Client, url: &str) -> Result<Vec<u8>, String> {
    const MAX_BYTES: usize = 16 * 1024 * 1024;
    let too_large = "Tin nhắn thoại quá lớn để phát trong ứng dụng.";
    let mut response = client
        .get(url)
        .timeout(Duration::from_secs(25))
        .send()
        .await
        .map_err(|_| "Không tải được tin nhắn thoại. Hãy thử lại.")?;
    if matches!(
        response.status(),
        reqwest::StatusCode::NOT_FOUND | reqwest::StatusCode::GONE
    ) {
        return Err("Tệp âm thanh không còn trên máy chủ.".into());
    }
    if !response.status().is_success() {
        return Err(format!(
            "Không tải được tin nhắn thoại (HTTP {}).",
            response.status().as_u16()
        ));
    }
    if response
        .content_length()
        .is_some_and(|size| size > MAX_BYTES as u64)
    {
        return Err(too_large.into());
    }
    let mut bytes = Vec::with_capacity(response.content_length().unwrap_or(0) as usize);
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| "Tải tin nhắn thoại bị gián đoạn.")?
    {
        if bytes.len() + chunk.len() > MAX_BYTES {
            return Err(too_large.into());
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

fn play(
    bytes: Vec<u8>,
    mut cancelled: oneshot::Receiver<()>,
    updates: &Sender<Result<VoiceStatus, String>>,
    ctx: &egui::Context,
) -> Result<(), String> {
    use tokio::sync::oneshot::error::TryRecvError::Empty;

    if !matches!(cancelled.try_recv(), Err(Empty)) {
        return Ok(());
    }
    let decoder = rodio::Decoder::new(Cursor::new(bytes))
        .map_err(|_| "Không đọc được định dạng của tin nhắn thoại này.")?;
    let duration = decoder.total_duration();
    let (_stream, handle) = rodio::OutputStream::try_default()
        .map_err(|_| "Không mở được loa hoặc tai nghe mặc định.")?;
    let sink = rodio::Sink::try_new(&handle)
        .map_err(|_| "Không phát được tin nhắn thoại qua thiết bị âm thanh.")?;
    if !matches!(cancelled.try_recv(), Err(Empty)) {
        return Ok(());
    }
    sink.append(decoder);
    let mut next_update = std::time::Instant::now();
    while !sink.empty() && matches!(cancelled.try_recv(), Err(Empty)) {
        if std::time::Instant::now() >= next_update {
            let status = VoiceStatus::Playing {
                elapsed: sink.get_pos(),
                duration,
            };
            if updates.send(Ok(status)).is_err() {
                break;
            }
            ctx.request_repaint();
            next_update = std::time::Instant::now() + Duration::from_millis(150);
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    Ok(())
}
