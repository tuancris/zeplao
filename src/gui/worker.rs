use super::*;

/// Thread (id, name, is_group) list the poll timer maps incoming messages onto; the GUI
/// republishes it whenever its threads change.
pub(super) static KNOWN_THREADS: std::sync::Mutex<Vec<(String, String, bool)>> =
    std::sync::Mutex::new(Vec::new());

/// Cache thread-id có bật vanish (memory-only) để sweep tick 2s early-return ngay
/// khi không thread nào bật — KHÔNG query DB mỗi tick.
pub(super) static VANISH_THREADS: std::sync::Mutex<Vec<String>> =
    std::sync::Mutex::new(Vec::new());

/// True when `s` belongs to the currently active account in `account_manager::active_uin()`.
pub(super) fn session_matches_active(s: &Session) -> bool {
    let uin = s.login.as_ref().map(|l| l.uin.as_str()).unwrap_or_default();
    !uin.is_empty() && uin == crate::account_manager::active_uin()
}

/// An old request may finish after the account or its credentials have changed.
fn same_worker_session(current: &Session, observed: &Session) -> bool {
    session_matches_active(current) && std::sync::Arc::ptr_eq(&current.jar, &observed.jar)
}

/// Persist the active session to `session.json` and its account snapshot.
fn persist_active_session(current: &Session) {
    if let Err(error) = current.save_to_file("session.json").and_then(|()| {
        crate::account_manager::refresh_session_snapshot(&crate::account_manager::active_uin())
            .map(|_| ())
    }) {
        crate::logger::log_error("gui::session_save", &error.to_string());
    }
}

/// Renew the active account's `zpw_sek` with its refresh token, like Zalo PC's
/// `RenewSession` module, so the session never reaches its server-side end while the
/// app is used. `force` skips the once-a-day schedule. Returns true when renewed.
pub(super) async fn renew_active_session(
    session: &tokio::sync::Mutex<Session>,
    force: bool,
) -> bool {
    let mut candidate = session.lock().await.clone();
    if !session_matches_active(&candidate)
        || QR_LOGIN_ACTIVE.load(std::sync::atomic::Ordering::SeqCst)
    {
        return false;
    }
    if candidate.refresh_token.is_none()
        || !(force || crate::login::renew_due(&candidate, crate::login::unix_now()))
    {
        return false;
    }
    let outcome = crate::login::renew_session(&mut candidate).await;
    let mut current = session.lock().await;
    if !same_worker_session(&current, &candidate) {
        return false;
    }
    match outcome {
        crate::login::RenewOutcome::Renewed => {
            if let Some(sek) = candidate.zpw_sek.clone() {
                current.set_zpw_sek(sek);
            }
            current.refresh_token = candidate.refresh_token.clone();
            current.last_renew_at = candidate.last_renew_at;
            current.clear_expired();
            persist_active_session(&current);
            crate::logger::log_sync("session: đã gia hạn zpw_sek bằng refresh token");
            true
        }
        crate::login::RenewOutcome::Rejected(code) => {
            // 266 = refresh token expired: Zalo PC drops it; keep the session itself.
            current.refresh_token = candidate.refresh_token.clone();
            persist_active_session(&current);
            crate::logger::log_sync(&format!("session: máy chủ từ chối gia hạn (mã {code})"));
            false
        }
        crate::login::RenewOutcome::Failed(error) => {
            crate::logger::log_sync(&format!("session: gia hạn lỗi, thử lại sau: {error}"));
            false
        }
        crate::login::RenewOutcome::NoToken => false,
    }
}

async fn mark_gui_session_expired(
    session: &tokio::sync::Mutex<Session>,
    observed: &Session,
    gui_tx: &GuiTx,
    reason: &str,
) {
    // Last chance before signing out: a refresh token may still buy a new `zpw_sek`.
    if renew_active_session(session, true).await {
        let renewed = session.lock().await.clone();
        if renewed.session_status().await.is_valid() {
            return;
        }
    }
    let mut current = session.lock().await;
    if !same_worker_session(&current, observed)
        || QR_LOGIN_ACTIVE.load(std::sync::atomic::Ordering::SeqCst)
    {
        return;
    }
    current.mark_expired();
    if let Err(error) = current.save_to_file("session.json").and_then(|()| {
        crate::account_manager::refresh_session_snapshot(&crate::account_manager::active_uin())
            .map(|_| ())
    }) {
        crate::logger::log_error("gui::session_save", &error.to_string());
    }
    crate::account_manager::set_active_uin("");
    current.logout();
    let _ = gui_tx.send(GuiEvent::SessionExpired(reason.into()));
}

/// `SavedSessionFailed` text for a session Zalo has revoked; the GUI answers it by
/// requesting a QR right away instead of leaving the user on a dead button.
pub(super) const SAVED_SESSION_EXPIRED: &str =
    "Phiên đăng nhập đã hết hạn trên Zalo. Quét mã QR để đăng nhập lại.";

async fn restore_saved_session(
    mut candidate: Session,
    target_uin: &str,
) -> Result<Session, String> {
    use crate::session::SessionStatus;
    if !crate::account_manager::is_safe_uin(target_uin) {
        return Err("Tài khoản đã lưu không hợp lệ.".into());
    }
    candidate.logout();
    let path = crate::account_manager::session_snapshot_path(target_uin);
    candidate.load_from_file(&path.to_string_lossy())
        .map_err(|_| "Không đọc được phiên của tài khoản đã lưu.".to_owned())?;
    if candidate.login.as_ref().map(|login| login.uin.as_str()) != Some(target_uin) {
        return Err("Phiên đã lưu không khớp với tài khoản được chọn.".into());
    }
    if crate::login::renew_due(&candidate, crate::login::unix_now()) {
        let outcome = crate::login::renew_session(&mut candidate).await;
        crate::logger::log_sync(&format!("session: gia hạn khi mở tài khoản đã lưu: {outcome:?}"));
        if outcome == crate::login::RenewOutcome::Renewed {
            let _ = candidate.save_to_file(&path.to_string_lossy());
        }
    }
    let status = tokio::time::timeout(Duration::from_secs(8), candidate.session_status())
        .await
        .unwrap_or(SessionStatus::Unreachable);
    match status {
        SessionStatus::Valid => candidate.clear_expired(),
        SessionStatus::Expired => {
            return Err(SAVED_SESSION_EXPIRED.into());
        }
        SessionStatus::Unreachable => {
            return Err("Chưa kết nối được với Zalo để kiểm tra phiên đã lưu. Hãy thử lại.".into());
        }
    }
    Ok(candidate)
}

/// Download, decrypt, and import a single Sync V2 message batch (`batchType == 1`) of
/// session `sync_id`, releasing `inflight` when done.
async fn process_sync_v2_msg_batch(
    s: &Session,
    uin: &str,
    sync_id: &str,
    url: &str,
    is_last: bool,
    gui_tx: &GuiTx,
    ctx: &egui::Context,
    inflight: Option<crate::history_sync::SyncV2InflightGuard>,
) {
    let short: String = sync_id.chars().take(8).collect();
    crate::logger::log_sync(&format!("batch msg về: sync={short} last={is_last}"));
    match crate::history_sync::import_sync_v2_messages_inner(s, url, sync_id, is_last).await {
        Ok(count) => {
            let total = crate::history_sync::add_sync_v2_imported_count(count);
            crate::logger::log_sync(&format!(
                "msg OK: sync={short} count={count} total={total} last={is_last}"
            ));
            if is_last {
                crate::history_sync::set_v2_session_phase(
                    sync_id,
                    crate::history_sync::V2Phase::Done,
                );
            } else {
                crate::history_sync::touch_v2_session(sync_id);
            }
            drop(inflight);
            let note = format!("📥 Đã nhập {total} tin nhắn từ điện thoại…");
            crate::history_sync::set_last_mobile_sync_status(Some(note.clone()));
            if session_matches_active(s) {
                let _ = gui_tx.send(GuiEvent::StatusUpdate(note));
                // Nạp lại danh sách chat (JSON vài MB) theo nhịp của bước ghi đệm, không mỗi gói.
                if is_last || count > 0 && crate::history_sync::sync_ui_refresh_due() {
                    let updated = crate::chat::load_threads_cache_for(uin);
                    let _ = gui_tx.send(GuiEvent::ThreadsUpdated(updated));
                }
            }
        }
        Err(e) => {
            drop(inflight);
            crate::logger::log_sync(&format!("msg FAIL: sync={short} last={is_last} err={e}"));
            if is_last {
                if crate::history_sync::v2_session_imported(sync_id) > 0 {
                    crate::history_sync::set_v2_session_phase(
                        sync_id,
                        crate::history_sync::V2Phase::Done,
                    );
                } else {
                    crate::history_sync::fail_v2_session(sync_id, -2);
                }
            } else {
                crate::history_sync::touch_v2_session(sync_id);
            }
        }
    }
    ctx.request_repaint();
}

/// Xử lý tuần tự các control event đồng bộ điện thoại (từ WebSocket hoặc `lp_ctl`).
/// Mỗi event Sync V2 được chuyển về đúng phiên (`syncId`) của nó; event của phiên ZepLao
/// không mở thì bỏ qua (không gửi lệnh đóng). Metadata (`batchType 2`) xử lý trước gói tin
/// nhắn (`batchType 1`); gói tới trước metadata được xếp hàng.
pub(super) async fn handle_mobile_sync_controls(
    mut events: Vec<crate::chat::MobileSyncControlEvent>,
    s: Session,
    gui_tx: GuiTx,
    ctx: egui::Context,
    trigger_sync_on_login: bool,
) {
    use crate::chat::MobileSyncControlEvent as Ev;
    use crate::history_sync::{self as hs, V2Kind, V2Phase};

    if events.is_empty() || !session_matches_active(&s) {
        return;
    }
    let uin = s
        .login
        .as_ref()
        .map(|l| l.uin.as_str())
        .unwrap_or_default()
        .to_string();
    events.sort_by_key(|ev| match ev {
        Ev::SyncV2Batch { batch_type: 2, .. } => 0u8,
        Ev::SyncV2Batch { batch_type: 1, .. } => 2u8,
        _ => 1u8,
    });
    let status = |note: String| {
        hs::set_last_mobile_sync_status(Some(note.clone()));
        let _ = gui_tx.send(GuiEvent::StatusUpdate(note));
        ctx.request_repaint();
    };

    for sync_ev in events {
        if !session_matches_active(&s) {
            return;
        }
        let v2_id = match &sync_ev {
            Ev::UserConfirmed { sync_id }
            | Ev::UserRejected { sync_id }
            | Ev::MobileBusyRestoring { sync_id } => sync_id.clone(),
            Ev::WaitingConfirmOnPhone { sync_id }
            | Ev::SyncV2EmptyDone { sync_id }
            | Ev::SyncV2MobileIdle { sync_id }
            | Ev::SyncV2MobileActive { sync_id }
            | Ev::SyncV2Batch { sync_id, .. }
            | Ev::SyncV2Error { sync_id, .. } => Some(sync_id.clone()),
            _ => None,
        };
        if let Some(id) = v2_id.as_deref() {
            if !hs::is_v2_session_open(id) {
                crate::logger::log_sync(&format!(
                    "V2 event bỏ qua (không phải phiên ZepLao đang mở): sync={}",
                    id.chars().take(8).collect::<String>()
                ));
                continue;
            }
        }
        match sync_ev {
            Ev::TransferAfterLogin { temp_key } => {
                hs::set_latest_mobile_temp_key(&temp_key);
                if trigger_sync_on_login {
                    let known = crate::chat::load_threads_cache_for(&uin);
                    if let Some(wtx) = WORKER_TX.get() {
                        let _ = wtx.send(WorkerCmd::SyncPhoneMessages {
                            threads: known,
                            send_phone_prompt: false,
                        });
                    }
                }
            }
            Ev::WaitingConfirmOnPhone { sync_id } => {
                hs::set_v2_session_phase(&sync_id, V2Phase::WaitingConfirm);
                status("📲 Đang chờ bạn bấm 'Đồng bộ' trên màn hình Zalo điện thoại…".into());
            }
            Ev::MobileBusyRestoring { sync_id } => {
                if let Some(id) = sync_id.as_deref() {
                    hs::touch_v2_session(id);
                }
                status(if trigger_sync_on_login {
                    "⚠️ Điện thoại đang bận sao lưu/khôi phục phiên trước — hãy mở Zalo trên điện thoại xác nhận hoặc thử lại sau ít phút".into()
                } else {
                    "⏳ Điện thoại đang nén và chuẩn bị dữ liệu tin nhắn…".into()
                });
            }
            Ev::UserConfirmed { sync_id } => {
                if let Some(id) = sync_id.as_deref() {
                    hs::set_v2_session_phase(id, V2Phase::Confirmed);
                }
                status("📲 Điện thoại đã xác nhận đồng bộ — đang nén và đóng gói tin nhắn…".into());
            }
            Ev::UserRejected { sync_id } => {
                if let Some(id) = sync_id.as_deref() {
                    hs::set_v2_session_phase(id, V2Phase::Rejected);
                }
                status("⚠️ Bạn đã từ chối yêu cầu đồng bộ tin nhắn trên điện thoại".into());
            }
            Ev::BackupReady {
                url,
                file_name,
                encrypted_key,
                ..
            } => {
                if !hs::mark_backup_url_seen(&url) {
                    crate::logger::log_sync(&format!("bỏ qua BackupReady trùng: {file_name}"));
                    continue;
                }
                status(format!("📥 Đang tải và giải mã gói đồng bộ tin nhắn ({file_name})…"));
                match hs::import_mobile_backup_container(&s, &url, &encrypted_key).await {
                    Ok(count) => {
                        crate::logger::log_sync(&format!("BackupReady import OK: {count} tin ({file_name})"));
                        let total = hs::add_sync_v2_imported_count(count);
                        let note = format!("🎉 Đã giải mã & đồng bộ thành công {total} tin nhắn từ điện thoại vào ứng dụng!");
                        hs::set_last_mobile_sync_status(Some(note.clone()));
                        if session_matches_active(&s) {
                            let _ = gui_tx.send(GuiEvent::StatusUpdate(note));
                            let updated = crate::chat::load_threads_cache_for(&uin);
                            let _ = gui_tx.send(GuiEvent::ThreadsUpdated(updated));
                        }
                    }
                    Err(e) => {
                        let err_note = if e.chain().any(|c| c.downcast_ref::<reqwest::Error>().is_some()) {
                            crate::logger::log_sync("V1 backup import failed: download");
                            "Không tải được gói đồng bộ tin nhắn.".to_string()
                        } else {
                            crate::logger::log_sync("V1 backup import failed: decrypt, parse or persist");
                            "Lỗi mở hoặc lưu gói đồng bộ tin nhắn.".to_string()
                        };
                        hs::set_last_mobile_sync_status(Some(err_note.clone()));
                        if session_matches_active(&s) {
                            let _ = gui_tx.send(GuiEvent::StatusUpdate(err_note));
                        }
                    }
                }
                ctx.request_repaint();
            }
            Ev::SyncV2Batch {
                url,
                sync_id,
                batch_type,
                is_last,
            } => {
                let short: String = sync_id.chars().take(8).collect();
                if !hs::mark_sync_v2_batch_seen(&sync_id, batch_type, &url) {
                    // Gói đã nhận rồi. Nếu lần lặp này mang cờ `isLast` thì điện thoại báo phiên
                    // đã gửi xong: đánh dấu xong để không chờ treo tới hết giờ rồi tính là lỗi.
                    if is_last
                        && hs::v2_session_phase(&sync_id)
                            .is_some_and(|p| !p.is_final())
                    {
                        crate::logger::log_sync(&format!(
                            "batch trùng mang isLast → phiên xong: sync={short} type={batch_type}"
                        ));
                        hs::set_v2_session_phase(&sync_id, V2Phase::Done);
                    }
                    continue;
                }
                // Có gói về nghĩa là điện thoại đã xác nhận phiên.
                hs::set_v2_session_phase(&sync_id, V2Phase::Confirmed);
                if hs::v2_session_kind(&sync_id) == Some(V2Kind::Conversation) {
                    // Danh sách hội thoại: ZepLao đã có từ máy chủ nên không cần giải mã.
                    crate::logger::log_sync(&format!(
                        "batch hội thoại: sync={short} type={batch_type} last={is_last}"
                    ));
                    if is_last {
                        hs::set_v2_session_phase(&sync_id, V2Phase::Done);
                    }
                    continue;
                }
                if batch_type == 2 {
                    let _guard = hs::sync_v2_batch_lock().lock().await;
                    crate::logger::log_sync(&format!("batch meta về: sync={short}"));
                    match hs::import_sync_v2_meta(&s, &sync_id, &url).await {
                        Ok(meta) => {
                            crate::logger::log_sync(&format!(
                                "meta OK: sync={short} session={}",
                                meta.session_id
                            ));
                            let pending = hs::drain_pending_sync_v2_batches(&sync_id);
                            if !pending.is_empty() {
                                crate::logger::log_sync(&format!(
                                    "meta OK -> giải mã {} batch msg đã xếp hàng: sync={short}",
                                    pending.len()
                                ));
                            }
                            for (pending_url, pending_is_last) in pending {
                                let guard = hs::SyncV2InflightGuard::enter();
                                process_sync_v2_msg_batch(
                                    &s,
                                    &uin,
                                    &sync_id,
                                    &pending_url,
                                    pending_is_last,
                                    &gui_tx,
                                    &ctx,
                                    Some(guard),
                                )
                                .await;
                            }
                        }
                        Err(e) => {
                            crate::logger::log_sync(&format!("meta FAIL: sync={short} err={e}"));
                            hs::fail_v2_session(&sync_id, -3);
                        }
                    }
                    ctx.request_repaint();
                } else if batch_type == 1 {
                    let inflight = hs::SyncV2InflightGuard::enter();
                    let _guard = hs::sync_v2_batch_lock().lock().await;
                    if !hs::has_sync_v2_session(&sync_id) {
                        let queued = hs::enqueue_pending_sync_v2_batch(&sync_id, &url, is_last);
                        crate::logger::log_sync(&format!(
                            "batch msg xếp hàng chờ meta: sync={short} queued={queued} last={is_last}"
                        ));
                        drop(inflight);
                        continue;
                    }
                    process_sync_v2_msg_batch(
                        &s,
                        &uin,
                        &sync_id,
                        &url,
                        is_last,
                        &gui_tx,
                        &ctx,
                        Some(inflight),
                    )
                    .await;
                } else {
                    crate::logger::log_sync(&format!(
                        "batch unknown type: sync={short} type={batch_type} last={is_last}"
                    ));
                }
            }
            Ev::SyncV2EmptyDone { sync_id } => {
                crate::logger::log_sync(&format!(
                    "sync v2 phiên rỗng xong (isLast=1, không có gói): sync={}",
                    sync_id.chars().take(8).collect::<String>()
                ));
                hs::set_v2_session_phase(&sync_id, V2Phase::Done);
            }
            Ev::SyncV2MobileActive { sync_id } => {
                hs::touch_v2_session(&sync_id);
            }
            Ev::SyncV2MobileIdle { sync_id } => {
                hs::touch_v2_session(&sync_id);
                let woke = crate::socket::send_mobile_wakeup(&sync_id);
                crate::logger::log_sync(&format!(
                    "phone idle (status=2): sync={} wakeup_592={woke}",
                    sync_id.chars().take(8).collect::<String>()
                ));
                status("📱 Zalo trên điện thoại đang chạy nền — hãy mở Zalo trên điện thoại để tiếp tục gửi tin nhắn…".into());
            }
            Ev::SyncV1Status {
                pc_name,
                public_key,
                status: v1_status,
            } => {
                use crate::chat::MobileSyncV1Status;

                let requested =
                    hs::PHONE_SYNC_V1_REQUESTED.load(std::sync::atomic::Ordering::Acquire);
                let pc_matches = pc_name == s.computer_name;
                let key_matches = hs::get_sync_public_key().as_deref() == Some(public_key.as_str());
                crate::logger::log_sync(&format!(
                    "V1 phone status: {v1_status:?}, requested={requested}, pc_matches={pc_matches}, key_matches={key_matches}"
                ));
                if !(requested && pc_matches && key_matches) {
                    continue;
                }
                if let MobileSyncV1Status::Failed(code) = v1_status {
                    status(if code == 102 {
                        "⏳ Zalo trên điện thoại báo mã 102. Đang chờ gói đồng bộ có thể đến muộn…"
                            .to_string()
                    } else {
                        format!("Lỗi đồng bộ từ Zalo trên điện thoại (mã {code}).")
                    });
                }
            }
            Ev::SyncV2Error {
                sync_id,
                err,
                message,
                is_last,
            } => {
                let short: String = sync_id.chars().take(8).collect();
                crate::logger::log_sync(&format!(
                    "sync v2 error: sync={short} err={err} last={is_last} msg={message}"
                ));
                if is_last {
                    if hs::v2_session_imported(&sync_id) > 0 {
                        hs::set_v2_session_phase(&sync_id, V2Phase::Done);
                    } else {
                        hs::fail_v2_session(&sync_id, err);
                    }
                } else {
                    // Lỗi cục bộ 1 hội thoại (vd. OA `errorCode: 502`): phiên vẫn tiếp tục.
                    hs::touch_v2_session(&sync_id);
                }
            }
        }
    }
}

pub enum WorkerCmd {
    /// Read OS authorization without prompting.
    ReadNotificationAuthorization {
        request_id: u64,
    },
    /// Request OS authorization following an explicit Settings click.
    RequestNotificationAuthorization {
        request_id: u64,
    },
    RequestQr,
    RequestQrForNewAccount,
    LoginPassword {
        phone: String,
        pass: String,
    },
    RefreshThreads,
    RefreshThreadsManual,
    PollMessages {
        known_threads: Vec<(String, String, bool)>,
    },
    LoadGroupHistory {
        group_id: String,
        is_group: bool,
        /// Messages the GUI already holds. SQLite is read `have + 300` deep, so each
        /// "Tải thêm" reaches further back instead of re-reading the same newest 500.
        have: usize,
    },
    /// Page group / Cloud history back from the server into SQLite: (id, name, is_group).
    SyncHistory {
        threads: Vec<(String, String, bool)>,
    },
    SendMessage {
        mentions: Vec<crate::chat::OutgoingMention>,
        to_id: String,
        text: String,
        is_group: bool,
    },
    SendQuote {
        mentions: Vec<crate::chat::OutgoingMention>,
        to_id: String,
        text: String,
        quoted: ChatMessage,
        is_group: bool,
    },
    Forward {
        target_id: String,
        target_is_group: bool,
        msg: ChatMessage,
        target_name: String,
    },
    React {
        to_id: String,
        is_group: bool,
        msg: ChatMessage,
        reaction: String,
    },
    DeleteForMe {
        to_id: String,
        is_group: bool,
        msg: ChatMessage,
    },
    RecallMessage {
        to_id: String,
        is_group: bool,
        msg: ChatMessage,
    },
    /// Sửa tin (WaveA3): recall tin cũ rồi gửi tin mới; worker báo
    /// `GuiEvent::MessageEdited` để GUI gắn cờ + lưu bản cũ.
    EditMessageCommit {
        mentions: Vec<crate::chat::OutgoingMention>,
        to_id: String,
        is_group: bool,
        old_msg: ChatMessage,
        new_text: String,
    },
    SendSticker {
        to_id: String,
        sticker_id: u64,
        cate_id: u64,
        sticker_type: u32,
        is_group: bool,
    },
    /// Open a native picker and queue the chosen files in the composer.
    PickAttachments {
        mode: super::attachments::PickMode,
    },
    /// Decode previews for already-known paths (clipboard file list, drag-and-drop).
    PrepareAttachments {
        paths: Vec<std::path::PathBuf>,
    },
    /// Upload and send queued files one after another. Still photos are moved together to
    /// the first photo's position (see `attachments::album_send_order`) so they form one
    /// album; everything else keeps its order. `caption` goes on the first photo, or, when
    /// the queue has no photo, is sent as a text message after the files.
    SendAttachments {
        to_id: String,
        is_group: bool,
        paths: Vec<std::path::PathBuf>,
        caption: String,
        original_hd: bool,
    },
    TriggerScreenshot,
    SendVoice {
        to_id: String,
        is_group: bool,
        voice_path: std::path::PathBuf,
        voice_dir: Option<std::path::PathBuf>,
        mime: String,
        duration_secs: u64,
    },
    SendTyping {
        thread_id: String,
        is_group: bool,
    },
    FetchStickerImage {
        key: String,
        url: String,
    },
    OaQuickReply {
        uin: String,
        thread_id: String,
        is_group: bool,
        message: crate::chat::ChatMessage,
        action: crate::chat::OaQuickReply,
    },
    FetchZInstantCard {
        msg_id: String,
        url: String,
        base_card: crate::chat::OaRichCard,
    },
    FetchStickerStore,
    FetchStickerPack {
        cate_id: u64,
        name: String,
    },
    SearchStickers {
        keyword: String,
    },
    SuggestComposerStickers {
        keyword: String,
    },
    ParseLinkPreview {
        url: String,
    },
    TranslateMessage {
        thread_id: String,
        msg_id: String,
        text: String,
        target_lang: String,
        /// Nguồn do user chọn ("auto" = heuristic), đi kèm để worker báo đúng.
        source_lang: String,
        /// Generation do GUI cấp, tăng mỗi lần bấm Dịch trên cùng tin.
        generation: u64,
    },
    CardPhone { uin: String, phone: String },
    LookupPhone {
        phone: String,
    },
    StartCall {
        partner_id: String,
        partner_name: String,
        partner_avatar: Option<String>,
        is_video: bool,
        is_group: bool,
    },
    AnswerCall {
        accept: bool,
        cam_start_off: bool,
    },
    SetCallMediaState {
        is_on_mic: bool,
        is_on_cam: bool,
    },
    InviteGroupCallMembers {
        user_ids: Vec<String>,
    },
    EndCall,
    AddFriend {
        user_id: String,
        user_name: String,
        message: String,
    },
    CheckFriendStatus {
        user_id: String,
    },
    LoadBlockedContacts {
        uin: String,
        request_id: u64,
    },
    ChangeRelationship {
        uin: String,
        request_id: u64,
        contact: crate::chat::BlockedContact,
        action: crate::chat::RelationshipAction,
    },
    AcceptFriend {
        user_id: String,
        user_name: String,
    },
    RejectFriend {
        user_id: String,
        user_name: String,
    },
    UndoFriend {
        user_id: String,
        user_name: String,
    },
    PersistThreads {
        uin: String,
        threads: Vec<Thread>,
    },
    CheckForUpdates {
        silent: bool,
    },
    DownloadAndApplyUpdate {
        download_url: String,
        asset_name: String,
        target_version: String,
        expected_sha256: Option<String>,
    },
    Logout,
    /// Clear active credentials, `app_lock.json`, and all multi-account session snapshots,
    /// then sign out without preserving credentials (`Forgot passcode` flow).
    ForgetLockAndSignOutAll,
    /// Delete local message data (`zalo_history.db` + `threads_cache.json`) without
    /// touching credentials. Separate from [`WorkerCmd::Logout`] by design (#21).
    WipeLocalData,
    PinThread {
        thread_id: String,
        is_group: bool,
        pin: bool,
    },
    /// Reload pinned board items for one conversation (server is the source of truth).
    RefreshBoardPins {
        thread_id: String,
        is_group: bool,
    },
    /// Fetch one group poll (`/api/poll/detail`); answered by `GuiEvent::PollDetailLoaded`.
    FetchPoll {
        poll_id: String,
    },
    /// Submit the full new selection for a poll, then re-read it. Answered by
    /// `GuiEvent::PollVoted`, followed by `GuiEvent::PollDetailLoaded` when the vote succeeded.
    VotePoll {
        poll_id: String,
        option_ids: Vec<i64>,
    },
    /// Pin/unpin a single chat message through the group-board API (#119 follow-up).
    PinMessage {
        thread_id: String,
        is_group: bool,
        msg: crate::chat::ChatMessage,
        pin: bool,
        /// Board topic id, required to unpin a previously pinned message.
        topic_id: String,
    },
    MarkThreadUnread {
        thread_id: String,
        is_group: bool,
        unread: bool,
    },
    MuteThread {
        thread_id: String,
        is_group: bool,
        duration_sec: i64,
        mute: bool,
    },
    HideThread {
        thread_id: String,
        is_group: bool,
        hide: bool,
    },
    /// Bật/tắt tin nhắn tự xoá local-only (`duration_sec <= 0` = tắt).
    SetThreadVanish {
        thread_id: String,
        duration_sec: i64,
    },
    DeleteThread {
        thread_id: String,
        is_group: bool,
        last_cli_msg_id: String,
    },
    /// Rời nhóm Zalo (endpoint `/api/group/leave`, cmd 11189)
    LeaveGroup {
        group_id: String,
        silent: bool,
    },
    FetchSocialProfile {
        target_uid: String,
    },
    FetchGroupPostingRestriction {
        account_id: String,
        group_id: String,
        requested_at: std::time::Instant,
    },
    FetchGroupMembers {
        group_id: String,
    },
    FetchMySocialAvatars {
        page: u32,
        count: u32,
    },
    FetchTimelineFeed {
        friend_uids: Vec<String>,
    },
    SyncPhoneMessages {
        threads: Vec<Thread>,
        send_phone_prompt: bool,
    },
    SetProxy {
        proxy_url: String,
    },
    PlayVoice {
        url: String,
        cancelled: tokio::sync::oneshot::Receiver<()>,
        updates: std::sync::mpsc::Sender<Result<super::VoiceStatus, String>>,
    },
    DownloadFile {
        open_after: bool,
        url: String,
        file_name: String,
        download_dir: String,
    },
    /// Save media to the same destination as file attachments.
    SaveMedia {
        download_dir: String,
        url: String,
        /// Display name or title; used as the file name when it looks like one.
        file_name: String,
    },
    /// Tải bytes tài liệu (giới hạn 10MB) + trích text xem trước trong app.
    FetchDocPreview {
        msg_id: String,
        url: String,
        file_name: String,
    },
    FetchVideoThumbnail {
        key: String,
        url: String,
    },
    DownloadVideoForPlay {
        url: String,
        uin: String,
        thumb_key: String,
    },
    SendSeen {
        thread_id: String,
        is_group: bool,
        last_msg_id: String,
    },
    SwitchAccount {
        target_uin: String,
    },
}

pub(super) static WORKER_TX: std::sync::OnceLock<tokio::sync::mpsc::UnboundedSender<WorkerCmd>> =
    std::sync::OnceLock::new();

static QR_LOGIN_ACTIVE: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Cached idle auto-lock timeout in seconds (`0` suppresses non-wake watchdog repaints).
static IDLE_LOCK_TIMEOUT_SECS: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

/// Update the worker watchdog's cached idle auto-lock timeout (`0` disables idle ticks).
pub(super) fn set_idle_lock_timeout_secs(secs: u64) {
    IDLE_LOCK_TIMEOUT_SECS.store(secs, std::sync::atomic::Ordering::Relaxed);
}

/// Monotonic generation counter bumped whenever poll cursors are reset or a new login starts.
static POLL_RESET_EPOCH: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

/// Increment and return the current poll-cursor reset generation.
fn bump_poll_reset_epoch() -> u64 {
    POLL_RESET_EPOCH
        .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
        .wrapping_add(1)
}

/// Return the current poll-cursor reset generation.
fn current_poll_reset_epoch() -> u64 {
    POLL_RESET_EPOCH.load(std::sync::atomic::Ordering::SeqCst)
}

static QR_COOLDOWN_UNTIL: std::sync::OnceLock<std::sync::Mutex<Option<std::time::Instant>>> =
    std::sync::OnceLock::new();

pub(super) fn qr_cooldown_remaining_secs() -> Option<u64> {
    let lock = QR_COOLDOWN_UNTIL.get_or_init(|| std::sync::Mutex::new(None));
    let mut guard = lock.lock().ok()?;
    let until = (*guard)?;
    let now = std::time::Instant::now();
    if until > now {
        Some((until - now).as_millis().div_ceil(1000) as u64)
    } else {
        *guard = None;
        None
    }
}

fn set_qr_cooldown(secs: u64) {
    let lock = QR_COOLDOWN_UNTIL.get_or_init(|| std::sync::Mutex::new(None));
    if let Ok(mut guard) = lock.lock() {
        *guard = Some(std::time::Instant::now() + std::time::Duration::from_secs(secs.max(1)));
    }
}

fn build_qr_color_image(q: &crate::qr::QrLogin) -> Option<egui::ColorImage> {
    if let Some(payload) = q.payload() {
        if let Ok(code) = qrcode::QrCode::new(payload.as_bytes()) {
            let w = code.width();
            // Ô trắng bo góc bên GUI đã có ~12px lề; ảnh chỉ cần thêm 1 module
            // (tổng ~3 module) là điện thoại vẫn quét tốt mà không thừa viền trắng.
            let quiet_zone = 1;
            let total_w = w + quiet_zone * 2;
            let mut pixels = Vec::with_capacity(total_w * total_w * 4);
            for y in 0..total_w {
                for x in 0..total_w {
                    let in_qr = x >= quiet_zone
                        && x < quiet_zone + w
                        && y >= quiet_zone
                        && y < quiet_zone + w;
                    let dark = in_qr
                        && (code[(x - quiet_zone, y - quiet_zone)] == qrcode::Color::Dark);
                    let c = if dark {
                        [15, 23, 42, 255]
                    } else {
                        [255, 255, 255, 255]
                    };
                    pixels.extend_from_slice(&c);
                }
            }
            return Some(egui::ColorImage::from_rgba_unmultiplied(
                [total_w, total_w],
                &pixels,
            ));
        }
    }
    if let Some(b64_raw) = q.base64_png.as_deref() {
        use base64::{engine::general_purpose::STANDARD as B64, Engine};
        let b64 = b64_raw
            .trim()
            .strip_prefix("data:image/png;base64,")
            .unwrap_or(b64_raw.trim());
        if let Ok(bytes) = B64.decode(b64) {
            if let Ok(dyn_img) = image::load_from_memory(&bytes) {
                let rgba = dyn_img.to_rgba8();
                let size = [rgba.width() as usize, rgba.height() as usize];
                return Some(egui::ColorImage::from_rgba_unmultiplied(size, rgba.as_raw()));
            }
        }
    }
    None
}

pub(super) fn extract_msg_id(resp: &serde_json::Value) -> String {
    resp.get("data")
        .and_then(|d| d.get("msgId"))
        .and_then(|v| match v {
            serde_json::Value::String(s) => Some(s.clone()),
            serde_json::Value::Number(n) => Some(n.to_string()),
            _ => None,
        })
        .unwrap_or_default()
}

pub(super) fn resp_error_code(resp: &serde_json::Value) -> Option<i64> {
    resp.get("error_code")
        .and_then(|v| {
            v.as_i64()
                .or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
        })
        .filter(|c| *c != 0)
}

/// Fetch `/api/social/profile/getmute`, merge into `threads`, and emit `MuteSnapshotSynced`
/// only when `getmute` succeeds (`error_code == 0`) for the currently active account.
pub(super) async fn sync_mute_snapshot_for_session(
    s: &Session,
    threads: &mut [crate::chat::Thread],
    gui_tx: &GuiTx,
) {
    if let Ok(mute_resp) = crate::chat::get_mute_conversations(s).await {
        if resp_error_code(&mute_resp).is_none() {
            crate::unread::merge_mute_metadata(threads, &mute_resp);
            if session_matches_active(s) {
                if let Some(mute_map) = crate::unread::extract_mute_map(
                    &mute_resp,
                    crate::login::unix_now() as i64,
                ) {
                    let _ = gui_tx.send(GuiEvent::MuteSnapshotSynced(mute_map));
                }
            }
        }
    }
}

/// Immediately decode any disk-cached sticker thumbnails (`<media cache>/stk_{cid}_{sid}.png`)
/// and push `GuiEvent::StickerImageReady` *before* sending sticker list metadata, returning any
/// missing `(key, url, cache_path)` entries for concurrent network prefetching.
pub(super) fn preload_disk_sticker_thumbnails(
    items: &[crate::chat::StickerItem],
    gui_tx: &GuiTx,
    limit: usize,
) -> Vec<(String, String, std::path::PathBuf)> {
    let cache_dir = crate::account_manager::ensure_media_cache_dir();

    let mut missing = Vec::new();
    for item in items.iter().take(limit) {
        let key = format!("stk_{}_{}", item.cate_id, item.sticker_id);
        let cache_path = cache_dir.join(format!("{key}.png"));
        if let Ok(disk_bytes) = std::fs::read(&cache_path) {
            if let Ok(dyn_img) = image::load_from_memory(&disk_bytes) {
                let rgba = dyn_img.to_rgba8();
                let size = [rgba.width() as usize, rgba.height() as usize];
                let pixels = rgba.as_flat_samples();
                let color_img = egui::ColorImage::from_rgba_unmultiplied(size, pixels.as_slice());
                let _ = gui_tx.send(GuiEvent::StickerImageReady {
                    key,
                    image: color_img,
                });
                continue;
            } else {
                let _ = std::fs::remove_file(&cache_path);
            }
        }
        let url = if item.cate_id == 0 && (1..=30).contains(&item.sticker_id) {
            format!(
                "https://stc-chat.zdn.vn/images/stickers/default/thumb/{}.png",
                item.sticker_id
            )
        } else {
            format!(
                "https://api.zaloapp.com/api/emoticon/sticker/webpc?eid={}&size=130",
                item.sticker_id
            )
        };
        missing.push((key, url, cache_path));
    }
    missing
}

/// Concurrently download, cache, and decode missing sticker thumbnails so the popover and search
/// grid render smoothly without waiting for frame-by-frame lazy requests.
async fn prefetch_missing_sticker_thumbnails(
    http: &reqwest::Client,
    missing: Vec<(String, String, std::path::PathBuf)>,
    gui_tx: &GuiTx,
    egui_ctx: &egui::Context,
) {
    if missing.is_empty() {
        return;
    }
    let futs = missing.into_iter().map(|(key, url, cache_path)| {
        let client = http.clone();
        let tx = gui_tx.clone();
        let ctx = egui_ctx.clone();
        async move {
            if let Ok(resp) = client.get(&url).send().await {
                if resp.status().is_success() {
                    if let Ok(b) = resp.bytes().await {
                        let vec = b.to_vec();
                        if let Ok(dyn_img) = image::load_from_memory(&vec) {
                            let _ = std::fs::write(&cache_path, &vec);
                            let rgba = dyn_img.to_rgba8();
                            let size = [rgba.width() as usize, rgba.height() as usize];
                            let pixels = rgba.as_flat_samples();
                            let color_img =
                                egui::ColorImage::from_rgba_unmultiplied(size, pixels.as_slice());
                            let _ = tx.send(GuiEvent::StickerImageReady {
                                key,
                                image: color_img,
                            });
                            ctx.request_repaint();
                        }
                    }
                }
            }
        }
    });
    futures_util::future::join_all(futs).await;
}

/// Abort any in-flight QR or password login background task.
async fn abort_pending_login_tasks(
    current_qr_task: &mut Option<tokio::task::JoinHandle<()>>,
    current_password_task: &mut Option<tokio::task::JoinHandle<()>>,
) {
    if let Some(task) = current_qr_task.take() {
        task.abort();
        let _ = task.await;
    }
    if let Some(task) = current_password_task.take() {
        task.abort();
        let _ = task.await;
    }
    QR_LOGIN_ACTIVE.store(false, std::sync::atomic::Ordering::SeqCst);
}

/// Clear in-memory thread caches, history sync state, and legacy root caches under `data_dir`.
fn clear_thread_and_legacy_caches_in(data_dir: &std::path::Path) {
    if let Ok(mut kt) = KNOWN_THREADS.lock() {
        kt.clear();
    }
    crate::history_sync::reset_for_account_switch();
    crate::account_manager::remove_legacy_shared_caches_in(data_dir);
}

/// Clear in-memory thread caches, history sync state, legacy root caches, and poll cursors.
///
/// The poll cursors are cleared without waiting: a long poll or history load of the
/// previous account can hold those mutexes for minutes, and waiting here stalls the
/// worker command loop (the next `RequestQr` then takes minutes to show a QR).
async fn reset_poll_and_thread_caches(
    poll_state: &std::sync::Arc<tokio::sync::Mutex<crate::chat::PollState>>,
    ctrl_poll_state: &std::sync::Arc<tokio::sync::Mutex<crate::call::CtrlPollState>>,
) {
    clear_thread_and_legacy_caches_in(std::path::Path::new("."));
    let reset_epoch = bump_poll_reset_epoch();
    let poll_cleared = if let Ok(mut ps) = poll_state.try_lock() {
        *ps = crate::chat::PollState::default();
        true
    } else {
        false
    };
    let ctrl_cleared = if let Ok(mut cps) = ctrl_poll_state.try_lock() {
        *cps = crate::call::CtrlPollState::default();
        true
    } else {
        false
    };
    if !poll_cleared || !ctrl_cleared {
        let poll_clone = std::sync::Arc::clone(poll_state);
        let ctrl_clone = std::sync::Arc::clone(ctrl_poll_state);
        tokio::spawn(async move {
            if !poll_cleared {
                let mut ps = poll_clone.lock().await;
                if current_poll_reset_epoch() == reset_epoch {
                    *ps = crate::chat::PollState::default();
                }
            }
            if !ctrl_cleared {
                let mut cps = ctrl_clone.lock().await;
                if current_poll_reset_epoch() == reset_epoch {
                    *cps = crate::call::CtrlPollState::default();
                }
            }
        });
    }
}

/// Reset worker session state, cached thread lists, legacy root caches, and poll cursors.
/// Clear call session, caches, active identity, memory session, and disk credentials under
/// `data_dir`, then emit `GuiEvent::ForgotLockSignedOut` immediately without waiting on
/// 35-second HTTP long-poll mutexes.
#[allow(clippy::too_many_arguments)]
async fn forget_lock_and_sign_out_all_in(
    data_dir: &std::path::Path,
    current_qr_task: &mut Option<tokio::task::JoinHandle<()>>,
    current_password_task: &mut Option<tokio::task::JoinHandle<()>>,
    call_bridge: &crate::call::CallBridge,
    session: &tokio::sync::Mutex<Session>,
    poll_state: &std::sync::Arc<tokio::sync::Mutex<crate::chat::PollState>>,
    ctrl_poll_state: &std::sync::Arc<tokio::sync::Mutex<crate::call::CtrlPollState>>,
    gui_tx: &GuiTx,
    egui_ctx: &egui::Context,
) {
    abort_pending_login_tasks(current_qr_task, current_password_task).await;
    clear_thread_and_legacy_caches_in(data_dir);
    call_bridge.end_call();
    crate::account_manager::set_active_uin("");
    {
        let mut s = session.lock().await;
        s.logout();
    }
    let _ = crate::account_manager::wipe_all_saved_session_credentials_in(data_dir);
    crate::background_accounts::request_reconcile();

    let reset_epoch = bump_poll_reset_epoch();
    let poll_cleared = if let Ok(mut ps) = poll_state.try_lock() {
        *ps = crate::chat::PollState::default();
        true
    } else {
        false
    };
    let ctrl_cleared = if let Ok(mut cps) = ctrl_poll_state.try_lock() {
        *cps = crate::call::CtrlPollState::default();
        true
    } else {
        false
    };
    if !poll_cleared || !ctrl_cleared {
        let poll_clone = std::sync::Arc::clone(poll_state);
        let ctrl_clone = std::sync::Arc::clone(ctrl_poll_state);
        tokio::spawn(async move {
            if !poll_cleared {
                let mut ps = poll_clone.lock().await;
                if current_poll_reset_epoch() == reset_epoch {
                    *ps = crate::chat::PollState::default();
                }
            }
            if !ctrl_cleared {
                let mut cps = ctrl_clone.lock().await;
                if current_poll_reset_epoch() == reset_epoch {
                    *cps = crate::call::CtrlPollState::default();
                }
            }
        });
    }

    let _ = gui_tx.send(GuiEvent::ForgotLockSignedOut);
    egui_ctx.request_repaint();
}

/// Clear active call, caches, identity, in-memory session, and disk credentials, then emit
/// `GuiEvent::ForgotLockSignedOut` without blocking behind long-poll mutexes.
#[allow(clippy::too_many_arguments)]
async fn forget_lock_and_sign_out_all(
    current_qr_task: &mut Option<tokio::task::JoinHandle<()>>,
    current_password_task: &mut Option<tokio::task::JoinHandle<()>>,
    call_bridge: &crate::call::CallBridge,
    session: &tokio::sync::Mutex<Session>,
    poll_state: &std::sync::Arc<tokio::sync::Mutex<crate::chat::PollState>>,
    ctrl_poll_state: &std::sync::Arc<tokio::sync::Mutex<crate::call::CtrlPollState>>,
    gui_tx: &GuiTx,
    egui_ctx: &egui::Context,
) {
    forget_lock_and_sign_out_all_in(
        std::path::Path::new("."),
        current_qr_task,
        current_password_task,
        call_bridge,
        session,
        poll_state,
        ctrl_poll_state,
        gui_tx,
        egui_ctx,
    )
    .await;
}

#[cfg(windows)]
pub enum SettingsRequest {
    Save(String),
    Flush,
}

#[cfg(windows)]
static SETTINGS_TX: std::sync::OnceLock<std::sync::mpsc::Sender<SettingsRequest>> =
    std::sync::OnceLock::new();

#[cfg(windows)]
pub fn save_app_settings_with(
    slot: &std::sync::OnceLock<std::sync::mpsc::Sender<SettingsRequest>>,
    json: String,
    fallback_path: &std::path::Path,
) {
    let mut unsent_json = Some(json);
    if let Some(tx) = slot.get() {
        if let Some(payload) = unsent_json.take() {
            match tx.send(SettingsRequest::Save(payload)) {
                Ok(()) => return,
                Err(std::sync::mpsc::SendError(SettingsRequest::Save(returned))) => {
                    unsent_json = Some(returned);
                }
                Err(_) => {}
            }
        }
    }
    if let Some(payload) = unsent_json {
        if let Err(err) = crate::data_dir::write_private_atomic(fallback_path, payload.as_bytes()) {
            crate::logger::log_error("gui::save_app_settings", &err.to_string());
        }
    }
}

/// Queue a complete settings snapshot for ordered persistence on Windows.
#[cfg(windows)]
pub(super) fn save_app_settings(json: String) {
    save_app_settings_with(&SETTINGS_TX, json, std::path::Path::new("app_settings.json"));
}

#[cfg(windows)]
pub fn flush_app_settings_with(
    slot: &std::sync::OnceLock<std::sync::mpsc::Sender<SettingsRequest>>,
) -> bool {
    slot.get()
        .is_some_and(|tx| tx.send(SettingsRequest::Flush).is_ok())
}

/// Request an acknowledgment after the settings writer drains its queued saves.
#[cfg(windows)]
pub(super) fn flush_app_settings() -> bool {
    flush_app_settings_with(&SETTINGS_TX)
}

#[cfg(windows)]
pub fn write_app_settings(
    requests: std::sync::mpsc::Receiver<SettingsRequest>,
    gui_tx: GuiTx,
    path: &std::path::Path,
) {
    for request in requests {
        match request {
            SettingsRequest::Save(json) => {
                if crate::data_dir::write_private_atomic(path, json.as_bytes()).is_err() {
                    crate::logger::log_error("gui::save_app_settings", "Could not persist settings");
                    let _ = gui_tx.send(GuiEvent::SettingsSaveFailed);
                }
            }
            SettingsRequest::Flush => {
                let _ = gui_tx.send(GuiEvent::SettingsFlushed);
                break;
            }
        }
    }
}

#[cfg(windows)]
pub fn start_settings_writer_with(
    slot: &std::sync::OnceLock<std::sync::mpsc::Sender<SettingsRequest>>,
    gui_tx: &GuiTx,
    path: std::path::PathBuf,
) {
    if slot.get().is_some() {
        return;
    }
    let (tx, rx) = std::sync::mpsc::channel();
    let writer_tx = gui_tx.clone();
    match std::thread::Builder::new()
        .name("zalo-settings".into())
        .spawn(move || write_app_settings(rx, writer_tx, &path))
    {
        Ok(_) => {
            let _ = slot.set(tx);
        }
        Err(err) => {
            crate::logger::log_error("gui::start_settings_writer", &err.to_string());
            let _ = gui_tx.send(GuiEvent::SettingsSaveFailed);
        }
    }
}

/// Start the Windows settings writer once at GUI startup; subsequent calls are no-ops.
#[cfg(windows)]
pub(super) fn start_settings_writer(gui_tx: &GuiTx) {
    start_settings_writer_with(
        &SETTINGS_TX,
        gui_tx,
        std::path::PathBuf::from("app_settings.json"),
    );
}

#[cfg(windows)]
pub(super) fn set_windows_autostart(enabled: bool) -> std::io::Result<()> {
    update_windows_autostart(enabled, false)
}

#[cfg(windows)]
pub(super) fn migrate_windows_autostart() -> std::io::Result<()> {
    update_windows_autostart(true, true)
}

#[cfg(windows)]
fn windows_autostart_entry(
    exe: &std::path::Path,
    data_dir: &std::path::Path,
    default_dir: Option<&std::path::Path>,
) -> (String, Vec<u16>) {
    use std::os::windows::ffi::OsStrExt;

    fn quote_path(command: &mut Vec<u16>, path: &std::path::Path) {
        let path: Vec<u16> = path.as_os_str().encode_wide().collect();
        command.push(u16::from(b'"'));
        command.extend_from_slice(&path);
        // CRT argument decoding treats backslashes before a quote as escapes.
        command.extend(path.iter().rev().take_while(|&&ch| ch == u16::from(b'\\')));
        command.push(u16::from(b'"'));
    }

    let mut command = Vec::new();
    quote_path(&mut command, exe);
    let path_key = |path: &std::path::Path| path.to_string_lossy().to_lowercase();
    let data_key = path_key(data_dir);
    let name = if default_dir.is_some_and(|path| path_key(path) == data_key) {
        "ZepLao".to_string()
    } else {
        command.extend(" --data-dir ".encode_utf16());
        quote_path(&mut command, data_dir);
        format!("ZepLao-{}", crate::crypto::md5_hex(&data_key))
    };
    command.push(0);
    (name, command)
}

#[cfg(windows)]
fn is_standard_autostart_directory(
    data_dir: &std::path::Path,
    default_dir: &std::path::Path,
) -> bool {
    let same_path = |a: &std::path::Path, b: &std::path::Path| {
        a.to_string_lossy().eq_ignore_ascii_case(&b.to_string_lossy())
    };
    same_path(data_dir, default_dir)
        || (data_dir.parent().is_some_and(|parent| same_path(parent, &default_dir.join("profiles")))
            && data_dir.file_name().and_then(|name| name.to_str()).is_some_and(|name| {
                name.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
            }))
}

#[cfg(all(test, windows))]
#[test]
fn windows_autostart_commands_keep_data_directories_separate() {
    use std::path::Path;

    let exe = Path::new(r"C:\Program Files\ZepLao\ZepLao.exe");
    let primary = Path::new(r"C:\Users\User\AppData\Local\ZepLao");
    let profile = primary.join(r"profiles\acc2");
    let (default_name, default_command) = windows_autostart_entry(exe, primary, Some(primary));
    let (profile_name, profile_command) = windows_autostart_entry(exe, &profile, Some(primary));
    assert_eq!(default_name, "ZepLao");
    assert_ne!(default_name, profile_name);
    assert!(is_standard_autostart_directory(primary, primary));
    assert!(is_standard_autostart_directory(&profile, primary));
    assert!(!is_standard_autostart_directory(Path::new(r"C:\Scratch"), primary));
    let as_command = |wide: &[u16]| String::from_utf16(&wide[..wide.len() - 1]).unwrap();
    assert_eq!(as_command(&default_command), format!("\"{}\"", exe.display()));
    assert_eq!(
        as_command(&profile_command),
        format!("\"{}\" --data-dir \"{}\"", exe.display(), profile.display())
    );
}

#[cfg(windows)]
fn update_windows_autostart(enabled: bool, only_if_missing: bool) -> std::io::Result<()> {
    use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
    use windows_sys::Win32::System::Registry::{
        RegCloseKey, RegOpenKeyExW, HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE,
    };

    let exe = std::env::current_exe()?;
    let data_dir = std::env::current_dir()?;
    let default_dir = std::env::var_os("LOCALAPPDATA").map(|dir| std::path::PathBuf::from(dir).join("ZepLao"));
    if only_if_missing
        && !default_dir.as_deref().is_some_and(|base| is_standard_autostart_directory(&data_dir, base))
    {
        return Ok(());
    }
    let (name, command) = windows_autostart_entry(&exe, &data_dir, default_dir.as_deref());
    let key: Vec<u16> = r"Software\Microsoft\Windows\CurrentVersion\Run"
        .encode_utf16()
        .chain([0])
        .collect();
    let name: Vec<u16> = name.encode_utf16().chain([0]).collect();
    let mut handle = std::ptr::null_mut();
    let opened = unsafe {
        RegOpenKeyExW(HKEY_CURRENT_USER, key.as_ptr(), 0, KEY_SET_VALUE | KEY_QUERY_VALUE, &mut handle)
    };
    if opened == ERROR_FILE_NOT_FOUND && !enabled {
        return Ok(());
    }
    if opened != ERROR_SUCCESS {
        return Err(std::io::Error::from_raw_os_error(opened as i32));
    }
    let result = write_windows_autostart_value(handle, &name, enabled.then_some(&command), only_if_missing);
    unsafe { RegCloseKey(handle) };
    result
}

#[cfg(windows)]
fn write_windows_autostart_value(
    handle: windows_sys::Win32::System::Registry::HKEY,
    name: &[u16],
    command: Option<&[u16]>,
    only_if_missing: bool,
) -> std::io::Result<()> {
    use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
    use windows_sys::Win32::System::Registry::{RegDeleteValueW, RegQueryValueExW, RegSetValueExW, REG_SZ};

    let status = unsafe {
        let current = if only_if_missing {
            let mut bytes = 0;
            RegQueryValueExW(
                handle, name.as_ptr(), std::ptr::null(), std::ptr::null_mut(), std::ptr::null_mut(), &mut bytes,
            )
        } else {
            ERROR_FILE_NOT_FOUND
        };
        if current != ERROR_FILE_NOT_FOUND {
            current
        } else if let Some(command) = command {
            RegSetValueExW(
                handle, name.as_ptr(), 0, REG_SZ, command.as_ptr().cast(),
                (command.len() * size_of::<u16>()) as u32,
            )
        } else {
            RegDeleteValueW(handle, name.as_ptr())
        }
    };
    if status == ERROR_SUCCESS || (command.is_none() && status == ERROR_FILE_NOT_FOUND) {
        Ok(())
    } else {
        Err(std::io::Error::from_raw_os_error(status as i32))
    }
}

#[cfg(all(test, windows))]
#[test]
fn windows_autostart_writes_profile_values_independently() {
    use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
    use windows_sys::Win32::System::Registry::{
        RegCloseKey, RegCreateKeyExW, RegDeleteKeyW, RegQueryValueExW, HKEY_CURRENT_USER,
        KEY_QUERY_VALUE, KEY_SET_VALUE, REG_OPTION_VOLATILE,
    };

    let wide = |text: &str| text.encode_utf16().chain([0]).collect::<Vec<_>>();
    let key = wide(&format!("Software\\ZepLao-Test-Autostart-{}", std::process::id()));
    let mut handle = std::ptr::null_mut();
    let opened = unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER, key.as_ptr(), 0, std::ptr::null(), REG_OPTION_VOLATILE,
            KEY_QUERY_VALUE | KEY_SET_VALUE, std::ptr::null(), &mut handle, std::ptr::null_mut(),
        )
    };
    assert_eq!(opened, ERROR_SUCCESS);

    let profile_1 = wide("ZepLao");
    let profile_2 = wide("ZepLao-profile-2");
    let command_1 = wide("acc1");
    let command_2 = wide("acc2");
    let read = |name: &[u16]| {
        let mut value = [0u16; 20];
        let mut bytes = size_of_val(&value) as u32;
        let status = unsafe {
            RegQueryValueExW(
                handle, name.as_ptr(), std::ptr::null(), std::ptr::null_mut(),
                value.as_mut_ptr().cast(), &mut bytes,
            )
        };
        (status, value[..(bytes as usize / size_of::<u16>())].to_vec())
    };
    write_windows_autostart_value(handle, &profile_1, Some(&command_1), true).unwrap();
    write_windows_autostart_value(handle, &profile_1, Some(&command_2), true).unwrap();
    write_windows_autostart_value(handle, &profile_2, Some(&command_2), false).unwrap();
    let stored_1 = read(&profile_1);
    let stored_2 = read(&profile_2);
    write_windows_autostart_value(handle, &profile_2, None, false).unwrap();
    let after = read(&profile_2).0;
    unsafe {
        RegCloseKey(handle);
        RegDeleteKeyW(HKEY_CURRENT_USER, key.as_ptr());
    }
    assert_eq!(stored_1, (ERROR_SUCCESS, command_1));
    assert_eq!(stored_2, (ERROR_SUCCESS, command_2));
    assert_eq!(after, ERROR_FILE_NOT_FOUND);
}

pub(super) fn spawn_session_worker(session: Session, gui_tx: GuiTx, egui_ctx: egui::Context) {
    let (cmd_tx, mut cmd_rx) = tokio::sync::mpsc::unbounded_channel::<WorkerCmd>();
    let _ = WORKER_TX.set(cmd_tx);
    #[cfg(windows)]
    start_settings_writer(&gui_tx);

    let preview_http = session.http.clone();
    let session = std::sync::Arc::new(tokio::sync::Mutex::new(session));
    let poll_state =
        std::sync::Arc::new(tokio::sync::Mutex::new(crate::chat::PollState::default()));
    let ctrl_poll_state = std::sync::Arc::new(tokio::sync::Mutex::new(
        crate::call::CtrlPollState::default(),
    ));

    let sync_lock = std::sync::Arc::new(tokio::sync::Mutex::new(()));
    let gui_tx_spawn_err = gui_tx.clone();
    if let Err(err) = std::thread::Builder::new()
        .name("zalo-worker".into())
        .spawn(move || {
            let rt = match tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(err) => {
                    let _ = gui_tx.send(GuiEvent::StatusUpdate(format!(
                        "Không thể khởi tạo runtime nền: {err}"
                    )));
                    return;
                }
            };

            rt.block_on(async move {
                {
                    let s = session.lock().await.clone();
                    if let Some(li) = s.login.as_ref() {
                        if !li.uin.is_empty() {
                            crate::account_manager::set_active_uin(&li.uin);
                        }
                    }
                    tokio::spawn(async move {
                        let _ = crate::login::get_server_info(&s).await;
                    });
                }
                // Message poll timer (HTTP `lp_chat` fallback). Match Zalo PC native behavior:
                // when the real-time `zpw_ws` WebSocket is connected & authenticated, let WS
                // carry live/offline pushes instead of hammering HTTP `lp_chat` every 1.2 s.
                tokio::spawn(async {
                    let mut tick = tokio::time::interval(Duration::from_millis(1200));
                    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                    loop {
                        tick.tick().await;
                        if crate::socket::is_connected() {
                            continue;
                        }
                        let known_threads =
                            KNOWN_THREADS.lock().map(|k| k.clone()).unwrap_or_default();
                        if let Some(tx) = WORKER_TX.get() {
                            let _ = tx.send(WorkerCmd::PollMessages { known_threads });
                        }
                    }
                });

                // Session renewal (Zalo PC `RenewSession`): check every 30 min so a
                // laptop waking from sleep renews before the session's server-side end.
                {
                    let session = session.clone();
                    tokio::spawn(async move {
                        let mut tick = tokio::time::interval(Duration::from_secs(30 * 60));
                        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                        loop {
                            tick.tick().await;
                            renew_active_session(&session, false).await;
                        }
                    });
                }

                // Scheduled messages worker (#38) + optional HTTP REST API server (#35)
                if let Ok(port_str) = std::env::var("CTDOZLITE_API_PORT") {
                    if let Ok(port) = port_str.parse::<u16>() {
                        if port > 0 {
                            let s_api = session.clone();
                            tokio::spawn(async move {
                                let _ = crate::api_mcp::run_local_http_server(
                                    s_api,
                                    port,
                                    String::new(),
                                )
                                .await;
                            });
                        }
                    }
                }
                {
                    let s_sched = session.clone();
                    let gui_tx_sched = gui_tx.clone();
                    let ctx_sched = egui_ctx.clone();
                    tokio::spawn(async move {
                        let mut tick = tokio::time::interval(Duration::from_secs(2));
                        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                        let mut recovered_dbs = std::collections::HashSet::<String>::new();
                        loop {
                            tick.tick().await;
                            let cur_uin = crate::account_manager::active_uin();
                            if cur_uin.is_empty() {
                                continue;
                            }
                            let db_path = crate::store::db_path_for_account(&cur_uin);
                            if recovered_dbs.insert(db_path.clone())
                                && crate::scheduler::recover_stale_sending_messages(&db_path)
                                    .unwrap_or(0)
                                    > 0
                            {
                                let _ = gui_tx_sched.send(GuiEvent::ScheduledListUpdated);
                                ctx_sched.request_repaint();
                            }
                            let now_ts = crate::login::unix_now() as i64;
                            let due = crate::scheduler::claim_due_scheduled_messages(
                                &db_path,
                                now_ts,
                            )
                            .unwrap_or_default();
                            if due.is_empty() {
                                continue;
                            }
                            let s = s_sched.lock().await.clone();
                            if s.login.is_none() || !session_matches_active(&s) {
                                for item in due {
                                    let _ = crate::scheduler::mark_scheduled_failed(
                                        &db_path,
                                        item.id,
                                        "Chưa đăng nhập phiên Zalo",
                                    );
                                }
                                let _ = gui_tx_sched.send(GuiEvent::ScheduledListUpdated);
                                ctx_sched.request_repaint();
                                continue;
                            }
                            for item in due {
                                let client_id = crate::chat::next_client_message_id();
                                let send_res = if item.is_group {
                                    crate::chat::send_group_message_with_client_id(&s, &item.thread_id, &item.text, client_id)
                                        .await
                                } else {
                                    crate::chat::send_message_with_client_id(&s, &item.thread_id, &item.text, client_id).await
                                };
                                match send_res {
                                    Ok(resp) => {
                                        if let Some(code) = resp_error_code(&resp) {
                                            let _ = crate::scheduler::mark_scheduled_failed(
                                                &db_path,
                                                item.id,
                                                &format!("Mã lỗi Zalo {code}"),
                                            );
                                        } else {
                                            let msg_id = extract_msg_id(&resp);
                                            let _ = crate::scheduler::mark_scheduled_sent(
                                                &db_path,
                                                item.id,
                                            );
                                            let _ = gui_tx_sched.send(GuiEvent::MessageSent {
                                                client_message_id: client_id.to_string(),
                                                thread_id: item.thread_id.clone(),
                                                text: item.text.clone(),
                                                msg_id,
                                            });
                                        }
                                    }
                                    Err(e) => {
                                        let _ = crate::scheduler::mark_scheduled_failed(
                                            &db_path,
                                            item.id,
                                            &e.to_string(),
                                        );
                                    }
                                }
                            }
                            let _ = gui_tx_sched.send(GuiEvent::ScheduledListUpdated);
                            ctx_sched.request_repaint();
                        }
                    });
                }
                {
                    // Vanish sweep (tin nhắn tự xoá local-only): nhịp tick 2s riêng.
                    // RẺ: early-return ngay khi `VANISH_THREADS` rỗng (cache memory, không
                    // query DB mỗi tick). Chỉ thread có vanish mới đọc SQLite + gửi event.
                    let gui_tx_vanish = gui_tx.clone();
                    let ctx_vanish = egui_ctx.clone();
                    tokio::spawn(async move {
                        let mut tick = tokio::time::interval(Duration::from_secs(2));
                        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                        loop {
                            tick.tick().await;
                            let cur_uin = crate::account_manager::active_uin();
                            if cur_uin.is_empty() {
                                continue;
                            }
                            let watch: Vec<String> = VANISH_THREADS
                                .lock()
                                .map(|v| v.clone())
                                .unwrap_or_default();
                            if watch.is_empty() {
                                continue;
                            }
                            let db_path = crate::store::db_path_for_account(&cur_uin);
                            let now_ms = crate::login::unix_now().saturating_mul(1000);
                            let swept: Vec<(String, Vec<String>)> =
                                tokio::task::spawn_blocking(move || {
                                    let mut out = Vec::new();
                                    let Ok(store) =
                                        crate::store::MessageStore::open(&db_path)
                                    else {
                                        return out;
                                    };
                                    for tid in watch {
                                        let Ok(msgs) = store.messages_for(&tid, 500) else {
                                            continue;
                                        };
                                        if msgs.is_empty() {
                                            continue;
                                        }
                                        let Some((dur, start)) =
                                            store.load_thread_vanish(&tid)
                                        else {
                                            continue;
                                        };
                                        let setting = crate::chat::VanishSetting {
                                            duration_sec: dur,
                                            started_at_sec: start,
                                        };
                                        let dur_ms = dur.saturating_mul(1000);
                                        let start_ms = start.saturating_mul(1000);
                                        let mut expired_ids = Vec::new();
                                        for sm in msgs {
                                            // Tombstone đã persist (text + marker): bỏ qua,
                                            // không gửi event lại mỗi 2s (#1908).
                                            if sm.text.trim()
                                                == crate::chat::VANISH_EXPIRED_TEXT
                                                || sm.raw_json.trim()
                                                    == crate::store::VANISH_TOMBSTONE_JSON
                                            {
                                                continue;
                                            }
                                            let ts =
                                                crate::clock::normalize_ts_ms(sm.ts);
                                            if ts < start_ms {
                                                continue;
                                            }
                                            if now_ms.saturating_sub(ts) >= dur_ms
                                                && setting.is_expired(ts, now_ms)
                                            {
                                                expired_ids.push(sm.msg_id.clone());
                                            }
                                        }
                                        if !expired_ids.is_empty() {
                                            out.push((tid, expired_ids));
                                        }
                                    }
                                    out
                                })
                                .await
                                .unwrap_or_default();
                            if swept.is_empty() {
                                continue;
                            }
                            for (tid, ids) in swept {
                                let _ = gui_tx_vanish.send(GuiEvent::VanishExpired {
                                    thread_id: tid,
                                    expired_ids: ids,
                                });
                            }
                            ctx_vanish.request_repaint();
                        }
                    });
                }
                {
                    // Reminder tick (WaveA1): ké nhịp 2s của vanish sweep — claim
                    // message_reminders tới hạn qua mọi DB acc rồi bắn ReminderDue 1 lần.
                    // Không early-return theo VANISH_THREADS (reminder độc lập vanish).
                    let gui_tx_rem = gui_tx.clone();
                    let ctx_rem = egui_ctx.clone();
                    tokio::spawn(async move {
                        let mut tick = tokio::time::interval(Duration::from_secs(2));
                        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                        loop {
                            tick.tick().await;
                            let cur_uin = crate::account_manager::active_uin();
                            if cur_uin.is_empty() {
                                continue;
                            }
                            let now_sec = crate::login::unix_now() as i64;
                            let due: Vec<crate::store::ReminderItem> =
                                tokio::task::spawn_blocking(move || {
                                    let mut out = Vec::new();
                                    let db = crate::store::db_path_for_account(&cur_uin);
                                    if let Ok(mut store) = crate::store::MessageStore::open(&db) {
                                        out.extend(store.claim_due_reminders(now_sec));
                                    }
                                    out.sort_by_key(|r| r.due_at);
                                    out
                                })
                                .await
                                .unwrap_or_default();
                            if due.is_empty() {
                                continue;
                            }
                            let _ = gui_tx_rem.send(GuiEvent::ReminderDue(due));
                            ctx_rem.request_repaint();
                        }
                    });
                }
                {
                    // Mốc "còn nhận tin realtime" của tài khoản đang dùng (như `lastOnline` của
                    // Zalo PC). Khoảng mất kết nối/tắt app được ghi lại để lần đồng bộ sau chỉ
                    // xin bù đúng khoảng đó từ điện thoại.
                    tokio::spawn(async move {
                        let mut tick = tokio::time::interval(Duration::from_secs(
                            crate::sync_state::ALIVE_TICK_SECS,
                        ));
                        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                        loop {
                            tick.tick().await;
                            let uin = crate::account_manager::active_uin();
                            if uin.is_empty() || !crate::socket::is_connected() {
                                continue;
                            }
                            let _ = tokio::task::spawn_blocking(move || {
                                crate::sync_state::note_alive(&uin);
                            })
                            .await;
                        }
                    });
                }
                {
                    // Script per-thread trigger on_interval: nhịp 60s, chỉ DB acc đang dùng.
                    // RẺ: mở DB 1 lần/tick, chỉ chạy script tới hạn; outbox drain qua SendMessage.
                    let gui_tx_script = gui_tx.clone();
                    let ctx_script = egui_ctx.clone();
                    tokio::spawn(async move {
                        let mut tick = tokio::time::interval(Duration::from_secs(60));
                        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                        loop {
                            tick.tick().await;
                            let login_uin = crate::account_manager::active_uin();
                            if login_uin.is_empty() {
                                continue;
                            }
                            let now_sec = crate::login::unix_now();
                            let due: Vec<(
                                String,
                                String,
                                Vec<crate::chat::Thread>,
                                Vec<crate::thread_script::ThreadScript>,
                            )> = tokio::task::spawn_blocking({
                                let login_uin = login_uin.clone();
                                move || {
                                    let mut out = Vec::new();
                                    // DB của acc đang dùng (per-acc path).
                                    let db = crate::store::db_path_for_account(&login_uin);
                                    {
                                        let store = match crate::store::MessageStore::open(&db) {
                                            Ok(s) => s,
                                            Err(_) => return out,
                                        };
                                        let enabled = store.all_enabled_scripts();
                                        if enabled.is_empty() {
                                            return out;
                                        }
                                        // RAM snapshot threads từ cache disk (không block UI).
                                        let threads = crate::chat::load_threads_cache_for(&login_uin);
                                        // Gom theo thread: chỉ script interval + tới hạn.
                                        let mut by_thread: std::collections::HashMap<
                                            String,
                                            Vec<crate::thread_script::ThreadScript>,
                                        > = std::collections::HashMap::new();
                                        for s in enabled {
                                            if let crate::thread_script::TriggerKind::OnInterval(
                                                every,
                                            ) = crate::thread_script::parse_trigger(
                                                &s.trigger,
                                                &s.trigger_arg,
                                            ) {
                                                let last: i64 = store
                                                    .thread_kv_get(
                                                        &s.thread_id,
                                                        &crate::thread_script::last_run_key(s.id),
                                                    )
                                                    .and_then(|v| v.parse().ok())
                                                    .unwrap_or(0);
                                                if crate::thread_script::interval_due(
                                                    last, every, now_sec,
                                                ) {
                                                    by_thread
                                                        .entry(s.thread_id.clone())
                                                        .or_default()
                                                        .push(s);
                                                }
                                            }
                                        }
                                        for (tid, scripts) in by_thread {
                                            out.push((db.clone(), tid, threads.clone(), scripts));
                                        }
                                    }
                                    out
                                }
                            })
                            .await
                            .unwrap_or_default();
                            for (db, tid, snapshot, scripts) in due {
                                let ev = crate::thread_script::ScriptEvent::interval();
                                for s in &scripts {
                                    match crate::thread_script::run_script(
                                        &db, &snapshot, &tid, s, &ev,
                                    ) {
                                        Ok(res) => {
                                            for o in res.outbox {
                                                if let Some(wtx) = WORKER_TX.get() {
                                                    let is_group = snapshot
                                                        .iter()
                                                        .find(|t| t.id == o.thread_id)
                                                        .map(|t| t.is_group)
                                                        .unwrap_or(false);
                                                    // Drain outbox qua SendMessage có sẵn.
                                                    let _ = wtx.send(WorkerCmd::SendMessage {
                                                        mentions: Vec::new(),
                                                        to_id: o.thread_id.clone(),
                                                        text: o.text.clone(),
                                                        is_group,
                                                    });
                                                }
                                            }
                                            for t in res.toasts {
                                                let _ = gui_tx_script.send(
                                                    GuiEvent::ScriptToast {
                                                        thread_id: tid.clone(),
                                                        message: t,
                                                    },
                                                );
                                            }
                                            let _ = gui_tx_script.send(
                                                GuiEvent::ScriptLogsUpdated { thread_id: tid.clone() },
                                            );
                                            ctx_script.request_repaint();
                                        }
                                        Err(e) => {
                                            crate::thread_script::persist_error_log(
                                                &db,
                                                &tid,
                                                &s.name,
                                                &e.to_string(),
                                            );
                                            let _ = gui_tx_script.send(
                                                GuiEvent::ScriptLogsUpdated { thread_id: tid.clone() },
                                            );
                                        }
                                    }
                                }
                            }
                        }
                    });
                }
                {
                    let s_kw = session.clone();
                    let gui_tx_kw = gui_tx.clone();
                    let ctx_kw = egui_ctx.clone();
                    tokio::spawn(async move {
                        let s = s_kw.lock().await.clone();
                        if s.login.is_some() {
                            if let Ok(kws) = crate::chat::fetch_sticker_suggest_keywords(&s).await {
                                if !kws.is_empty() {
                                    let _ = gui_tx_kw
                                        .send(GuiEvent::StickerSuggestKeywordsLoaded(kws));
                                    ctx_kw.request_repaint();
                                }
                            }
                        }
                    });
                }

                let call_bridge = std::sync::Arc::new(crate::call::CallBridge::spawn(
                    session.clone(),
                    gui_tx.clone(),
                    egui_ctx.clone(),
                ));

                // 1) Real-time `zpw_ws` WebSocket loop for instant chat messages + VoIP events
                {
                    let s_ws = session.clone();
                    let cb = call_bridge.clone();
                    let gui_tx_ws = gui_tx.clone();
                    let ctx_ws = egui_ctx.clone();
                    tokio::spawn(async move {
                        let mut ws_rx: Option<
                            tokio::sync::mpsc::UnboundedReceiver<crate::socket::WsEvent>,
                        > = None;
                        let mut ws_sek = String::new();
                        let mut ws_uin = String::new();
                        loop {
                            let s_snap = s_ws.lock().await.clone();
                            if s_snap.login.is_some() {
                                let cur_sek = s_snap.zpw_sek.clone().unwrap_or_default();
                                let cur_uin = s_snap
                                    .login
                                    .as_ref()
                                    .map(|l| l.uin.as_str())
                                    .unwrap_or_default()
                                    .to_string();
                                if !cur_sek.is_empty()
                                    && (ws_rx.is_none() || ws_sek != cur_sek || ws_uin != cur_uin)
                                {
                                    ws_sek = cur_sek;
                                    ws_uin = cur_uin;
                                    ws_rx = Some(crate::socket::spawn(s_snap.clone()));
                                }
                                if let Some(rx) = ws_rx.as_mut() {
                                    match tokio::time::timeout(
                                        Duration::from_millis(1500),
                                        rx.recv(),
                                    )
                                    .await
                                    {
                                        Ok(Some(ev)) => {
                                            crate::reactions::trace_ws_payload(
                                                ev.cmd,
                                                ev.sub_cmd,
                                                &ev.payload,
                                            );
                                            let data_node = ev
                                                .payload
                                                .get("data")
                                                .unwrap_or(&ev.payload);
                                            for change in crate::chat::extract_relationship_controls(data_node) {
                                                let _ = gui_tx_ws.send(GuiEvent::RelationshipControl {
                                                    uin: ws_uin.clone(), change,
                                                });
                                            }
                                            for voip_ev in
                                                crate::call::extract_voip_controls(data_node)
                                            {
                                                cb.handle_control_event(voip_ev);
                                            }
                                            crate::chat::dispatch_file_done_controls(data_node);
                                            let mute_evs = crate::chat::extract_mute_controls(
                                                data_node,
                                                crate::login::unix_now() as i64,
                                            );
                                            if !mute_evs.is_empty() {
                                                let _ = gui_tx_ws
                                                    .send(GuiEvent::MuteEventsReceived(mute_evs));
                                                ctx_ws.request_repaint();
                                            }
                                            let (typing_evs, seen_evs) =
                                                crate::chat::extract_typing_and_seen_controls(data_node);
                                            if !typing_evs.is_empty() {
                                                let _ = gui_tx_ws.send(GuiEvent::TypingEventsReceived(typing_evs));
                                                ctx_ws.request_repaint();
                                            }
                                            if !seen_evs.is_empty() {
                                                let _ = gui_tx_ws.send(GuiEvent::SeenEventsReceived(seen_evs));
                                                ctx_ws.request_repaint();
                                            }
                                            let read_pts =
                                                crate::unread::extract_read_points(data_node);
                                            if !read_pts.is_empty() && session_matches_active(&s_snap) {
                                                let _ = gui_tx_ws
                                                    .send(GuiEvent::ReadPointsSynced(read_pts));
                                                ctx_ws.request_repaint();
                                            }
                                            let react_evs =
                                                crate::reactions::parse_reaction_events(data_node);
                                            if !react_evs.is_empty() {
                                                let _ = gui_tx_ws
                                                    .send(GuiEvent::ReactionEventsReceived(react_evs));
                                                ctx_ws.request_repaint();
                                            }

                                            let sync_evs =
                                                crate::chat::extract_mobile_sync_controls(data_node);
                                            if !sync_evs.is_empty() {
                                                let s_sync = s_snap.clone();
                                                let gui_tx_sync = gui_tx_ws.clone();
                                                let ctx_sync = ctx_ws.clone();
                                                tokio::spawn(async move {
                                                    handle_mobile_sync_controls(
                                                        sync_evs,
                                                        s_sync,
                                                        gui_tx_sync,
                                                        ctx_sync,
                                                        true,
                                                    )
                                                    .await;
                                                });
                                            }
                                            if ev.is_chat_ish() {
                                                let mut ws_threads = Vec::new();
                                                if let Some(li) = s_snap.login.as_ref() {
                                                    if !li.send2me_id.is_empty() {
                                                        ws_threads.push(Thread {
                                                            presentation: Default::default(),
                                                            unread: Default::default(),
                                                            id: li.send2me_id.clone(),
                                                            name: "Cloud của tôi (Lưu trữ)"
                                                                .into(),
                                                            preview: String::new(),
                                                            time: String::new(),
                                                            avatar: None,
                                                            is_group: false,
                                                            messages: Vec::new(),
                                                            vanish: None,
                                                        });
                                                    }
                                                }
                                                if let Ok(known) = KNOWN_THREADS.lock() {
                                                    for (id, name, is_group) in known.iter() {
                                                        if !ws_threads.iter().any(|t| &t.id == id) {
                                                            ws_threads.push(Thread {
                                                                presentation: Default::default(),
                                                                unread: Default::default(),
                                                                id: id.clone(),
                                                                name: name.clone(),
                                                                preview: String::new(),
                                                                time: String::new(),
                                                                avatar: None,
                                                                is_group: *is_group,
                                                                messages: Vec::new(),
                                                                vanish: None,
                                                            });
                                                        }
                                                    }
                                                }
                                                crate::chat::merge_previews(
                                                    &mut ws_threads,
                                                    &ev.payload,
                                                );
                                                ws_threads.retain(|t| !t.messages.is_empty());
                                                if !ws_threads.is_empty() && session_matches_active(&s_snap) {
                                                    // Deliver incoming messages to UI immediately (0ms network wait)
                                                    let _ = gui_tx_ws.send(
                                                        GuiEvent::LiveThreadsUpdated(ws_threads.clone()),
                                                    );
                                                    ctx_ws.request_repaint();
                                                    let needs_resolve = ws_threads.iter().any(|t| {
                                                        !t.presentation.contact_name
                                                            && (t.name.is_empty()
                                                                || crate::chat::is_placeholder_thread_name(&t.name, &t.id)
                                                                || crate::chat::is_generic_thread_name(&t.name))
                                                    });
                                                    if needs_resolve {
                                                        let s_bg = s_snap.clone();
                                                        let gui_tx_bg = gui_tx_ws.clone();
                                                        let ctx_bg = ctx_ws.clone();
                                                        tokio::spawn(async move {
                                                            let mut resolved = ws_threads;
                                                            crate::chat::resolve_thread_names(
                                                                &s_bg,
                                                                &mut resolved,
                                                            )
                                                            .await;
                                                            if session_matches_active(&s_bg) {
                                                                let _ = gui_tx_bg.send(
                                                                    GuiEvent::ThreadsUpdated(resolved),
                                                                );
                                                                ctx_bg.request_repaint();
                                                            }
                                                        });
                                                    }
                                                }
                                            }
                                        }
                                        Ok(None) => {
                                            ws_rx = None;
                                            tokio::time::sleep(Duration::from_secs(2)).await;
                                        }
                                        Err(_) => {}
                                    }
                                } else {
                                    tokio::time::sleep(Duration::from_secs(2)).await;
                                }
                            } else {
                                ws_rx = None;
                                ws_sek.clear();
                                ws_uin.clear();
                                tokio::time::sleep(Duration::from_secs(3)).await;
                            }
                        }
                    });
                }

                // 2) Background HTTP long-poll fallback for VoIP & mute control events (`lp_control`)
                {
                    let s_ctrl = session.clone();
                    let cps = ctrl_poll_state.clone();
                    let cb = call_bridge.clone();
                    let gui_tx_ctrl = gui_tx.clone();
                    let ctx_ctrl = egui_ctx.clone();
                    tokio::spawn(async move {
                        let mut last_ctrl_uin = String::new();
                        let mut last_ctrl_epoch = current_poll_reset_epoch();
                        loop {
                            let cur_epoch = current_poll_reset_epoch();
                            if cur_epoch != last_ctrl_epoch {
                                last_ctrl_epoch = cur_epoch;
                                last_ctrl_uin.clear();
                            }
                            let s_snap = s_ctrl.lock().await.clone();
                            if s_snap.login.is_some() {
                                let cur_uin = s_snap
                                    .login
                                    .as_ref()
                                    .map(|l| l.uin.as_str())
                                    .unwrap_or_default()
                                    .to_string();
                                if cur_uin != last_ctrl_uin {
                                    last_ctrl_uin = cur_uin;
                                    *cps.lock().await = crate::call::CtrlPollState::default();
                                }
                                let ctrl_res = {
                                    let mut st = cps.lock().await;
                                    crate::call::poll_control_events(&s_snap, &mut st).await
                                };
                                if let Ok((events, mute_evs, typing_evs, seen_evs, sync_evs, read_pts)) = ctrl_res {
                                    for ev in events {
                                        cb.handle_control_event(ev);
                                    }
                                    if !mute_evs.is_empty() && session_matches_active(&s_snap) {
                                        let _ = gui_tx_ctrl
                                            .send(GuiEvent::MuteEventsReceived(mute_evs));
                                        ctx_ctrl.request_repaint();
                                    }
                                    if !typing_evs.is_empty() && session_matches_active(&s_snap) {
                                        let _ = gui_tx_ctrl
                                            .send(GuiEvent::TypingEventsReceived(typing_evs));
                                        ctx_ctrl.request_repaint();
                                    }
                                    if !seen_evs.is_empty() && session_matches_active(&s_snap) {
                                        let _ = gui_tx_ctrl
                                            .send(GuiEvent::SeenEventsReceived(seen_evs));
                                        ctx_ctrl.request_repaint();
                                    }
                                    if !read_pts.is_empty() && session_matches_active(&s_snap) {
                                        let _ = gui_tx_ctrl
                                            .send(GuiEvent::ReadPointsSynced(read_pts));
                                        ctx_ctrl.request_repaint();
                                    }
                                    if !sync_evs.is_empty() && session_matches_active(&s_snap) {
                                        let s_sync = s_snap.clone();
                                        let gui_tx_sync = gui_tx_ctrl.clone();
                                        let ctx_sync = ctx_ctrl.clone();
                                        tokio::spawn(async move {
                                            handle_mobile_sync_controls(
                                                sync_evs,
                                                s_sync,
                                                gui_tx_sync,
                                                ctx_sync,
                                                false,
                                            )
                                            .await;
                                        });
                                    }
                                } else {
                                    tokio::time::sleep(Duration::from_secs(5)).await;
                                }
                            } else {
                                last_ctrl_uin.clear();
                                *cps.lock().await = crate::call::CtrlPollState::default();
                                tokio::time::sleep(Duration::from_secs(3)).await;
                            }
                        }
                    });
                }

                // 3) Periodic local-feed update checker (one tiny file read every 15 seconds)
                {
                    let gui_tx_upd = gui_tx.clone();
                    let ctx_upd = egui_ctx.clone();
                    tokio::spawn(async move {
                        let mut ticker = tokio::time::interval(Duration::from_secs(15));
                        // First tick fires immediately; skip it because ZaloGuiApp::new already
                        // dispatches an initial CheckForUpdates on startup.
                        ticker.tick().await;
                        loop {
                            ticker.tick().await;
                            let res = fetch_github_latest_release().await;
                            let _ = gui_tx_upd.send(GuiEvent::UpdateCheckFinished {
                                result: res,
                                silent: true,
                            });
                            ctx_upd.request_repaint();
                        }
                    });
                }

                // Inactive accounts keep a passive socket so they still notify (multi-account).
                {
                    let gui_tx_bg = gui_tx.clone();
                    let ctx_bg = egui_ctx.clone();
                    let sink: crate::background_accounts::ActivitySink =
                        std::sync::Arc::new(move |activity| {
                            // A closed UI channel means the app is shutting down.
                            let _ = gui_tx_bg.send(GuiEvent::BackgroundAccountActivity(activity));
                            ctx_bg.request_repaint();
                        });
                    tokio::spawn(crate::background_accounts::supervise(session.clone(), sink));
                }

                {
                    let gui_tx_lock = gui_tx.clone();
                    let ctx_lock = egui_ctx.clone();
                    tokio::spawn(async move {
                        let mut tick = tokio::time::interval(Duration::from_secs(5));
                        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                        tick.tick().await;
                        let mut last_wall = crate::login::unix_now();
                        loop {
                            tick.tick().await;
                            let now_wall = crate::login::unix_now();
                            if let Some(jump_secs) =
                                crate::app_lock::classify_sleep_jump(last_wall, now_wall, true)
                            {
                                let _ = gui_tx_lock.send(GuiEvent::SystemWakeDetected { jump_secs });
                                ctx_lock.request_repaint();
                            } else if IDLE_LOCK_TIMEOUT_SECS
                                .load(std::sync::atomic::Ordering::Relaxed)
                                > 0
                            {
                                let _ = gui_tx_lock.send(GuiEvent::LockWatchdogTick);
                                ctx_lock.request_repaint();
                            }
                            last_wall = now_wall;
                        }
                    });
                }

                let mut current_qr_task: Option<tokio::task::JoinHandle<()>> = None;
                let mut current_password_task: Option<tokio::task::JoinHandle<()>> = None;

                let media_decode_sem = std::sync::Arc::new(tokio::sync::Semaphore::new(
                    crate::media_resources::ACTIVE_JOBS,
                ));
                let media_fetch_sem = std::sync::Arc::new(tokio::sync::Semaphore::new(16));
                while let Some(cmd) = cmd_rx.recv().await {
                    match cmd {
                        WorkerCmd::ReadNotificationAuthorization { request_id }
                        | WorkerCmd::RequestNotificationAuthorization { request_id } => {
                            let request = matches!(
                                cmd, WorkerCmd::RequestNotificationAuthorization { .. }
                            );
                            let tx = gui_tx.clone();
                            tokio::spawn(async move {
                                let result = if request {
                                    crate::native_notifications::request_if_user_action(true).await
                                } else {
                                    crate::native_notifications::status().await
                                };
                                // Closing the UI receiver is normal during shutdown.
                                let _ = tx.send(GuiEvent::NotificationAuthorization {
                                    request_id, result,
                                });
                            });
                        }
                        WorkerCmd::PersistThreads {
                            uin,
                            threads: threads_snapshot,
                        } => {
                            if uin.is_empty() || uin != crate::account_manager::active_uin() {
                                continue;
                            }
                            let db_path = crate::store::db_path_for_account(&uin);
                            tokio::task::spawn_blocking(move || {
                                if uin != crate::account_manager::active_uin() {
                                    return;
                                }
                                if let Ok(mut store) = crate::store::MessageStore::open(&db_path) {
                                    let _ = crate::store::persist_threads(
                                        &mut store,
                                        &threads_snapshot,
                                    );
                                }
                                crate::chat::save_threads_cache_for(&uin, &threads_snapshot);
                            });
                        }
                        WorkerCmd::Logout => {
                            abort_pending_login_tasks(
                                &mut current_qr_task,
                                &mut current_password_task,
                            ).await;
                            let mut current = session.lock().await;
                            if let Some(login) = current.login.as_ref() {
                                let _ = crate::account_manager::save_current_account_snapshot(&login.uin);
                            }
                            let _ = std::fs::remove_file("session.json");
                            crate::account_manager::set_active_uin("");
                            current.logout();
                            drop(current);
                            reset_poll_and_thread_caches(&poll_state, &ctrl_poll_state).await;
                            let _ = gui_tx.send(GuiEvent::LoggedOut);
                            egui_ctx.request_repaint();
                        }
                        WorkerCmd::ForgetLockAndSignOutAll => {
                            forget_lock_and_sign_out_all(
                                &mut current_qr_task,
                                &mut current_password_task,
                                &call_bridge,
                                &session,
                                &poll_state,
                                &ctrl_poll_state,
                                &gui_tx,
                                &egui_ctx,
                            )
                            .await;
                        }
                        WorkerCmd::SwitchAccount { target_uin } => {
                            abort_pending_login_tasks(
                                &mut current_qr_task,
                                &mut current_password_task,
                            ).await;
                            let previous = session.lock().await.clone();
                            let next = match restore_saved_session(previous.clone(), &target_uin).await {
                                Ok(next) => next,
                                Err(error) => {
                                    let _ = gui_tx.send(GuiEvent::SavedSessionFailed(error));
                                    continue;
                                }
                            };
                            let cur_uin = previous.login.as_ref().map(|login| login.uin.as_str()).unwrap_or_default();
                            let mut current = session.lock().await;
                            if let Err(error) = crate::account_manager::switch_to_account(cur_uin, &next) {
                                let _ = gui_tx.send(GuiEvent::SavedSessionFailed(format!(
                                    "Không thể chuyển tài khoản: {error}"
                                )));
                                continue;
                            }
                            let login = next.login.as_ref().expect("Tài khoản đã được kiểm tra");
                            let name = login.display_name.clone();
                            let avatar = Some(login.avatar.clone()).filter(|avatar| !avatar.is_empty());
                            *current = next;
                            drop(current);
                            if let Err(error) = crate::account_manager::refresh_session_snapshot(&target_uin) {
                                crate::logger::log_error("gui::session_snapshot", &error.to_string());
                            }
                            reset_poll_and_thread_caches(&poll_state, &ctrl_poll_state).await;
                            crate::background_accounts::request_reconcile();
                            let mut threads = crate::chat::load_threads_cache_for(&target_uin);
                            let db_path = crate::store::db_path_for_account(&target_uin);
                            if let Ok(store) = crate::store::MessageStore::open(&db_path) {
                                let _ = store.hydrate_threads(&mut threads, 50);
                            }
                            let _ = gui_tx.send(GuiEvent::AccountSwitched {
                                uin: target_uin,
                                name,
                                avatar,
                                threads,
                            });
                        }
                        WorkerCmd::WipeLocalData => {
                            let cur_uin = {
                                let s = session.lock().await;
                                s.login.as_ref().map(|l| l.uin.clone()).unwrap_or_default()
                            };
                            if crate::account_manager::is_safe_uin(&cur_uin) {
                                let db = crate::store::db_path_for_account(&cur_uin);
                                let _ = std::fs::remove_file(&db);
                                let _ = std::fs::remove_file(format!("{db}-wal"));
                                let _ = std::fs::remove_file(format!("{db}-shm"));
                                let _ = std::fs::remove_file(
                                    crate::account_manager::threads_snapshot_path(&cur_uin),
                                );
                            }
                            crate::account_manager::remove_legacy_shared_caches();
                            let _ = gui_tx.send(GuiEvent::LocalDataWiped);
                            egui_ctx.request_repaint();
                        }
                        WorkerCmd::RefreshBoardPins {
                            thread_id,
                            is_group,
                        } => {
                            let session_clone = session.clone();
                            let gui_tx_clone = gui_tx.clone();
                            tokio::spawn(async move {
                                let s = session_clone.lock().await.clone();
                                let result =
                                    crate::chat::list_board_topics(&s, &thread_id, is_group).await;
                                let (topics, error) = match result {
                                    Ok(list) => (list, None),
                                    Err(e) => (Vec::new(), Some(e.to_string())),
                                };
                                let _ = gui_tx_clone.send(GuiEvent::BoardPinsUpdated {
                                    thread_id,
                                    topics,
                                    error,
                                });
                            });
                        }
                        WorkerCmd::FetchPoll { poll_id } => {
                            let session_clone = session.clone();
                            let gui_tx_clone = gui_tx.clone();
                            let ctx = egui_ctx.clone();
                            tokio::spawn(async move {
                                let s = session_clone.lock().await.clone();
                                let result = tokio::time::timeout(
                                    Duration::from_secs(20),
                                    crate::chat::get_poll_detail(&s, &poll_id),
                                )
                                .await
                                .unwrap_or_else(|_| Err(anyhow::anyhow!("hết thời gian chờ")))
                                .map_err(|e| e.to_string());
                                let _ =
                                    gui_tx_clone.send(GuiEvent::PollDetailLoaded { poll_id, result });
                                ctx.request_repaint();
                            });
                        }
                        WorkerCmd::VotePoll {
                            poll_id,
                            option_ids,
                        } => {
                            let session_clone = session.clone();
                            let gui_tx_clone = gui_tx.clone();
                            let ctx = egui_ctx.clone();
                            tokio::spawn(async move {
                                let s = session_clone.lock().await.clone();
                                // A vote is not retried: resending after a timeout could
                                // apply a selection the user has since changed.
                                let result = tokio::time::timeout(
                                    Duration::from_secs(20),
                                    crate::chat::vote_poll(&s, &poll_id, &option_ids),
                                )
                                .await
                                .unwrap_or_else(|_| Err(anyhow::anyhow!("hết thời gian chờ")))
                                .map_err(|e| e.to_string());
                                let voted = result.is_ok();
                                let _ = gui_tx_clone.send(GuiEvent::PollVoted {
                                    poll_id: poll_id.clone(),
                                    result,
                                });
                                ctx.request_repaint();
                                if voted {
                                    let result = tokio::time::timeout(
                                        Duration::from_secs(20),
                                        crate::chat::get_poll_detail(&s, &poll_id),
                                    )
                                    .await
                                    .unwrap_or_else(|_| Err(anyhow::anyhow!("hết thời gian chờ")))
                                    .map_err(|e| e.to_string());
                                    let _ = gui_tx_clone
                                        .send(GuiEvent::PollDetailLoaded { poll_id, result });
                                    ctx.request_repaint();
                                }
                            });
                        }
                        WorkerCmd::PinMessage {
                            thread_id,
                            is_group,
                            msg,
                            pin,
                            topic_id,
                        } => {
                            let session_clone = session.clone();
                            let gui_tx_clone = gui_tx.clone();
                            tokio::spawn(async move {
                                let s = session_clone.lock().await.clone();
                                let result = if pin {
                                    crate::chat::pin_message(&s, &thread_id, is_group, &msg).await
                                } else {
                                    crate::chat::unpin_message(&s, &thread_id, is_group, &topic_id)
                                        .await
                                };
                                match result {
                                    Ok(v) => {
                                        // The server answers with the board topic; keep its id so a
                                        // later unpin targets the right item. `data` may be a JSON
                                        // object or a JSON string, depending on the endpoint.
                                        let data = match v.get("data") {
                                            Some(serde_json::Value::String(txt)) => {
                                                serde_json::from_str::<serde_json::Value>(txt)
                                                    .unwrap_or(serde_json::Value::Null)
                                            }
                                            Some(other) => other.clone(),
                                            None => serde_json::Value::Null,
                                        };
                                        let pick = |val: &serde_json::Value| {
                                            val.as_str()
                                                .map(str::to_string)
                                                .or_else(|| val.as_i64().map(|n| n.to_string()))
                                        };
                                        let topic = pick(&data)
                                            .or_else(|| data.pointer("/topic/id").and_then(pick))
                                            .or_else(|| data.pointer("/id").and_then(pick))
                                            .or_else(|| data.pointer("/topicId").and_then(pick))
                                            .unwrap_or_default();
                                        let _ = gui_tx_clone.send(GuiEvent::MessagePinResult {
                                            thread_id,
                                            msg_id: msg.id.clone(),
                                            pin,
                                            topic_id: topic,
                                            error: None,
                                        });
                                    }
                                    Err(e) => {
                                        let _ = gui_tx_clone.send(GuiEvent::MessagePinResult {
                                            thread_id,
                                            msg_id: msg.id.clone(),
                                            pin,
                                            topic_id: String::new(),
                                            error: Some(e.to_string()),
                                        });
                                    }
                                }
                            });
                        }
                        WorkerCmd::PinThread {
                            thread_id,
                            is_group,
                            pin,
                        } => {
                            let session_clone = session.clone();
                            tokio::spawn(async move {
                                let s = session_clone.lock().await.clone();
                                let _ = crate::chat::update_pinned_conversation(
                                    &s, &thread_id, is_group, pin,
                                )
                                .await;
                            });
                        }
                        WorkerCmd::MarkThreadUnread {
                            thread_id,
                            is_group,
                            unread,
                        } => {
                            let session_clone = session.clone();
                            tokio::spawn(async move {
                                let s = session_clone.lock().await.clone();
                                let _ =
                                    crate::chat::set_unread_mark(&s, &thread_id, is_group, unread)
                                        .await;
                            });
                        }
                        WorkerCmd::MuteThread {
                            thread_id,
                            is_group,
                            duration_sec,
                            mute,
                        } => {
                            let session_clone = session.clone();
                            let gui_tx_clone = gui_tx.clone();
                            let ctx_clone = egui_ctx.clone();
                            tokio::spawn(async move {
                                let s = session_clone.lock().await.clone();
                                let action_now = crate::login::unix_now() as i64;
                                let set_ok = match crate::chat::set_mute_conversation(
                                    &s,
                                    &thread_id,
                                    is_group,
                                    duration_sec,
                                    mute,
                                )
                                .await
                                {
                                    Ok(resp) => {
                                        if let Some(code) = resp_error_code(&resp) {
                                            let msg = format!(
                                                "Cập nhật thông báo thất bại (mã {code})"
                                            );
                                            crate::logger::log_error("gui::mute", &msg);
                                            let _ = gui_tx_clone
                                                .send(GuiEvent::StatusUpdate(msg));
                                            ctx_clone.request_repaint();
                                            false
                                        } else {
                                            true
                                        }
                                    }
                                    Err(err) => {
                                        let msg = format!("Cập nhật thông báo thất bại: {err}");
                                        crate::logger::log_error("gui::mute", &msg);
                                        let _ = gui_tx_clone.send(GuiEvent::StatusUpdate(msg));
                                        ctx_clone.request_repaint();
                                        false
                                    }
                                };
                                if let Ok(mute_resp) = crate::chat::get_mute_conversations(&s).await
                                {
                                    if resp_error_code(&mute_resp).is_none() && session_matches_active(&s) {
                                        let sync_now = crate::login::unix_now() as i64;
                                        if let Some(mut mute_map) = crate::unread::extract_mute_map(
                                            &mute_resp,
                                            sync_now,
                                        ) {
                                            if set_ok {
                                                crate::unread::reconcile_post_setmute_snapshot(
                                                    &mut mute_map,
                                                    &thread_id,
                                                    is_group,
                                                    mute,
                                                    duration_sec,
                                                    action_now,
                                                );
                                            }
                                            let _ = gui_tx_clone
                                                .send(GuiEvent::MuteSnapshotSynced(mute_map));
                                            ctx_clone.request_repaint();
                                        }
                                    }
                                }
                            });
                        }
                        WorkerCmd::HideThread {
                            thread_id,
                            is_group,
                            hide,
                        } => {
                            let session_clone = session.clone();
                            tokio::spawn(async move {
                                let s = session_clone.lock().await.clone();
                                let _ = crate::chat::set_hidden_conversation(
                                    &s, &thread_id, is_group, hide,
                                )
                                .await;
                            });
                        }
                        WorkerCmd::SetThreadVanish {
                            thread_id,
                            duration_sec,
                        } => {
                            // Vanish là local-only: không gọi server, chỉ persist SQLite + báo GUI
                            // để apply ngay vào thread đang hiển thị. Ghi vào BOTH DB:
                            // account DB (theo uin, nguồn thật cho sweep/hydrate) VÀ
                            // active `zalo_history.db` (worker sweep/hydrate đọc path này;
                            // chỉ ghi history DB thì sweep skip vì active DB không có
                            // setting → tin đủ hạn vẫn hiển thị, #1156). Lỗi persist
                            // chỉ log, GUI vẫn giữ trạng thái RAM.
                            let db_path = {
                                let s = session.lock().await;
                                let uin =
                                    s.login.as_ref().map(|l| l.uin.clone()).unwrap_or_default();
                                crate::store::db_path_for_account(&uin)
                            };
                            let now_sec = crate::login::unix_now();
                            let gui_tx_clone = gui_tx.clone();
                            let ctx_clone = egui_ctx.clone();
                            tokio::task::spawn_blocking(move || {
                                if let Ok(mut store) =
                                    crate::store::MessageStore::open(&db_path)
                                {
                                    if duration_sec > 0 {
                                        let _ = store.upsert_thread_vanish(
                                            &thread_id,
                                            duration_sec,
                                            now_sec,
                                        );
                                    } else {
                                        let _ = store
                                            .upsert_thread_vanish(&thread_id, 0, 0);
                                    }
                                }
                                let _ = gui_tx_clone.send(GuiEvent::VanishSettingChanged {
                                    thread_id,
                                    duration_sec,
                                    started_at_sec: if duration_sec > 0 {
                                        now_sec
                                    } else {
                                        0
                                    },
                                });
                                ctx_clone.request_repaint();
                            });
                        }
                        WorkerCmd::DeleteThread {
                            thread_id,
                            is_group,
                            last_cli_msg_id,
                        } => {
                            let session_clone = session.clone();
                            tokio::spawn(async move {
                                let s = session_clone.lock().await.clone();
                                let _ = crate::chat::delete_conversation(
                                    &s,
                                    &thread_id,
                                    is_group,
                                    &last_cli_msg_id,
                                )
                                .await;
                            });
                        }
                        WorkerCmd::LeaveGroup { group_id, silent } => {
                            let session_clone = session.clone();
                            let gui_tx_clone = gui_tx.clone();
                            let egui_ctx_clone = egui_ctx.clone();
                            let gid = group_id.clone();
                            tokio::spawn(async move {
                                let s = session_clone.lock().await.clone();
                                match crate::chat::leave_group(&s, &gid, silent).await {
                                    Ok(_) => {
                                        let _ = gui_tx_clone.send(GuiEvent::GroupLeft {
                                            group_id: gid.clone(),
                                            success: true,
                                            error: None,
                                        });
                                        egui_ctx_clone.request_repaint();
                                    }
                                    Err(e) => {
                                        let _ = gui_tx_clone.send(GuiEvent::GroupLeft {
                                            group_id: gid.clone(),
                                            success: false,
                                            error: Some(e.to_string()),
                                        });
                                        egui_ctx_clone.request_repaint();
                                    }
                                }
                            });
                        }
                        WorkerCmd::RequestQr | WorkerCmd::RequestQrForNewAccount => {
                            if let Some(rem) = qr_cooldown_remaining_secs() {
                                let _ = gui_tx.send(GuiEvent::LoginFailed(format!(
                                    "Zalo đang giới hạn tạo mã QR. Vui lòng đợi {rem} giây."
                                )));
                                continue;
                            }
                            if matches!(cmd, WorkerCmd::RequestQr)
                                && session_matches_active(&*session.lock().await)
                            {
                                continue;
                            }
                            abort_pending_login_tasks(
                                &mut current_qr_task,
                                &mut current_password_task,
                            ).await;
                            QR_LOGIN_ACTIVE.store(true, std::sync::atomic::Ordering::SeqCst);
                            crate::account_manager::set_active_uin("");
                            let session_clone = session.clone();
                            let poll_clone = poll_state.clone();
                            let gui_tx_clone = gui_tx.clone();
                            let ctx_clone = egui_ctx.clone();

                            let handle = tokio::spawn(async move {
                                struct QrAttempt;
                                impl Drop for QrAttempt {
                                    fn drop(&mut self) {
                                        QR_LOGIN_ACTIVE.store(false, std::sync::atomic::Ordering::SeqCst);
                                    }
                                }
                                let _attempt = QrAttempt;
                                let qr_t0 = std::time::Instant::now();
                                let _ = gui_tx_clone
                                    .send(GuiEvent::StatusUpdate("Đang xin mã QR mới…".into()));
                                ctx_clone.request_repaint();
                                let s_snap = {
                                    let mut s = session_clone.lock().await;
                                    s.logout();
                                    s.clone()
                                };
                                // A long poll / history load of the previous account can hold
                                // the poll state for minutes. Reset it in the background so the
                                // QR is requested right away; it is awaited before login applies.
                                let poll_reset = {
                                    let pc = poll_clone.clone();
                                    tokio::spawn(async move {
                                        *pc.lock().await = crate::chat::PollState::default();
                                    })
                                };
                                crate::logger::log_sync(&format!(
                                    "qr: session sẵn sàng sau {}ms",
                                    qr_t0.elapsed().as_millis()
                                ));
                                let q_res = crate::qr::request_qr(&s_snap, "vi").await;
                                crate::logger::log_sync(&format!(
                                    "qr: reqqr xong sau {}ms ({})",
                                    qr_t0.elapsed().as_millis(),
                                    if q_res.is_ok() { "ok" } else { "lỗi" }
                                ));

                                match q_res {
                                    Ok(q) => {
                                        let Some(img) = build_qr_color_image(&q) else {
                                            let _ = gui_tx_clone.send(GuiEvent::LoginFailed(
                                                "Không thể tạo ảnh mã QR từ phản hồi máy chủ".into(),
                                            ));
                                            ctx_clone.request_repaint();
                                            return;
                                        };
                                        let _ = gui_tx_clone.send(GuiEvent::QrReady {
                                            qr_login: q.clone(),
                                            qr_image: img,
                                        });
                                        ctx_clone.request_repaint();

                                        match crate::qr::wait_for_scan(&s_snap, &q).await {
                                            Ok(scanned) => {
                                                let scanned_name = scanned
                                                    .get("display_name")
                                                    .or_else(|| scanned.get("displayName"))
                                                    .and_then(|v| v.as_str())
                                                    .map(str::trim)
                                                    .unwrap_or_default()
                                                    .to_string();
                                                let scanned_avatar = scanned
                                                    .get("avatar")
                                                    .and_then(|v| v.as_str())
                                                    .map(str::trim)
                                                    .unwrap_or_default()
                                                    .to_string();
                                                let name = if scanned_name.is_empty() {
                                                    "Zalo User"
                                                } else {
                                                    scanned_name.as_str()
                                                };
                                                let _ =
                                                    gui_tx_clone.send(GuiEvent::QrScanned {
                                                        name: name.to_string(),
                                                    });
                                                ctx_clone.request_repaint();

                                                match crate::qr::confirm(&s_snap, &q).await {
                                                    Ok(resp) => {
                                                        let _ = poll_reset.await;
                                                        QR_LOGIN_ACTIVE.store(false, std::sync::atomic::Ordering::SeqCst);
                                                        bump_poll_reset_epoch();
                                                        let mut s = session_clone.lock().await;
                                                        if let Some(sek) =
                                                            crate::qr::extract_zpw_sek(&resp)
                                                        {
                                                            s.set_zpw_sek(sek);
                                                        }
                                                        if let Some(data) = resp.get("data") {
                                                            crate::login::apply_login_config(
                                                                &mut s, data,
                                                            );
                                                        }
                                                        let _ = s.save_to_file("session.json");

                                                        if let Ok(info) =
                                                            crate::login::get_login_info(&s).await
                                                        {
                                                            if let Some(cfg) = info.get("data") {
                                                                crate::login::apply_login_config(
                                                                    &mut s, cfg,
                                                                );
                                                                s.apply_server_info(cfg);
                                                            }
                                                        }
                                                        let _ = s.sync_profile_me().await;
                                                        // name; the scan result already named the
                                                        // account, so keep it rather than leaving
                                                        // the account labelled by its id.
                                                        if let Some(ref mut li) = s.login {
                                                            if li.display_name.trim().is_empty() {
                                                                li.display_name = scanned_name.clone();
                                                            }
                                                            if li.avatar.trim().is_empty() {
                                                                li.avatar = scanned_avatar.clone();
                                                            }
                                                        }
                                                        let _ = s.save_to_file("session.json");

                                                        let uin = s
                                                            .login
                                                            .as_ref()
                                                            .map(|l| l.uin.clone())
                                                            .unwrap_or_default();
                                                        crate::account_manager::set_active_uin(&uin);
                                                        crate::history_sync::reset_for_account_switch();
                                                        if let Ok(mut kt) = KNOWN_THREADS.lock() {
                                                            kt.clear();
                                                        }
                                                        // Best effort: list the account in the
                                                        // account menu before its first switch.
                                                        let _ = crate::account_manager::save_current_account_snapshot(&uin);
                                                        crate::background_accounts::request_reconcile();
                                                        let dname = s
                                                            .login
                                                            .as_ref()
                                                            .map(|l| l.display_name.clone())
                                                            .unwrap_or_default();
                                                        let u_ava = s
                                                            .login
                                                            .as_ref()
                                                            .map(|l| l.avatar.clone())
                                                            .filter(|a| !a.is_empty());
                                                        let _ = gui_tx_clone.send(
                                                            GuiEvent::LoginSuccess {
                                                                name: dname,
                                                                uin: uin.clone(),
                                                                avatar: u_ava,
                                                            },
                                                        );
                                                        ctx_clone.request_repaint();

                                                        let mut list: Vec<Thread> = Vec::new();
                                                        if let Ok(friends) =
                                                            crate::chat::get_friends(&s).await
                                                        {
                                                            for ft in friends {
                                                                if let Some(ex) = list
                                                                    .iter_mut()
                                                                    .find(|t| t.id == ft.id)
                                                                {
                                                                    crate::chat::adopt_thread_name(
                                                                        ex,
                                                                        ft.name,
                                                                        ft.presentation.contact_name,
                                                                    );
                                                                    if crate::chat::should_replace_avatar(
                                                                        ex.avatar.as_deref(),
                                                                        ft.avatar.as_deref(),
                                                                    ) {
                                                                        ex.avatar = ft.avatar;
                                                                    }
                                                                    ex.is_group =
                                                                        ex.is_group || ft.is_group;
                                                                } else {
                                                                    list.push(ft);
                                                                }
                                                            }
                                                        }
                                                        if let Ok(groups) =
                                                            crate::chat::get_groups(&s).await
                                                        {
                                                            for gt in groups {
                                                                if let Some(ex) = list
                                                                    .iter_mut()
                                                                    .find(|t| t.id == gt.id)
                                                                {
                                                                    if !gt.name.is_empty() {
                                                                        ex.name = gt.name;
                                                                    }
                                                                    if crate::chat::should_replace_avatar(
                                                                        ex.avatar.as_deref(),
                                                                        gt.avatar.as_deref(),
                                                                    ) {
                                                                        ex.avatar = gt.avatar;
                                                                    }
                                                                    ex.presentation.posting_restricted = gt.presentation.posting_restricted;
                                                                    ex.is_group = true;
                                                                } else {
                                                                    list.push(gt);
                                                                }
                                                            }
                                                        }
                                                        let db_path = crate::store::db_path_for_account(&uin);
                                                        crate::store::load_history_into_threads(
                                                            &db_path,
                                                            &mut list,
                                                            crate::store::MessageStore::PRELOAD_MSGS,
                                                        );
                                                        {
                                                            let mut ps = poll_clone.lock().await;
                                                            let _ = crate::chat::poll_new_messages(
                                                                &s, &mut ps, &mut list,
                                                            )
                                                            .await;
                                                        }
                                                        sync_mute_snapshot_for_session(
                                                            &s,
                                                            &mut list,
                                                            &gui_tx_clone,
                                                        )
                                                        .await;
                                                        if let Ok(pinned_resp) = crate::chat::get_pinned(&s).await {
                                                            let pids = crate::chat::parse_pinned_conversations(&pinned_resp);
                                                            crate::chat::apply_pinned_threads(&mut list, &pids);
                                                            let _ = gui_tx_clone.send(GuiEvent::PinnedSnapshotSynced(pids));
                                                        }
                                                        match crate::chat::get_hidden_conversations(&s).await {
                                                            Ok((pin_md5, hidden)) => {
                                                                // Server trả id thô + cờ is_group; id nhóm trong ZepLao
                                                                // có thể mang tiền tố (g…/group_…), nên so theo id đã bỏ tiền tố.
                                                                let strip = |x: &str| {
                                                                    x.trim_start_matches("group_")
                                                                        .trim_start_matches('g')
                                                                        .trim_start_matches('G')
                                                                        .to_string()
                                                                };
                                                                let mut ids: Vec<String> = Vec::new();
                                                                for (hid, hgroup) in &hidden {
                                                                    let mut matched = false;
                                                                    for t in list.iter_mut() {
                                                                        let same = if *hgroup {
                                                                            t.is_group && strip(&t.id) == strip(hid)
                                                                        } else {
                                                                            !t.is_group && t.id == *hid
                                                                        };
                                                                        if same {
                                                                            t.presentation.hidden = true;
                                                                            ids.push(t.id.clone());
                                                                            matched = true;
                                                                        }
                                                                    }
                                                                    if !matched {
                                                                        ids.push(hid.clone());
                                                                    }
                                                                }
                                                                let _ = gui_tx_clone.send(GuiEvent::ZaloHiddenSynced {
                                                                    pin_md5,
                                                                    thread_ids: ids,
                                                                });
                                                            }
                                                            Err(e) => crate::logger::log_sync(&format!("hiddenconvers lỗi: {e}")),
                                                        }
                                                        let sync_snapshot = list.clone();
                                                        if session_matches_active(&s) {
                                                            let _ = gui_tx_clone
                                                                .send(GuiEvent::ThreadsUpdated(list));
                                                            ctx_clone.request_repaint();

                                                            // Automatically sync Cloud/Group messages upon login without spamming phone prompt (#73)
                                                            if let Some(wtx) = WORKER_TX.get() {
                                                                let _ = wtx.send(
                                                                    WorkerCmd::SyncPhoneMessages {
                                                                        threads: sync_snapshot,
                                                                        send_phone_prompt: false,
                                                                    },
                                                                );
                                                            }
                                                        }

                                                        let s_kw = s.clone();
                                                        let tx_kw = gui_tx_clone.clone();
                                                        let ctx_kw = ctx_clone.clone();
                                                        tokio::spawn(async move {
                                                            if let Ok(kws) = crate::chat::fetch_sticker_suggest_keywords(&s_kw).await {
                                                                if !kws.is_empty() {
                                                                    let _ = tx_kw.send(GuiEvent::StickerSuggestKeywordsLoaded(kws));
                                                                    ctx_kw.request_repaint();
                                                                }
                                                            }
                                                        });
                                                    }
                                                    Err(e) => {
                                                        let _ = gui_tx_clone.send(GuiEvent::LoginFailed(
                                                            format!("Xác nhận đăng nhập QR thất bại: {e}"),
                                                        ));
                                                        ctx_clone.request_repaint();
                                                    }
                                                }
                                            }
                                            Err(e) => {
                                                let _ = gui_tx_clone.send(GuiEvent::LoginFailed(
                                                    format!("Quét QR thất bại hoặc hết hạn: {e}"),
                                                ));
                                                ctx_clone.request_repaint();
                                            }
                                        }
                                    }
                                    Err(e) => {
                                        let err_str = e.to_string();
                                        if let Some(secs) = crate::qr::parse_rate_limit_wait_secs(&err_str) {
                                            set_qr_cooldown(secs);
                                        }
                                        let _ = gui_tx_clone
                                            .send(GuiEvent::LoginFailed(err_str));
                                        ctx_clone.request_repaint();
                                    }
                                }
                            });
                            current_qr_task = Some(handle);
                        }
                        ref cmd @ (WorkerCmd::RefreshThreads | WorkerCmd::RefreshThreadsManual) => {
                            let manual = matches!(cmd, WorkerCmd::RefreshThreadsManual);
                            let session_clone = session.clone();
                            let poll_clone = poll_state.clone();
                            let gui_tx_clone = gui_tx.clone();
                            let ctx_clone = egui_ctx.clone();
                            tokio::spawn(async move {
                                let mut s = session_clone.lock().await.clone();
                                if s.login.as_ref().is_some_and(|login| {
                                    login.uin == crate::account_manager::active_uin()
                                }) {
                                    if renew_active_session(&session_clone, false).await {
                                        s = session_clone.lock().await.clone();
                                    }
                                    match s.session_status().await {
                                        crate::session::SessionStatus::Valid => {
                                            let mut current = session_clone.lock().await;
                                            if !same_worker_session(&current, &s) {
                                                return;
                                            }
                                            if current.is_expired_marked() {
                                                current.clear_expired();
                                                if let Err(error) = current.save_to_file("session.json")
                                                    .and_then(|()| crate::account_manager::refresh_session_snapshot(
                                                        &crate::account_manager::active_uin()
                                                    ).map(|_| ()))
                                                {
                                                    crate::logger::log_error("gui::session_save", &error.to_string());
                                                }
                                            }
                                            s.clear_expired();
                                        }
                                        crate::session::SessionStatus::Expired => {
                                            mark_gui_session_expired(
                                                &session_clone, &s, &gui_tx_clone,
                                                "Zalo đã từ chối phiên đăng nhập đã lưu",
                                            ).await;
                                            return;
                                        }
                                        crate::session::SessionStatus::Unreachable => {
                                            if !same_worker_session(&*session_clone.lock().await, &s) {
                                                return;
                                            }
                                            // Offline: keep the session, say so, and let the
                                            // next poll retry.
                                            crate::logger::log_error(
                                                "gui::refresh_threads",
                                                "không kết nối được máy chủ Zalo",
                                            );
                                            let _ = gui_tx_clone.send(GuiEvent::SessionUnreachable(
                                                "Không kết nối được máy chủ Zalo".into(),
                                            ));
                                            ctx_clone.request_repaint();
                                            return;
                                        }
                                    }
                                    if !session_matches_active(&s) {
                                        return;
                                    }
                                    if let Some((uid, name)) = s.sync_profile_me().await {
                                        if !session_matches_active(&s) {
                                            return;
                                        }
                                        // `s` is a snapshot: copy every synced profile field
                                        // back, or the avatar and phone never reach the
                                        // saved session and the account stays unlabelled.
                                        let synced = s.login.clone().unwrap_or_default();
                                        {
                                            let mut sl = session_clone.lock().await;
                                            if !same_worker_session(&sl, &s) {
                                                return;
                                            }
                                            if let Some(ref mut li) = sl.login {
                                                li.uin = uid.clone();
                                                if !name.is_empty() {
                                                    li.display_name = name.clone();
                                                }
                                                if !synced.avatar.is_empty() {
                                                    li.avatar = synced.avatar.clone();
                                                }
                                                if !synced.phone.is_empty() {
                                                    li.phone = synced.phone.clone();
                                                }
                                            }
                                            let _ = sl.save_to_file("session.json");
                                        }
                                        // An empty name must not blank the one already shown.
                                        let name = if name.is_empty() {
                                            synced.display_name.clone()
                                        } else {
                                            name
                                        };
                                        let u_ava = s
                                            .login
                                            .as_ref()
                                            .map(|l| l.avatar.clone())
                                            .filter(|a| !a.is_empty());
                                        let _ = gui_tx_clone.send(GuiEvent::LoginSuccess {
                                            name,
                                            uin: uid,
                                            avatar: u_ava,
                                        });
                                    }
                                    if !session_matches_active(&s) {
                                        return;
                                    }
                                    let _ = gui_tx_clone.send(GuiEvent::StatusUpdate(
                                        "⏳ Đang làm mới danh bạ & nhóm từ máy chủ Zalo (1/3)…".into(),
                                    ));
                                    ctx_clone.request_repaint();
                                    let refresh_uin = s
                                        .login
                                        .as_ref()
                                        .map(|l| l.uin.as_str())
                                        .unwrap_or_default()
                                        .to_string();
                                    let mut list = crate::chat::load_threads_cache_for(&refresh_uin);
                                    let mut errors = Vec::new();
                                    match crate::chat::get_friends(&s).await {
                                        Ok(friends) => {
                                            let _ = gui_tx_clone.send(GuiEvent::ContactsLoaded {
                                                uin: refresh_uin.clone(),
                                                ids: friends.iter().map(|friend| friend.id.clone()).collect(),
                                            });
                                            for ft in friends {
                                                if let Some(ex) = list.iter_mut().find(|t| t.id == ft.id) {
                                                    crate::chat::adopt_thread_name(
                                                        ex,
                                                        ft.name,
                                                        ft.presentation.contact_name,
                                                    );
                                                    if crate::chat::should_replace_avatar(
                                                        ex.avatar.as_deref(),
                                                        ft.avatar.as_deref(),
                                                    ) {
                                                        ex.avatar = ft.avatar;
                                                    }
                                                    ex.is_group = ex.is_group || ft.is_group;
                                                } else {
                                                    list.push(ft);
                                                }
                                            }
                                        }
                                        Err(e) => {
                                            crate::logger::log_error("gui::refresh_friends", &e.to_string());
                                            errors.push(format!("Danh bạ: {e}"));
                                        }
                                    }
                                    let _ = gui_tx_clone.send(GuiEvent::StatusUpdate(
                                        "⏳ Đang tải danh sách nhóm Zalo (2/3)…".into(),
                                    ));
                                    ctx_clone.request_repaint();
                                    match crate::chat::get_groups(&s).await {
                                        Ok(groups) => {
                                            for gt in groups {
                                                if let Some(ex) = list.iter_mut().find(|t| t.id == gt.id) {
                                                    if !gt.name.is_empty() {
                                                        ex.name = gt.name;
                                                    }
                                                    if crate::chat::should_replace_avatar(
                                                        ex.avatar.as_deref(),
                                                        gt.avatar.as_deref(),
                                                    ) {
                                                        ex.avatar = gt.avatar;
                                                    }
                                                    ex.presentation.posting_restricted = gt.presentation.posting_restricted;
                                                    ex.is_group = true;
                                                } else {
                                                    list.push(gt);
                                                }
                                            }
                                        }
                                        Err(e) => {
                                            crate::logger::log_error("gui::refresh_groups", &e.to_string());
                                            errors.push(format!("Nhóm: {e}"));
                                        }
                                    }
                                    let uin = s.login.as_ref().map(|l| l.uin.as_str()).unwrap_or_default();
                                    let db_path = crate::store::db_path_for_account(uin);
                                    crate::store::load_history_into_threads(
                                        &db_path,
                                        &mut list,
                                        crate::store::MessageStore::PRELOAD_MSGS,
                                    );
                                    let _ = gui_tx_clone.send(GuiEvent::StatusUpdate(
                                        format!("⏳ Đang làm mới tin nhắn cho {} hội thoại (3/3)…", list.len()),
                                    ));
                                    ctx_clone.request_repaint();
                                    let mut fresh_ps = crate::chat::PollState::default();
                                    if let Err(e) =
                                        crate::chat::poll_new_messages(&s, &mut fresh_ps, &mut list)
                                            .await
                                    {
                                        crate::logger::log_error("gui::refresh_poll", &e.to_string());
                                        errors.push(format!("Tin nhắn: {e}"));
                                    }
                                    {
                                        let mut ps = poll_clone.lock().await;
                                        *ps = fresh_ps;
                                    }
                                    sync_mute_snapshot_for_session(
                                        &s,
                                        &mut list,
                                        &gui_tx_clone,
                                    )
                                    .await;
                                    if let Ok(pinned_resp) = crate::chat::get_pinned(&s).await {
                                        let pids = crate::chat::parse_pinned_conversations(&pinned_resp);
                                        crate::chat::apply_pinned_threads(&mut list, &pids);
                                        let _ = gui_tx_clone.send(GuiEvent::PinnedSnapshotSynced(pids));
                                    }
                                    match crate::chat::get_hidden_conversations(&s).await {
                                        Ok((pin_md5, hidden)) => {
                                            for t in list.iter_mut() {
                                                if hidden.iter().any(|(id, _)| id == &t.id) {
                                                    t.presentation.hidden = true;
                                                }
                                            }
                                            let _ = gui_tx_clone.send(GuiEvent::ZaloHiddenSynced {
                                                pin_md5,
                                                thread_ids: hidden.into_iter().map(|(id, _)| id).collect(),
                                            });
                                        }
                                        Err(e) => crate::logger::log_sync(&format!("hiddenconvers lỗi: {e}")),
                                    }
                                    let total_msgs: usize =
                                        list.iter().map(|t| t.messages.len()).sum();
                                    let n_threads = list.len();
                                    if session_matches_active(&s) {
                                        let _ = gui_tx_clone.send(GuiEvent::ThreadsUpdated(list));
                                        let _ = gui_tx_clone.send(GuiEvent::RefreshFinished {
                                            threads: n_threads,
                                            messages: total_msgs,
                                            errors,
                                            manual,
                                        });
                                        ctx_clone.request_repaint();
                                    }
                                }
                            });
                        }
                        WorkerCmd::PollMessages { known_threads } => {
                            static IS_POLLING: std::sync::atomic::AtomicBool =
                                std::sync::atomic::AtomicBool::new(false);
                            if IS_POLLING.swap(true, std::sync::atomic::Ordering::SeqCst) {
                                continue;
                            }

                            let session_clone = session.clone();
                            let poll_clone = poll_state.clone();
                            let gui_tx_clone = gui_tx.clone();
                            let ctx_clone = egui_ctx.clone();
                            tokio::spawn(async move {
                                let s = session_clone.lock().await.clone();
                                let poll_epoch = crate::account_manager::account_epoch();
                                if s.login.is_some() && session_matches_active(&s) {
                                    let mut temp_threads: Vec<Thread> = known_threads
                                        .into_iter()
                                        .map(|(id, name, is_group)| Thread {
                                            presentation: Default::default(),
                                            unread: Default::default(),
                                            id,
                                            name,
                                            preview: String::new(),
                                            time: String::new(),
                                            avatar: None,
                                            is_group,
                                            messages: Vec::new(),
                                            vanish: None,
                                        })
                                        .collect();

                                    let mut poll_err: Option<anyhow::Error> = None;
                                    for _ in 0..3 {
                                        if !session_matches_active(&s)
                                            || crate::account_manager::account_epoch() != poll_epoch
                                        {
                                            break;
                                        }
                                        let poll_res = {
                                            let mut ps = poll_clone.lock().await;
                                            crate::chat::get_chat_from_polling(&s, &mut ps).await
                                        };
                                        match poll_res {
                                            Ok(lp_resp) => {
                                                crate::chat::merge_previews(
                                                    &mut temp_threads,
                                                    &lp_resp,
                                                );
                                                let data_node =
                                                    lp_resp.get("data").unwrap_or(&lp_resp);
                                                crate::unread::merge_read_points(
                                                    &mut temp_threads,
                                                    data_node,
                                                );
                                                let read_pts =
                                                    crate::unread::extract_read_points(data_node);
                                                if !read_pts.is_empty()
                                                    && session_matches_active(&s)
                                                {
                                                    let _ = gui_tx_clone.send(
                                                        GuiEvent::ReadPointsSynced(read_pts),
                                                    );
                                                    ctx_clone.request_repaint();
                                                }
                                                let sync_evs =
                                                    crate::chat::extract_mobile_sync_controls(
                                                        data_node,
                                                    );
                                                if !sync_evs.is_empty() {
                                                    let s_sync = s.clone();
                                                    let gui_tx_sync = gui_tx_clone.clone();
                                                    let ctx_sync = ctx_clone.clone();
                                                    tokio::spawn(async move {
                                                        handle_mobile_sync_controls(
                                                            sync_evs,
                                                            s_sync,
                                                            gui_tx_sync,
                                                            ctx_sync,
                                                            false,
                                                        )
                                                        .await;
                                                    });
                                                }
                                                let more = data_node
                                                    .get("more")
                                                    .and_then(serde_json::Value::as_i64)
                                                    .unwrap_or(0);
                                                let has_reset = data_node
                                                    .get("resetLastActionId")
                                                    .and_then(serde_json::Value::as_str)
                                                    .map(|r| r != "0" && !r.is_empty())
                                                    .unwrap_or(false);
                                                if more == 0 && !has_reset {
                                                    break;
                                                }
                                            }
                                            Err(e) => {
                                                poll_err = Some(e);
                                                break;
                                            }
                                        }
                                    }

                                    match poll_err {
                                        Some(e) => {
                                            if !session_matches_active(&s)
                                                || crate::account_manager::account_epoch() != poll_epoch
                                            {
                                                IS_POLLING.store(false, std::sync::atomic::Ordering::SeqCst);
                                                return;
                                            }
                                            if crate::session::SessionStatus::from_error(&e)
                                                == crate::session::SessionStatus::Expired
                                            {
                                                if s.session_status().await == crate::session::SessionStatus::Expired {
                                                    mark_gui_session_expired(
                                                        &session_clone, &s, &gui_tx_clone,
                                                        "Zalo đã từ chối phiên đăng nhập đã lưu",
                                                    ).await;
                                                }
                                            } else {
                                                // The session is untouched: report and retry on
                                                // the next poll instead of logging the user out.
                                                crate::logger::log_error(
                                                    "gui::poll_messages",
                                                    &e.to_string(),
                                                );
                                                let _ = gui_tx_clone.send(
                                                    GuiEvent::SessionUnreachable(e.to_string()),
                                                );
                                                ctx_clone.request_repaint();
                                            }
                                        }
                                        None => {
                                            if !session_matches_active(&s)
                                                || crate::account_manager::account_epoch() != poll_epoch
                                            {
                                                IS_POLLING.store(false, std::sync::atomic::Ordering::SeqCst);
                                                return;
                                            }
                                            temp_threads.retain(|t| !t.messages.is_empty());
                                            if !temp_threads.is_empty() {
                                                // Skip UI churn when nothing actually changed (#135:
                                                // every tick even with zero new messages).
                                                let fingerprint = |ts: &[Thread]| -> u64 {
                                                    use std::hash::{Hash, Hasher};
                                                    let mut h = std::collections::hash_map::DefaultHasher::new();
                                                    for th in ts {
                                                        th.id.hash(&mut h);
                                                        th.preview.hash(&mut h);
                                                        th.messages.len().hash(&mut h);
                                                        th.messages
                                                            .last()
                                                            .map(|m| m.id.clone())
                                                            .unwrap_or_default()
                                                            .hash(&mut h);
                                                        th.unread.last_seen_id.hash(&mut h);
                                                        th.unread.unread_ids.len().hash(&mut h);
                                                        th.unread.marked_unread.hash(&mut h);
                                                    }
                                                    h.finish()
                                                };
                                                static LAST_SENT: std::sync::Mutex<(u64, u64)> =
                                                    std::sync::Mutex::new((0, 0));
                                                let fp = fingerprint(&temp_threads);
                                                let is_fresh = match LAST_SENT.lock() {
                                                    Ok(mut g) => {
                                                        if *g == (poll_epoch, fp) {
                                                            false
                                                        } else {
                                                            *g = (poll_epoch, fp);
                                                            true
                                                        }
                                                    }
                                                    Err(_) => true,
                                                };
                                                if is_fresh && session_matches_active(&s) {
                                                    // Deliver polled messages to UI immediately without blocking on profile HTTP
                                                    let _ = gui_tx_clone
                                                        .send(GuiEvent::LiveThreadsUpdated(temp_threads.clone()));
                                                    ctx_clone.request_repaint();
                                                }
                                                let needs_resolve = temp_threads.iter().any(|t| {
                                                    !t.presentation.contact_name
                                                        && (t.name.is_empty()
                                                            || crate::chat::is_placeholder_thread_name(&t.name, &t.id)
                                                            || crate::chat::is_generic_thread_name(&t.name))
                                                });
                                                if needs_resolve {
                                                    crate::chat::resolve_thread_names(
                                                        &s,
                                                        &mut temp_threads,
                                                    )
                                                    .await;
                                                    if session_matches_active(&s)
                                                        && crate::account_manager::account_epoch() == poll_epoch
                                                    {
                                                        let _ = gui_tx_clone
                                                            .send(GuiEvent::ThreadsUpdated(temp_threads.clone()));
                                                        ctx_clone.request_repaint();
                                                    }
                                                }
                                                let rules = crate::api_mcp::load_autoreply_rules();
                                                if rules.iter().any(|r| r.enabled) {
                                                    for t in &temp_threads {
                                                        for m in &t.messages {
                                                            if !m.is_outgoing {
                                                                if let Some(matched) = crate::api_mcp::match_autoreply_rule(&rules, &m.text, t.is_group) {
                                                                    let reply_text = matched.reply_text;
                                                                    let client_id = crate::chat::next_client_message_id();
                                                                    let res = if t.is_group {
                                                                        crate::chat::send_group_message_with_client_id(&s, &t.id, &reply_text, client_id).await
                                                                    } else {
                                                                        crate::chat::send_message_with_client_id(&s, &t.id, &reply_text, client_id).await
                                                                    };
                                                                    if let Ok(resp) = res {
                                                                        if resp_error_code(&resp).is_none() {
                                                                            let msg_id = extract_msg_id(&resp);
                                                                            let _ = gui_tx_clone.send(GuiEvent::MessageSent {
                                                                                client_message_id: client_id.to_string(),
                                                                                thread_id: t.id.clone(),
                                                                                text: reply_text,
                                                                                msg_id,
                                                                            });
                                                                        }
                                                                    }
                                                                }
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                                IS_POLLING.store(false, std::sync::atomic::Ordering::SeqCst);
                            });
                        }
                        WorkerCmd::SyncHistory { threads } => {
                            use std::sync::atomic::Ordering;
                            if crate::history_sync::RUNNING.swap(true, Ordering::SeqCst) {
                                continue;
                            }
                            crate::history_sync::CANCEL.store(false, Ordering::Relaxed);
                            let session_clone = session.clone();
                            let gui_tx_clone = gui_tx.clone();
                            let ctx_clone = egui_ctx.clone();
                            tokio::spawn(async move {
                                let s = session_clone.lock().await.clone();
                                let uin = s
                                    .login
                                    .as_ref()
                                    .map(|l| l.uin.as_str())
                                    .unwrap_or_default()
                                    .to_string();
                                let total = threads.len();
                                let mut added = 0;
                                let mut errors = Vec::new();
                                let mut synced_threads = Vec::with_capacity(total);
                                for (i, (id, name, is_group)) in threads.into_iter().enumerate() {
                                    if crate::history_sync::CANCEL.load(Ordering::Relaxed) {
                                        break;
                                    }
                                    let _ = gui_tx_clone.send(GuiEvent::StatusUpdate(format!(
                                        "Đang đồng bộ {}/{total} · {name}",
                                        i + 1
                                    )));
                                    ctx_clone.request_repaint();
                                    let mut t = Thread {
                                        id,
                                        name,
                                        preview: String::new(),
                                        time: String::new(),
                                        avatar: None,
                                        is_group,
                                        messages: Vec::new(),
                                        ..Default::default()
                                    };
                                    match crate::history_sync::sync_thread(&s, &mut t).await {
                                        Ok(n) => {
                                            added += n;
                                            if !t.messages.is_empty() {
                                                synced_threads.push(t);
                                            }
                                        }
                                        Err(e) => errors.push(format!("{}: {e}", t.name)),
                                    }
                                }
                                let db_path = crate::store::db_path_for_account(&uin);
                                let uin_cache = uin.clone();
                                if let Ok(updated_threads) = tokio::task::spawn_blocking(move || {
                                    let mut updated_threads = crate::chat::load_threads_cache_for(&uin_cache);
                                    crate::store::load_history_into_threads(
                                        &db_path,
                                        &mut updated_threads,
                                        crate::store::MessageStore::PRELOAD_MSGS,
                                    );
                                    for synced in synced_threads {
                                        if let Some(existing) =
                                            updated_threads.iter_mut().find(|x| x.id == synced.id)
                                        {
                                            crate::chat::merge_thread_into(existing, synced, false);
                                        } else {
                                            updated_threads.push(synced);
                                        }
                                    }
                                    crate::chat::save_threads_cache_for(&uin_cache, &updated_threads);
                                    updated_threads
                                })
                                .await
                                {
                                    if session_matches_active(&s) {
                                        let _ = gui_tx_clone.send(GuiEvent::ThreadsUpdated(updated_threads));
                                    }
                                }
                                if session_matches_active(&s) {
                                    let _ = gui_tx_clone.send(GuiEvent::SyncFinished {
                                        added,
                                        errors,
                                        cancelled: crate::history_sync::CANCEL.load(Ordering::Relaxed),
                                    });
                                    ctx_clone.request_repaint();
                                }
                                crate::history_sync::RUNNING.store(false, Ordering::SeqCst);
                            });
                        }
                        WorkerCmd::LoadGroupHistory {
                            group_id,
                            is_group,
                            have,
                        } => {
                            let session_clone = session.clone();
                            let gui_tx_clone = gui_tx.clone();
                            let ctx_clone = egui_ctx.clone();
                            tokio::spawn(async move {
                                let s = session_clone.lock().await.clone();
                                let poll_epoch = crate::account_manager::account_epoch();
                                if s.login.is_some() && session_matches_active(&s) {
                                    let is_send2me = s
                                        .login
                                        .as_ref()
                                        .map(|l| !l.send2me_id.is_empty() && l.send2me_id == group_id)
                                        .unwrap_or(false);
                                    let t = Thread {
                                        presentation: Default::default(),
                                        unread: Default::default(),
                                        id: group_id.clone(),
                                        name: String::new(),
                                        preview: String::new(),
                                        time: String::new(),
                                        avatar: None,
                                        is_group: is_group && !is_send2me,
                                        messages: Vec::new(),
                                        vanish: None,
                                    };
                                    let mut t_list = vec![t];
                                    let uin = s.login.as_ref().map(|l| l.uin.as_str()).unwrap_or_default();
                                    let db_path = crate::store::db_path_for_account(uin);
                                    crate::store::load_history_into_threads(
                                        &db_path,
                                        &mut t_list,
                                        (have + 300).max(500),
                                    );
                                    let Some(mut t) =
                                        t_list.into_iter().find(|x| x.id == group_id)
                                    else {
                                        return;
                                    };
                                    if !is_group && !is_send2me {
                                        let mut one_list = vec![t.clone()];
                                        if let Ok(resp) = crate::chat::get_last_msgs(
                                            &s,
                                            std::slice::from_ref(&group_id),
                                        )
                                        .await
                                        {
                                            crate::chat::merge_previews(&mut one_list, &resp);
                                        }
                                        if let Ok(resp_all) =
                                            crate::chat::get_last_msgs(&s, &[]).await
                                        {
                                            crate::chat::merge_previews(&mut one_list, &resp_all);
                                        }
                                        if let Some(updated) =
                                            one_list.into_iter().find(|x| x.id == group_id)
                                        {
                                            t = updated;
                                        }
                                    }
                                    if is_group || is_send2me {
                                        let (mut has_more, mut is_old, mut server_cursor) =
                                            (false, false, None);
                                        if let Ok(cm_resp) = crate::chat::get_cloud_messages(
                                            &s,
                                            &group_id,
                                            "9223372036854775808",
                                            false,
                                            50,
                                        )
                                        .await
                                        {
                                            crate::chat::merge_group_history(&mut t, &cm_resp);
                                            (has_more, is_old, server_cursor) =
                                                crate::chat::parse_cloud_page_meta(&cm_resp);
                                        }
                                        if has_more {
                                            // Backfill up to 5 pages (250 messages) of older cloud history
                                            let mut cursor_id = t
                                                .messages
                                                .first()
                                                .map(|m| m.id.clone())
                                                .filter(|id| {
                                                    !id.is_empty()
                                                        && id.chars().all(|c| c.is_ascii_digit())
                                                })
                                                .or(server_cursor)
                                                .unwrap_or_else(|| "9223372036854775808".to_string());
                                            for page in 1..=5 {
                                                let prev_len = t.messages.len();
                                                let Ok(cm_old) = crate::chat::get_cloud_messages(
                                                    &s,
                                                    &group_id,
                                                    &cursor_id,
                                                    is_old,
                                                    50,
                                                )
                                                .await
                                                else {
                                                    break;
                                                };
                                                crate::chat::merge_group_history(&mut t, &cm_old);
                                                let new_len = t.messages.len();
                                                let _ = gui_tx_clone.send(GuiEvent::StatusUpdate(
                                                    format!(
                                                        "⏳ Đang đồng bộ lịch sử cũ (trang {page}/5 — {new_len} tin nhắn)…"
                                                    ),
                                                ));
                                                ctx_clone.request_repaint();
                                                let (more_after, next_is_old, resp_cursor) =
                                                    crate::chat::parse_cloud_page_meta(&cm_old);
                                                if new_len == prev_len
                                                    && !is_old
                                                    && next_is_old
                                                    && more_after
                                                {
                                                    is_old = true;
                                                    continue;
                                                }
                                                is_old = next_is_old;
                                                let next_cursor = resp_cursor.or_else(|| {
                                                    t.messages
                                                        .first()
                                                        .map(|m| m.id.clone())
                                                        .filter(|id| {
                                                            !id.is_empty()
                                                                && id
                                                                    .chars()
                                                                    .all(|c| c.is_ascii_digit())
                                                        })
                                                });
                                                let Some(nc) = next_cursor else {
                                                    break;
                                                };
                                                if !more_after
                                                    || nc == cursor_id
                                                    || new_len == prev_len
                                                {
                                                    break;
                                                }
                                                cursor_id = nc;
                                            }
                                        }
                                    }
                                    if is_group
                                        && !is_send2me
                                        && (crate::chat::is_generic_thread_name(&t.name)
                                            || t.avatar.as_deref().unwrap_or("").is_empty())
                                    {
                                        crate::chat::resolve_thread_names(
                                            &s,
                                            std::slice::from_mut(&mut t),
                                        )
                                        .await;
                                    }
                                    let cnt = t.messages.len();
                                    if !t.messages.is_empty() || !t.name.is_empty() {
                                        let uin = s.login.as_ref().map(|l| l.uin.as_str()).unwrap_or_default();
                                        let db_path = crate::store::db_path_for_account(uin);
                                        if let Ok(mut store) =
                                            crate::store::MessageStore::open(&db_path)
                                        {
                                            let _ = crate::store::persist_threads(
                                                &mut store,
                                                std::slice::from_ref(&t),
                                            );
                                        }
                                        if session_matches_active(&s)
                                            && crate::account_manager::account_epoch() == poll_epoch
                                        {
                                            let _ = gui_tx_clone.send(GuiEvent::ThreadsUpdated(vec![t]));
                                        }
                                    }
                                    if cnt <= have {
                                        let _ = gui_tx_clone.send(GuiEvent::HistoryReachedStart(group_id.clone()));
                                    } else {
                                        let _ = gui_tx_clone.send(GuiEvent::StatusUpdate(format!(
                                            "✅ Đã tải thêm {} tin nhắn cũ ({cnt} tin trong hội thoại)",
                                            cnt.saturating_sub(have)
                                        )));
                                    }
                                    ctx_clone.request_repaint();
                                }
                            });
                        }
                        WorkerCmd::SendMessage {
                            mentions,
                            to_id,
                            text,
                            is_group,
                        } => {
                            let session_clone = session.clone();
                            let gui_tx_clone = gui_tx.clone();
                            let ctx_clone = egui_ctx.clone();
                            tokio::spawn(async move {
                                let s = session_clone.lock().await.clone();
                                let client_id = crate::chat::next_client_message_id();
                                if let Some(found_url) = crate::chat::extract_first_url(&text).filter(|_| mentions.is_empty()) {
                                    let meta = crate::chat::parse_link_metadata(&s, &found_url)
                                        .await
                                        .unwrap_or_else(|_| crate::chat::LinkMetadata {
                                            url: found_url.clone(),
                                            title: found_url.clone(),
                                            desc: String::new(),
                                            thumb: String::new(),
                                            src: "Liên kết".into(),
                                        });
                                    let _ =
                                        gui_tx_clone.send(GuiEvent::LinkPreviewReady(meta.clone()));
                                    match crate::chat::send_link_message_with_client_id(
                                        &s, &to_id, &text, &meta, is_group, client_id)
                                    .await
                                    {
                                        Ok(resp) => {
                                            let msg_id = extract_msg_id(&resp);
                                            let now = crate::ui::clock();
                                            let final_id = if msg_id.is_empty() {
                                                format!("out_{client_id}")
                                            } else {
                                                msg_id
                                            };
                                            let msg = ChatMessage {
                                                id: final_id,
                                                client_message_id: client_id.to_string(),
                                                sender: "Tôi".into(),
                                                text,
                                                time: now,
                                                is_outgoing: true,
                                                ts: (crate::login::unix_now() * 1000) as i64,
                                                delivery: crate::message_model::DeliveryState::ServerAccepted,
                                                link_url: Some(meta.url),
                                                link_title: if meta.title.is_empty() {
                                                    None
                                                } else {
                                                    Some(meta.title)
                                                },
                                                link_desc: if meta.desc.is_empty() {
                                                    None
                                                } else {
                                                    Some(meta.desc)
                                                },
                                                link_thumb: if meta.thumb.is_empty() {
                                                    None
                                                } else {
                                                    Some(meta.thumb)
                                                },
                                                link_src: if meta.src.is_empty() {
                                                    None
                                                } else {
                                                    Some(meta.src)
                                                },
                                                ..Default::default()
                                            };
                                            let _ = gui_tx_clone.send(GuiEvent::AttachmentSent {
                                                thread_id: to_id,
                                                msg,
                                            });
                                            ctx_clone.request_repaint();
                                            return;
                                        }
                                        Err(e) => {
                                            let err_s = e.to_string();
                                            crate::logger::log_error("gui::send_link", &err_s);
                                            let _ = gui_tx_clone.send(GuiEvent::SendFailed {
                                                thread_id: to_id,
                                                text,
                                                error: err_s,
                                            });
                                            ctx_clone.request_repaint();
                                            return;
                                        }
                                    }
                                }

                                let res = if is_group {
                                    crate::chat::send_group_text(&s, &to_id, &text, client_id, &mentions).await
                                } else {
                                    crate::chat::send_message_with_client_id(&s, &to_id, &text, client_id).await
                                };
                                match res {
                                    Ok(resp) => {
                                        let msg_id = extract_msg_id(&resp);
                                        let _ = gui_tx_clone.send(GuiEvent::MessageSent {
                                            client_message_id: client_id.to_string(),
                                            thread_id: to_id,
                                            text,
                                            msg_id,
                                        });
                                        ctx_clone.request_repaint();
                                    }
                                    Err(e) => {
                                        let err_s = e.to_string();
                                        crate::logger::log_error("gui::send_message", &err_s);
                                        let _ = gui_tx_clone.send(GuiEvent::SendFailed {
                                            thread_id: to_id,
                                            text,
                                            error: err_s.clone(),
                                        });
                                        if crate::session::SessionStatus::from_error(&e)
                                            == crate::session::SessionStatus::Expired
                                            && session_matches_active(&s)
                                            && s.session_status().await == crate::session::SessionStatus::Expired
                                        {
                                            mark_gui_session_expired(
                                                &session_clone, &s, &gui_tx_clone,
                                                "Zalo đã từ chối phiên đăng nhập đã lưu",
                                            ).await;
                                        }
                                        ctx_clone.request_repaint();
                                    }
                                }
                            });
                        }
                        WorkerCmd::SendQuote {
                            mentions,
                            to_id,
                            text,
                            quoted,
                            is_group,
                        } => {
                            let session_clone = session.clone();
                            let gui_tx_clone = gui_tx.clone();
                            let ctx_clone = egui_ctx.clone();
                            tokio::spawn(async move {
                                let s = session_clone.lock().await.clone();
                                let client_id = crate::chat::next_client_message_id();
                                match crate::chat::send_quote_message_with_client_id(
                                    &s, &to_id, &text, &quoted, is_group, client_id, &mentions)
                                .await
                                {
                                    Ok(resp) => {
                                        let _ = gui_tx_clone.send(GuiEvent::QuoteSent {
                                            client_message_id: client_id.to_string(),
                                            thread_id: to_id,
                                            text,
                                            msg_id: extract_msg_id(&resp),
                                            quoted,
                                        });
                                    }
                                    Err(e) => {
                                        let err_s = e.to_string();
                                        crate::logger::log_error("gui::send_quote", &err_s);
                                        let _ = gui_tx_clone.send(GuiEvent::SendFailed {
                                            thread_id: to_id,
                                            text,
                                            error: err_s,
                                        });
                                    }
                                }
                                ctx_clone.request_repaint();
                            });
                        }
                        WorkerCmd::Forward {
                            target_id,
                            target_is_group,
                            msg,
                            target_name,
                        } => {
                            let session_clone = session.clone();
                            let gui_tx_clone = gui_tx.clone();
                            let ctx_clone = egui_ctx.clone();
                            tokio::spawn(async move {
                                let s = session_clone.lock().await.clone();
                                let client_id = crate::chat::next_client_message_id();
                                let res = crate::chat::forward_message_with_client_id(
                                    &s,
                                    &target_id,
                                    target_is_group,
                                    &msg, client_id)
                                .await;
                                match res {
                                    Ok(resp) if resp_error_code(&resp).is_none() => {
                                        let msg_id = extract_msg_id(&resp);
                                        if let Some(sid) = msg.sticker_id.filter(|v| *v > 0) {
                                            let _ = gui_tx_clone.send(GuiEvent::StickerSent {
                                                client_message_id: client_id.to_string(),
                                                thread_id: target_id.clone(),
                                                msg_id,
                                                sticker_id: sid,
                                                cate_id: msg.sticker_cate_id.unwrap_or(0),
                                                sticker_type: msg.sticker_type.unwrap_or(7),
                                            });
                                        } else if msg.link_url.is_some() {
                                            let clean_text = if let Some(stripped) = msg.text.strip_prefix("[Đã thu hồi] ") {
                                                stripped
                                            } else {
                                                &msg.text
                                            };
                                            let out_msg = ChatMessage {
                                                id: if msg_id.is_empty() { format!("out_{client_id}") } else { msg_id },
                                                client_message_id: client_id.to_string(),
                                                sender: "Tôi".into(),
                                                text: clean_text.to_string(),
                                                time: crate::ui::clock(),
                                                is_outgoing: true,
                                                ts: (crate::login::unix_now() * 1000) as i64,
                                                delivery: crate::message_model::DeliveryState::ServerAccepted,
                                                link_url: msg.link_url.clone(),
                                                link_thumb: msg.link_thumb.clone(),
                                                link_src: msg.link_src.clone(),
                                                ..Default::default()
                                            };
                                            let _ = gui_tx_clone.send(GuiEvent::AttachmentSent {
                                                thread_id: target_id.clone(),
                                                msg: out_msg,
                                            });
                                        } else {
                                            let clean_text = if let Some(stripped) = msg.text.strip_prefix("[Đã thu hồi] ") {
                                                stripped
                                            } else {
                                                &msg.text
                                            };
                                            let _ = gui_tx_clone.send(GuiEvent::MessageSent {
                                                client_message_id: client_id.to_string(),
                                                thread_id: target_id.clone(),
                                                text: clean_text.to_string(),
                                                msg_id,
                                            });
                                        }
                                        let _ = gui_tx_clone.send(GuiEvent::ForwardFinished {
                                            target_name: target_name.clone(),
                                            error: None,
                                        });
                                    }
                                    Ok(resp) => {
                                        let err_s = format!(
                                            "server error {}",
                                            resp_error_code(&resp).unwrap_or(0)
                                        );
                                        crate::logger::log_error("gui::forward", &err_s);
                                        let _ = gui_tx_clone.send(GuiEvent::ForwardFinished {
                                            target_name,
                                            error: Some(err_s),
                                        });
                                    }
                                    Err(e) => {
                                        let err_s = e.to_string();
                                        crate::logger::log_error("gui::forward", &err_s);
                                        let _ = gui_tx_clone.send(GuiEvent::ForwardFinished {
                                            target_name,
                                            error: Some(err_s),
                                        });
                                    }
                                }
                                ctx_clone.request_repaint();
                            });
                        }
                        WorkerCmd::React {
                            to_id,
                            is_group,
                            msg,
                            reaction,
                        } => {
                            let session_clone = session.clone();
                            let gui_tx_clone = gui_tx.clone();
                            let ctx_clone = egui_ctx.clone();
                            tokio::spawn(async move {
                                let s = session_clone.lock().await.clone();
                                let res = crate::chat::send_reaction(
                                    &s, &to_id, is_group, &msg, &reaction,
                                )
                                .await;
                                match res {
                                    Ok(resp) if resp_error_code(&resp).is_none() => {
                                        let _ = gui_tx_clone.send(GuiEvent::Reacted {
                                            thread_id: to_id,
                                            msg_id: msg.id.clone(),
                                            ts: msg.ts,
                                            reaction,
                                        });
                                    }
                                    Ok(resp) => {
                                        let err_s = format!(
                                            "server error {}",
                                            resp_error_code(&resp).unwrap_or(0)
                                        );
                                        crate::logger::log_error("gui::react", &err_s);
                                        let _ = gui_tx_clone.send(GuiEvent::StatusUpdate(format!(
                                            "Thả cảm xúc thất bại: {err_s}"
                                        )));
                                    }
                                    Err(e) => {
                                        crate::logger::log_error("gui::react", &e.to_string());
                                        let _ = gui_tx_clone.send(GuiEvent::StatusUpdate(format!(
                                            "Thả cảm xúc thất bại: {e}"
                                        )));
                                    }
                                }
                                ctx_clone.request_repaint();
                            });
                        }
                        WorkerCmd::DeleteForMe {
                            to_id,
                            is_group,
                            msg,
                        } => {
                            let session_clone = session.clone();
                            let gui_tx_clone = gui_tx.clone();
                            let ctx_clone = egui_ctx.clone();
                            tokio::spawn(async move {
                                let s = session_clone.lock().await.clone();
                                let local_only = msg.id.is_empty()
                                    || msg.id.starts_with("out_")
                                    || msg.id.starts_with("local_");
                                let res: anyhow::Result<serde_json::Value> = if local_only {
                                    Ok(serde_json::json!({}))
                                } else {
                                    crate::chat::delete_message_for_me(&s, &to_id, is_group, &msg)
                                        .await
                                };
                                match res {
                                    Ok(resp) if resp_error_code(&resp).is_none() => {
                                        let uin = s.login.as_ref().map(|l| l.uin.as_str()).unwrap_or_default();
                                        let db_path = crate::store::db_path_for_account(uin);
                                        let (tid, mid, ts) =
                                            (to_id.clone(), msg.id.clone(), msg.ts);
                                        let _ = tokio::task::spawn_blocking(move || {
                                            if let Ok(mut store) =
                                                crate::store::MessageStore::open(&db_path)
                                            {
                                                let _ = store.delete_message(&tid, &mid, ts);
                                            }
                                        })
                                        .await;
                                        if session_matches_active(&s) {
                                            let _ = gui_tx_clone.send(GuiEvent::MessageDeleted {
                                                thread_id: to_id,
                                                msg_id: msg.id.clone(),
                                                ts: msg.ts,
                                            });
                                        }
                                    }
                                    Ok(resp) => {
                                        let err_s = format!(
                                            "server error {}",
                                            resp_error_code(&resp).unwrap_or(0)
                                        );
                                        crate::logger::log_error("gui::delete", &err_s);
                                        let _ = gui_tx_clone.send(GuiEvent::StatusUpdate(format!(
                                            "Xóa tin nhắn thất bại: {err_s}"
                                        )));
                                    }
                                    Err(e) => {
                                        crate::logger::log_error("gui::delete", &e.to_string());
                                        let _ = gui_tx_clone.send(GuiEvent::StatusUpdate(format!(
                                            "Xóa tin nhắn thất bại: {e}"
                                        )));
                                    }
                                }
                                ctx_clone.request_repaint();
                            });
                        }
                        WorkerCmd::RecallMessage {
                            to_id,
                            is_group,
                            msg,
                        } => {
                            let session_clone = session.clone();
                            let gui_tx_clone = gui_tx.clone();
                            let ctx_clone = egui_ctx.clone();
                            tokio::spawn(async move {
                                let s = session_clone.lock().await.clone();
                                let local_only = msg.id.is_empty()
                                    || msg.id.starts_with("out_")
                                    || msg.id.starts_with("local_");
                                if local_only {
                                    let _ = gui_tx_clone.send(GuiEvent::StatusUpdate(
                                        "Không thể thu hồi: tin nhắn chưa có mã máy chủ, vui lòng thử lại sau vài giây"
                                            .into(),
                                    ));
                                    ctx_clone.request_repaint();
                                    return;
                                }
                                match crate::chat::recall_message(&s, &to_id, is_group, &msg).await
                                {
                                    Ok(resp) if resp_error_code(&resp).is_none() => {
                                        let _ = gui_tx_clone.send(GuiEvent::MessageRecalled {
                                            thread_id: to_id,
                                            msg_id: msg.id.clone(),
                                            ts: msg.ts,
                                        });
                                    }
                                    Ok(resp) => {
                                        let err_s = format!(
                                            "server error {}",
                                            resp_error_code(&resp).unwrap_or(-1)
                                        );
                                        crate::logger::log_error("gui::recall", &err_s);
                                        let _ = gui_tx_clone.send(GuiEvent::StatusUpdate(format!(
                                            "Thu hồi thất bại trên máy chủ: {err_s}"
                                        )));
                                    }
                                    Err(e) => {
                                        let err_s = e.to_string();
                                        crate::logger::log_error("gui::recall", &err_s);
                                        let _ = gui_tx_clone.send(GuiEvent::StatusUpdate(format!(
                                            "Thu hồi thất bại trên máy chủ: {err_s}"
                                        )));
                                    }
                                }
                                ctx_clone.request_repaint();
                            });
                        }
                        WorkerCmd::EditMessageCommit {
                            mentions,
                            to_id,
                            is_group,
                            old_msg,
                            new_text,
                        } => {
                            let session_clone = session.clone();
                            let gui_tx_clone = gui_tx.clone();
                            let ctx_clone = egui_ctx.clone();
                            tokio::spawn(async move {
                                let s = session_clone.lock().await.clone();
                                let old_id = old_msg.id.clone();
                                let old_text = old_msg.text.clone();
                                // 1. Recall tin cũ (local-only thì bỏ qua gọi mạng).
                                let local_only = old_id.is_empty()
                                    || old_id.starts_with("out_")
                                    || old_id.starts_with("local_");
                                if !local_only {
                                    let _ =
                                        crate::chat::recall_message(&s, &to_id, is_group, &old_msg)
                                            .await;
                                }
                                let client_id = crate::chat::next_client_message_id();
                                let res = if is_group {
                                    crate::chat::send_group_text(
                                        &s, &to_id, &new_text, client_id, &mentions,
                                    )
                                    .await
                                } else {
                                    crate::chat::send_message_with_client_id(
                                        &s, &to_id, &new_text, client_id,
                                    )
                                    .await
                                };
                                match res {
                                    Ok(resp) if resp_error_code(&resp).is_none() => {
                                        let msg_id = extract_msg_id(&resp);
                                        let final_id = if msg_id.is_empty() {
                                            format!("out_{client_id}")
                                        } else {
                                            msg_id
                                        };
                                        let _ = gui_tx_clone.send(GuiEvent::MessageEdited {
                                            thread_id: to_id,
                                            old_msg_id: old_id,
                                            old_text,
                                            new_text,
                                            new_msg_id: final_id,
                                            new_ts: (crate::login::unix_now() * 1000) as i64,
                                        });
                                    }
                                    Ok(resp) => {
                                        let err_s = format!(
                                            "server error {}",
                                            resp_error_code(&resp).unwrap_or(0)
                                        );
                                        crate::logger::log_error("gui::edit", &err_s);
                                        let _ = gui_tx_clone.send(GuiEvent::StatusUpdate(format!(
                                            "Sửa tin nhắn thất bại: {err_s}"
                                        )));
                                    }
                                    Err(e) => {
                                        crate::logger::log_error("gui::edit", &e.to_string());
                                        let _ = gui_tx_clone.send(GuiEvent::StatusUpdate(format!(
                                            "Sửa tin nhắn thất bại: {e}"
                                        )));
                                    }
                                }
                                ctx_clone.request_repaint();
                            });
                        }
                        WorkerCmd::SendSticker {
                            to_id,
                            sticker_id,
                            cate_id,
                            sticker_type,
                            is_group,
                        } => {
                            let session_clone = session.clone();
                            let gui_tx_clone = gui_tx.clone();
                            let ctx_clone = egui_ctx.clone();
                            if cate_id == AMI_FAT_CAT_CATE_ID {
                                if let Some((_lbl, png_bytes, gif_bytes)) =
                                    get_ami_fat_cat_gif(sticker_id)
                                {
                                    tokio::spawn(async move {
                                        let idx = sticker_id.saturating_sub(999000);
                                        let gif_path =
                                            crate::account_manager::ensure_media_cache_dir()
                                                .join(format!("ami_fat_cat_{idx:02}.gif"));
                                        if !gif_path.exists() {
                                            let _ = std::fs::write(&gif_path, gif_bytes);
                                        }
                                        let key = format!("stk_{cate_id}_{sticker_id}");
                                        if let Ok(dyn_img) = image::load_from_memory(png_bytes) {
                                            let rgba = dyn_img.to_rgba8();
                                            let size =
                                                [rgba.width() as usize, rgba.height() as usize];
                                            let pixels = rgba.as_flat_samples();
                                            let color_img =
                                                egui::ColorImage::from_rgba_unmultiplied(
                                                    size,
                                                    pixels.as_slice(),
                                                );
                                            let _ = gui_tx_clone
                                                .send(GuiEvent::StickerImageReady {
                                                    key,
                                                    image: color_img,
                                                });
                                        }
                                        let s = session_clone.lock().await.clone();
                                        let client_id = crate::chat::next_client_message_id();
                                        let ami_tag = format!("#ami_fat_cat_{idx:02}");
                                        match crate::chat::send_attachment(
                                            &s, &to_id, is_group, &gif_path, &ami_tag,
                                        )
                                        .await
                                        {
                                            Ok((_resp, cm)) => {
                                                let _ = gui_tx_clone.send(GuiEvent::StickerSent {
                                                    client_message_id: cm.client_message_id,
                                                    thread_id: to_id,
                                                    msg_id: cm.id,
                                                    sticker_id,
                                                    cate_id,
                                                    sticker_type,
                                                });
                                            }
                                            Err(e) => {
                                                let err_s = e.to_string();
                                                crate::logger::log_error(
                                                    "gui::send_ami_sticker",
                                                    &err_s,
                                                );
                                                let _ = gui_tx_clone.send(GuiEvent::StickerSent {
                                                    client_message_id: client_id.to_string(),
                                                    thread_id: to_id,
                                                    msg_id: format!("out_{client_id}"),
                                                    sticker_id,
                                                    cate_id,
                                                    sticker_type,
                                                });
                                            }
                                        }
                                        ctx_clone.request_repaint();
                                    });
                                    continue;
                                }
                            }
                            tokio::spawn(async move {
                                let s = session_clone.lock().await.clone();
                                let client_id = crate::chat::next_client_message_id();
                                let res = crate::chat::send_sticker_with_client_id(
                                    &s,
                                    &to_id,
                                    sticker_id,
                                    cate_id,
                                    sticker_type,
                                    is_group, client_id)
                                .await;
                                match res {
                                    Ok(resp) => {
                                        let msg_id = resp
                                            .get("data")
                                            .and_then(|d| d.get("msgId"))
                                            .and_then(|v| match v {
                                                serde_json::Value::String(s) => Some(s.clone()),
                                                serde_json::Value::Number(n) => Some(n.to_string()),
                                                _ => None,
                                            })
                                            .unwrap_or_default();
                                        let _ = gui_tx_clone.send(GuiEvent::StickerSent {
                                            client_message_id: client_id.to_string(),
                                            thread_id: to_id,
                                            msg_id,
                                            sticker_id,
                                            cate_id,
                                            sticker_type,
                                        });
                                        ctx_clone.request_repaint();
                                    }
                                    Err(e) => {
                                        let err_s = e.to_string();
                                        crate::logger::log_error("gui::send_sticker", &err_s);
                                        let _ = gui_tx_clone.send(GuiEvent::SendFailed {
                                            thread_id: to_id,
                                            text: String::new(),
                                            error: err_s.clone(),
                                        });
                                        if crate::session::SessionStatus::from_error(&e)
                                            == crate::session::SessionStatus::Expired
                                            && session_matches_active(&s)
                                            && s.session_status().await == crate::session::SessionStatus::Expired
                                        {
                                            mark_gui_session_expired(
                                                &session_clone, &s, &gui_tx_clone,
                                                "Zalo đã từ chối phiên đăng nhập đã lưu",
                                            ).await;
                                        }
                                        ctx_clone.request_repaint();
                                    }
                                }
                            });
                        }
                        WorkerCmd::OaQuickReply { uin, thread_id, is_group, message, action } => {
                            let session = session.clone();
                            let gui_tx = gui_tx.clone();
                            let ctx = egui_ctx.clone();
                            tokio::spawn(async move {
                                let result = async {
                                    let mut current = session.lock().await.clone();
                                    anyhow::ensure!(current.login.as_ref().is_some_and(|login| login.uin == uin),
                                        "Tài khoản đã thay đổi");
                                    let host = crate::login::resolve_zinstant_domain(&current).await?;
                                    {
                                        let mut active = session.lock().await;
                                        anyhow::ensure!(active.login.as_ref().is_some_and(|login| login.uin == uin),
                                            "Tài khoản đã thay đổi");
                                        if active.domains.zinstant != host {
                                            active.domains.zinstant = host;
                                            let _ = active.save_to_file("session.json");
                                        }
                                        current = active.clone();
                                    }
                                    crate::chat::send_oa_action_query(&current, &thread_id, is_group, &message, &action).await?;
                                    let card = message.oa_card.clone().filter(|_| action.hide_after).map(|mut card| {
                                        card.zinstant_buttons_hidden = Some(true);
                                        card
                                    });
                                    if let Some(card) = card.clone() {
                                        let db = crate::store::db_path_for_account(&uin);
                                        let id = message.id.clone();
                                        let _ = tokio::task::spawn_blocking(move || {
                                            if let Ok(store) = crate::store::MessageStore::open(&db) {
                                                let _ = store.update_message_oa_card(&id, &card);
                                            }
                                        }).await;
                                    }
                                    Ok::<_, anyhow::Error>(card)
                                }.await.map_err(|error| error.to_string());
                                let _ = gui_tx.send(GuiEvent::OaQuickReplyDone {
                                    uin, thread_id, msg_id: message.id, result,
                                });
                                ctx.request_repaint();
                            });
                        }
                        WorkerCmd::FetchZInstantCard {
                            msg_id,
                            url,
                            base_card,
                        } => {
                            let gui_tx_clone = gui_tx.clone();
                            let ctx_clone = egui_ctx.clone();
                            tokio::spawn(async move {
                                let fetched = if crate::chat::is_allowed_zinstant_url(&url) {
                                    fetch_and_parse_zinstant_card(&url, &base_card).await
                                } else {
                                    None
                                };
                                if let Some(card) = fetched {
                                    let uin = crate::account_manager::active_uin();
                                    let db_path = crate::store::db_path_for_account(&uin);
                                    let msg_id_db = msg_id.clone();
                                    let card_db = card.clone();
                                    let _ = tokio::task::spawn_blocking(move || {
                                        if let Ok(store) = crate::store::MessageStore::open(&db_path) {
                                            let _ = store.update_message_oa_card(&msg_id_db, &card_db);
                                        }
                                    })
                                    .await;
                                    let _ = gui_tx_clone.send(GuiEvent::ZInstantCardLoaded {
                                        msg_id,
                                        card,
                                    });
                                } else {
                                    let _ = gui_tx_clone.send(GuiEvent::StickerImageFailed {
                                        key: format!("zinst_{msg_id}"),
                                        permanent: false,
                                    });
                                }
                                ctx_clone.request_repaint();
                            });
                        }
                        WorkerCmd::FetchStickerImage { key, url } => {
                            let session_clone = session.clone();
                            let gui_tx_clone = gui_tx.clone();
                            let ctx_clone = egui_ctx.clone();
                            let decode_sem = media_decode_sem.clone();
                            let fetch_sem = media_fetch_sem.clone();
                            if key.starts_with("stk_99901_") {
                                if let Some(sid) = key
                                    .strip_prefix("stk_99901_")
                                    .and_then(|s| s.parse::<u64>().ok())
                                {
                                    if let Some((_lbl, png_bytes, _gif)) = get_ami_fat_cat_gif(sid)
                                    {
                                        if let Ok(dyn_img) = image::load_from_memory(png_bytes) {
                                            let rgba = dyn_img.to_rgba8();
                                            let size =
                                                [rgba.width() as usize, rgba.height() as usize];
                                            let pixels = rgba.as_flat_samples();
                                            let color_img =
                                                egui::ColorImage::from_rgba_unmultiplied(
                                                    size,
                                                    pixels.as_slice(),
                                                );
                                            let _ = gui_tx.send(GuiEvent::StickerImageReady {
                                                key,
                                                image: color_img,
                                            });
                                            egui_ctx.request_repaint();
                                        }
                                        continue;
                                    }
                                }
                            }
                            tokio::spawn(async move {
                                let sent_photo = url.starts_with("sent-photo://");
                                let copying = key.starts_with("copy_photo_");
                                let cache_dir = if (copying || key.starts_with("hd_")) && !sent_photo {
                                    crate::storage_manager::ensure_media_category_dir(
                                        &crate::account_manager::active_uin(),
                                        crate::storage_manager::MediaCategory::Photos,
                                    )
                                } else {
                                    crate::account_manager::ensure_media_cache_dir()
                                };
                                let cache_key = if sent_photo {
                                    crate::gui::thumb_cache_key(&url)
                                } else if copying {
                                    format!("hd_{}", crate::crypto::md5_hex(&url))
                                } else {
                                    key.clone()
                                };
                                let cache_path = cache_dir.join(format!("{cache_key}.png"));

                                let (bytes_opt, from_network, permanent_fail, decode_hint) =
                                    if let Ok(disk_bytes) = std::fs::read(&cache_path) {
                                        (Some(disk_bytes), false, false, url.clone())
                                    } else if url.starts_with("sent-photo://") {
                                        (None, false, true, url.clone())
                                    } else if !url.starts_with("http://")
                                        && !url.starts_with("https://")
                                    {
                                        let file_path = url.strip_prefix("local://").unwrap_or(&url);
                                        (std::fs::read(file_path).ok(), false, false, url.clone())
                                    } else {
                                        let Ok(_fetch_permit) = fetch_sem.acquire_owned().await else {
                                            return;
                                        };
                                        let client = { session_clone.lock().await.clone().http };
                                        let fetch_url = crate::store::jxl_to_jpg_url(&url);
                                        let photo_preview = key.starts_with("thumb_");
                                        let log_response = |status: reqwest::StatusCode| {
                                            if photo_preview {
                                                crate::logger::log_sync(&format!(
                                                    "image preview request failed: HTTP {}",
                                                    status.as_u16()
                                                ));
                                            }
                                        };
                                        let mut permanent = false;
                                        let mut hint = fetch_url.clone();
                                        let mut body = match client
                                            .get(&fetch_url)
                                            .timeout(std::time::Duration::from_secs(12))
                                            .header("Accept", "image/avif,image/webp,image/apng,image/*,*/*;q=0.8")
                                            .header("Referer", "https://chat.zalo.me/")
                                            .send()
                                            .await
                                        {
                                            Ok(resp) if resp.status().is_success() => {
                                                resp.bytes().await.ok()
                                            }
                                            Ok(resp) => {
                                                log_response(resp.status());
                                                if matches!(resp.status().as_u16(), 403 | 404 | 410) {
                                                    permanent = true;
                                                }
                                                None
                                            }
                                            Err(err) => {
                                                if photo_preview {
                                                    crate::logger::log_sync(if err.is_timeout() {
                                                        "image preview request timed out"
                                                    } else {
                                                        "image preview request failed before HTTP response"
                                                    });
                                                }
                                                None
                                            }
                                        };
                                        if body.is_none() && fetch_url != url {
                                            hint = url.clone();
                                            body = match client
                                                .get(&url)
                                                .timeout(std::time::Duration::from_secs(12))
                                                .header("Accept", "image/avif,image/webp,image/apng,image/*,*/*;q=0.8")
                                                .header("Referer", "https://chat.zalo.me/")
                                                .send()
                                                .await
                                            {
                                                Ok(resp) if resp.status().is_success() => {
                                                    permanent = false;
                                                    resp.bytes().await.ok()
                                                }
                                                Ok(resp) => {
                                                    log_response(resp.status());
                                                    if !matches!(resp.status().as_u16(), 403 | 404 | 410) {
                                                        permanent = false;
                                                    }
                                                    None
                                                }
                                                Err(_) => {
                                                    permanent = false;
                                                    None
                                                }
                                            };
                                        }
                                        (body.map(|b| b.to_vec()), true, permanent, hint)
                                    };
                                let Some(bytes) = bytes_opt else {
                                    let _ = gui_tx_clone.send(GuiEvent::StickerImageFailed {
                                        key,
                                        permanent: permanent_fail,
                                    });
                                    ctx_clone.request_repaint();
                                    return;
                                };

                                let Ok(_decode_permit) = decode_sem.acquire_owned().await else {
                                    return;
                                };
                                let _ = tokio::task::spawn_blocking(move || {
                                    let _permit_guard = _decode_permit;
                                    if looks_like_svg(&bytes) {
                                        // SVG không decode được bằng image crate: fail vĩnh viễn,
                                        // không xoá cache, bubble hiển thị link fallback (#5508).
                                        let _ = gui_tx_clone.send(GuiEvent::StickerImageFailed {
                                            key,
                                            permanent: true,
                                        });
                                        ctx_clone.request_repaint();
                                        return;
                                    }
                                    let decoded = decode_image_with_fallback(&bytes, &decode_hint);
                                    let Some((mut dyn_img, transcoded_png)) = decoded else {
                                        if key.starts_with("thumb_") {
                                            crate::logger::log_sync("image preview decode failed");
                                        }
                                        if !from_network {
                                            // Corrupt cache entry: drop it so the next request refetches.
                                            let _ = std::fs::remove_file(&cache_path);
                                        }
                                        let _ = gui_tx_clone.send(GuiEvent::StickerImageFailed {
                                            key,
                                            permanent: false,
                                        });
                                        ctx_clone.request_repaint();
                                        return;
                                    };
                                    if from_network {
                                        let to_cache = transcoded_png.as_deref().unwrap_or(&bytes);
                                        let _ = std::fs::write(&cache_path, to_cache);
                                    }
                                    if copying {
                                        let _ = gui_tx_clone.send(GuiEvent::ClipboardPhoto(key, dyn_img.into_rgba8()));
                                        ctx_clone.request_repaint();
                                        return;
                                    }
                                    let max_dim = target_decode_max_dim(&key);
                                    if !key.starts_with("ava_")
                                        && (dyn_img.width() > max_dim || dyn_img.height() > max_dim)
                                    {
                                        dyn_img = dyn_img.thumbnail(max_dim, max_dim);
                                    }
                                    {
                                        let mut rgba = dyn_img.to_rgba8();
                                        // Apply smooth anti-aliased circular alpha mask for avatar textures (`ava_*`)
                                        if key.starts_with("ava_") {
                                            let side = rgba.width().min(rgba.height()).clamp(32, 160);
                                            let x0 = (rgba.width() - side) / 2;
                                            let y0 = (rgba.height() - side) / 2;
                                            let cropped = image::imageops::crop_imm(
                                                &rgba, x0, y0, side, side,
                                            )
                                            .to_image();
                                            rgba = if side > 128 {
                                                image::imageops::resize(
                                                    &cropped,
                                                    128,
                                                    128,
                                                    image::imageops::FilterType::Triangle,
                                                )
                                            } else {
                                                cropped
                                            };
                                            let w = rgba.width() as f32;
                                            let h = rgba.height() as f32;
                                            let cx = (w - 1.0) * 0.5;
                                            let cy = (h - 1.0) * 0.5;
                                            let r = w.min(h) * 0.5;
                                            for (x, y, px) in rgba.enumerate_pixels_mut() {
                                                let dx = x as f32 - cx;
                                                let dy = y as f32 - cy;
                                                let dist = (dx * dx + dy * dy).sqrt();
                                                if dist > r {
                                                    px[3] = 0;
                                                } else if dist > r - 1.4 {
                                                    let cov = ((r - dist) / 1.4).clamp(0.0, 1.0);
                                                    px[3] = (px[3] as f32 * cov) as u8;
                                                }
                                            }
                                        }
                                        let size =
                                            [rgba.width() as usize, rgba.height() as usize];
                                        let pixels = rgba.as_flat_samples();
                                        let color_img = egui::ColorImage::from_rgba_unmultiplied(
                                            size,
                                            pixels.as_slice(),
                                        );
                                        let _ = gui_tx_clone.send(GuiEvent::StickerImageReady {
                                            key,
                                            image: color_img,
                                        });
                                        ctx_clone.request_repaint();
                                    }
                                })
                                .await;
                            });
                        }
                        WorkerCmd::FetchStickerStore => {
                            let session_clone = session.clone();
                            let gui_tx_clone = gui_tx.clone();
                            let ctx_clone = egui_ctx.clone();
                            tokio::spawn(async move {
                                let s = session_clone.lock().await.clone();
                                match crate::chat::fetch_sticker_store_packs(&s).await {
                                    Ok(packs) => {
                                        let _ = gui_tx_clone
                                            .send(GuiEvent::StickerStoreLoaded(packs));
                                    }
                                    Err(e) => {
                                        crate::logger::log_error(
                                            "gui::fetch_sticker_store",
                                            &e.to_string(),
                                        );
                                        let _ = gui_tx_clone
                                            .send(GuiEvent::StickerStoreLoaded(Vec::new()));
                                        let _ = gui_tx_clone.send(GuiEvent::StatusUpdate(format!(
                                            "Không tải được kho nhãn dán: {e}"
                                        )));
                                    }
                                }
                                ctx_clone.request_repaint();
                            });
                        }
                        WorkerCmd::FetchStickerPack { cate_id, name } => {
                            let session_clone = session.clone();
                            let gui_tx_clone = gui_tx.clone();
                            let ctx_clone = egui_ctx.clone();
                            tokio::spawn(async move {
                                let s = session_clone.lock().await.clone();
                                match crate::chat::fetch_sticker_pack_items(&s, cate_id, &name)
                                    .await
                                {
                                    Ok(items) => {
                                        let _ = gui_tx_clone.send(
                                            GuiEvent::StickerPackItemsLoaded {
                                                cate_id,
                                                name,
                                                items,
                                            },
                                        );
                                    }
                                    Err(e) => {
                                        crate::logger::log_error(
                                            "gui::fetch_sticker_pack",
                                            &e.to_string(),
                                        );
                                        let _ = gui_tx_clone.send(GuiEvent::StatusUpdate(format!(
                                            "Không tải được bộ nhãn \"{name}\": {e}"
                                        )));
                                    }
                                }
                                ctx_clone.request_repaint();
                            });
                        }
                        WorkerCmd::SearchStickers { keyword } => {
                            let session_clone = session.clone();
                            let gui_tx_clone = gui_tx.clone();
                            let ctx_clone = egui_ctx.clone();
                            tokio::spawn(async move {
                                let s = session_clone.lock().await.clone();
                                match crate::chat::search_stickers_by_keyword(&s, &keyword).await {
                                    Ok(items) => {
                                        let missing = preload_disk_sticker_thumbnails(
                                            &items,
                                            &gui_tx_clone,
                                            24,
                                        );
                                        let _ = gui_tx_clone.send(GuiEvent::StickerSearchResults {
                                            keyword,
                                            items,
                                        });
                                        ctx_clone.request_repaint();
                                        prefetch_missing_sticker_thumbnails(
                                            &s.http,
                                            missing,
                                            &gui_tx_clone,
                                            &ctx_clone,
                                        )
                                        .await;
                                    }
                                    Err(e) => {
                                        crate::logger::log_error(
                                            "gui::search_stickers",
                                            &e.to_string(),
                                        );
                                        let _ = gui_tx_clone.send(GuiEvent::StickerSearchResults {
                                            keyword,
                                            items: Vec::new(),
                                        });
                                        ctx_clone.request_repaint();
                                    }
                                }
                            });
                        }
                        WorkerCmd::SuggestComposerStickers { keyword } => {
                            let session_clone = session.clone();
                            let gui_tx_clone = gui_tx.clone();
                            let ctx_clone = egui_ctx.clone();
                            tokio::spawn(async move {
                                let s = session_clone.lock().await.clone();
                                let items = crate::chat::search_stickers_by_keyword(&s, &keyword)
                                    .await
                                    .unwrap_or_default();
                                let missing =
                                    preload_disk_sticker_thumbnails(&items, &gui_tx_clone, 16);
                                let _ =
                                    gui_tx_clone.send(GuiEvent::ComposerStickerSuggestions {
                                        keyword,
                                        items,
                                    });
                                ctx_clone.request_repaint();
                                prefetch_missing_sticker_thumbnails(
                                    &s.http,
                                    missing,
                                    &gui_tx_clone,
                                    &ctx_clone,
                                )
                                .await;
                            });
                        }
                        WorkerCmd::ParseLinkPreview { url } => {
                            let session_clone = session.clone();
                            let gui_tx_clone = gui_tx.clone();
                            let ctx_clone = egui_ctx.clone();
                            tokio::spawn(async move {
                                let s = session_clone.lock().await.clone();
                                if let Ok(meta) = crate::chat::parse_link_metadata(&s, &url).await {
                                    let _ = gui_tx_clone.send(GuiEvent::LinkPreviewReady(meta));
                                    ctx_clone.request_repaint();
                                }
                            });
                        }
                        WorkerCmd::TranslateMessage {
                            thread_id,
                            msg_id,
                            text,
                            target_lang,
                            source_lang,
                            generation,
                        } => {
                            let session_clone = session.clone();
                            let gui_tx_clone = gui_tx.clone();
                            let ctx_clone = egui_ctx.clone();
                            tokio::spawn(async move {
                                let s = session_clone.lock().await.clone();
                                let target_norm = target_lang.trim();
                                let target_norm = if target_norm.is_empty() { "vi" } else { target_norm };
                                let manual_src = {
                                    let m = source_lang.trim();
                                    if m.is_empty() || m.eq_ignore_ascii_case("auto") {
                                        None
                                    } else {
                                        Some(m.to_ascii_lowercase())
                                    }
                                };
                                // Tách 2 nhánh để tránh Box::leak lifetime: manual dùng
                                // String sở hữu riêng, auto dùng &'static từ heuristic.
                                let send_result = if let Some(m) = manual_src {
                                    if m.eq_ignore_ascii_case(target_norm) {
                                        let _ = gui_tx_clone.send(GuiEvent::StatusUpdate(
                                            "Tin nhắn đã đúng ngôn ngữ đích, không cần dịch".into(),
                                        ));
                                        ctx_clone.request_repaint();
                                        return;
                                    }
                                    crate::chat::translate_via_mymemory(&s.http, &text, &m, target_norm).await
                                } else {
                                    let Some(source) = crate::chat::translate_source_for_target(&text, target_norm)
                                    else {
                                        let _ = gui_tx_clone.send(GuiEvent::StatusUpdate(
                                            "Tin nhắn đã đúng ngôn ngữ đích (hoặc quá ngắn), không cần dịch".into(),
                                        ));
                                        ctx_clone.request_repaint();
                                        return;
                                    };
                                    if source.eq_ignore_ascii_case(target_norm) {
                                        let _ = gui_tx_clone.send(GuiEvent::StatusUpdate(
                                            "Tin nhắn đã đúng ngôn ngữ đích, không cần dịch".into(),
                                        ));
                                        ctx_clone.request_repaint();
                                        return;
                                    }
                                    crate::chat::translate_via_mymemory(&s.http, &text, source, target_norm).await
                                };
                                match send_result {
                                    Ok(translated) => {
                                        let _ = gui_tx_clone.send(GuiEvent::MessageTranslated {
                                            thread_id,
                                            msg_id,
                                            text: translated,
                                            generation,
                                        });
                                    }
                                    Err(e) => {
                                        let _ = gui_tx_clone.send(GuiEvent::StatusUpdate(format!(
                                            "⚠️ Lỗi dịch: {e}"
                                        )));
                                    }
                                }
                                ctx_clone.request_repaint();
                            });
                        }
                        WorkerCmd::PickAttachments { mode } => {
                            let gui_tx_clone = gui_tx.clone();
                            let ctx_clone = egui_ctx.clone();
                            tokio::task::spawn_blocking(move || {
                                let Some(paths) = super::attachments::pick_attachments(mode) else {
                                    return;
                                };
                                let batch = super::attachments::prepare_batch(paths);
                                let _ = gui_tx_clone.send(GuiEvent::AttachmentsPrepared(batch));
                                ctx_clone.request_repaint();
                            });
                        }
                        WorkerCmd::PrepareAttachments { paths } => {
                            let gui_tx_clone = gui_tx.clone();
                            let ctx_clone = egui_ctx.clone();
                            tokio::task::spawn_blocking(move || {
                                let batch = super::attachments::prepare_batch(paths);
                                let _ = gui_tx_clone.send(GuiEvent::AttachmentsPrepared(batch));
                                ctx_clone.request_repaint();
                            });
                        }
                        WorkerCmd::SendAttachments {
                            to_id,
                            is_group,
                            paths,
                            caption,
                            original_hd,
                        } => {
                            let session_clone = session.clone();
                            let gui_tx_clone = gui_tx.clone();
                            let ctx_clone = egui_ctx.clone();
                            tokio::spawn(async move {
                                let s = session_clone.lock().await.clone();
                                let account_epoch = crate::account_manager::account_epoch();
                                let paths = super::attachments::album_send_order(paths);
                                let total = paths.len();
                                let mut failures = Vec::new();
                                let mut failed_paths = Vec::new();
                                let mut unsent_caption = String::new();
                                // Two or more still photos go out as one album; GIFs, videos
                                // and files are sent standalone (same split as Zalo Web).
                                let album_slots = super::attachments::plan_album_slots(&paths);
                                // Only photo sends carry a description; for a queue without
                                // photos the caption goes out as its own text message.
                                let caption_idx = paths.iter().position(|p| {
                                    super::attachments::is_image_path(p)
                                        || super::attachments::is_video_path(p)
                                });
                                let album_id = std::time::SystemTime::now()
                                    .duration_since(std::time::UNIX_EPOCH)
                                    .map(|d| d.as_millis())
                                    .unwrap_or(0)
                                    .to_string();
                                // Sequential on purpose: concurrent uploads reorder the
                                // resulting messages in the conversation.
                                for (idx, path) in paths.into_iter().enumerate() {
                                    if !session_matches_active(&s)
                                        || account_epoch != crate::account_manager::account_epoch()
                                    {
                                        return;
                                    }
                                    let fname = path
                                        .file_name()
                                        .and_then(|n| n.to_str())
                                        .unwrap_or("tập tin")
                                        .to_string();
                                    let progress = if total > 1 {
                                        format!(" ({}/{total})", idx + 1)
                                    } else {
                                        String::new()
                                    };
                                    let _ = gui_tx_clone.send(GuiEvent::StatusUpdate(format!(
                                        "⏳ Đang tải lên và gửi '{fname}'{progress}…"
                                    )));
                                    ctx_clone.request_repaint();

                                    let item_caption =
                                        if Some(idx) == caption_idx { caption.as_str() } else { "" };
                                    let layout = album_slots[idx].map(|(slot, of)| {
                                        crate::chat::MediaGroupLayout::new(album_id.clone(), slot, of)
                                    });
                                    match crate::chat::send_attachment_in_layout(
                                        &s,
                                        &to_id,
                                        is_group,
                                        &path,
                                        item_caption,
                                        original_hd,
                                        layout.as_ref(),
                                    )
                                    .await
                                    {
                                        Ok((_resp, cm)) => {
                                            let _ = gui_tx_clone.send(GuiEvent::AttachmentSent {
                                                thread_id: to_id.clone(),
                                                msg: cm,
                                            });
                                        }
                                        Err(e) => {
                                            let err_s = e.to_string();
                                            crate::logger::log_error("gui::send_attachment", &err_s);
                                            failures.push(format!("Không gửi được '{fname}': {err_s}"));
                                            failed_paths.push(path);
                                            if !item_caption.is_empty() {
                                                unsent_caption = item_caption.to_string();
                                            }
                                        }
                                    }
                                    ctx_clone.request_repaint();
                                }
                                if !session_matches_active(&s)
                                    || account_epoch != crate::account_manager::account_epoch()
                                {
                                    return;
                                }
                                if !failures.is_empty() {
                                    if caption_idx.is_none() {
                                        unsent_caption = caption;
                                    }
                                    let mut error = failures.remove(0);
                                    if !failures.is_empty() {
                                        error.push_str(&format!(" (+{} tệp lỗi)", failures.len()));
                                    }
                                    let files = tokio::task::spawn_blocking(move || {
                                        super::attachments::prepare_batch(failed_paths).items
                                    }).await.unwrap_or_default();
                                    let _ = gui_tx_clone.send(GuiEvent::AttachmentBatchFailed {
                                        thread_id: to_id,
                                        account_epoch,
                                        files,
                                        caption: unsent_caption,
                                        error,
                                    });
                                    ctx_clone.request_repaint();
                                    return;
                                }
                                if caption_idx.is_none() && !caption.trim().is_empty() {
                                    let client_id = crate::chat::next_client_message_id();
                                    let res = if is_group {
                                        crate::chat::send_group_message_with_client_id(
                                            &s, &to_id, &caption, client_id,
                                        )
                                        .await
                                    } else {
                                        crate::chat::send_message_with_client_id(
                                            &s, &to_id, &caption, client_id,
                                        )
                                        .await
                                    };
                                    match res {
                                        Ok(resp) => {
                                            let _ = gui_tx_clone.send(GuiEvent::MessageSent {
                                                client_message_id: client_id.to_string(),
                                                thread_id: to_id,
                                                text: caption,
                                                msg_id: extract_msg_id(&resp),
                                            });
                                        }
                                        Err(e) => {
                                            let err_s = e.to_string();
                                            crate::logger::log_error("gui::send_caption", &err_s);
                                            let _ = gui_tx_clone.send(GuiEvent::SendFailed {
                                                thread_id: to_id,
                                                text: caption,
                                                error: err_s,
                                            });
                                        }
                                    }
                                    ctx_clone.request_repaint();
                                }
                            });
                        }
                        WorkerCmd::TriggerScreenshot => {
                            let gui_tx_clone = gui_tx.clone();
                            let ctx_clone = egui_ctx.clone();
                            tokio::task::spawn_blocking(move || {
                                capture_screen_interactive(gui_tx_clone, ctx_clone);
                            });
                        }
                        WorkerCmd::SendVoice {
                            to_id,
                            is_group,
                            voice_path,
                            voice_dir,
                            mime,
                            duration_secs,
                        } => {
                            let session_clone = session.clone();
                            let gui_tx_clone = gui_tx.clone();
                            let ctx_clone = egui_ctx.clone();
                            tokio::spawn(async move {
                                // Dọn file + dir tạm đúng cả khi gửi xong lẫn khi lỗi:
                                // không để lại bản ghi âm riêng tư trong thư mục chia sẻ.
                                let cleanup = || {
                                    let _ = std::fs::remove_file(&voice_path);
                                    if let Some(d) = voice_dir.as_ref() {
                                        let _ = std::fs::remove_dir(d);
                                    }
                                };
                                let _ = gui_tx_clone.send(GuiEvent::StatusUpdate(
                                    "⏳ Đang tải lên và gửi tin nhắn thoại…".into(),
                                ));
                                ctx_clone.request_repaint();
                                // send_voice_message tự đọc file voice + trả (resp, ChatMessage).
                                let s = session_clone.lock().await.clone();
                                let path_clone = voice_path.clone();
                                match crate::chat::send_voice_message(
                                    &s,
                                    &to_id,
                                    is_group,
                                    &path_clone,
                                    &mime,
                                    duration_secs,
                                )
                                .await
                                {
                                    Ok((_resp, cm)) => {
                                        let _ = gui_tx_clone.send(GuiEvent::AttachmentSent {
                                            thread_id: to_id,
                                            msg: cm,
                                        });
                                        cleanup();
                                    }
                                    Err(e) => {
                                        let err_s = e.to_string();
                                        crate::logger::log_error("gui::send_voice", &err_s);
                                        cleanup();
                                        let _ = gui_tx_clone.send(GuiEvent::SendFailed {
                                            thread_id: to_id,
                                            text: String::new(),
                                            error: format!("Lỗi gửi thoại: {err_s}"),
                                        });
                                    }
                                }
                                ctx_clone.request_repaint();
                            });
                        }
                        WorkerCmd::StartCall {
                            partner_id,
                            partner_name,
                            partner_avatar,
                            is_video,
                            is_group,
                        } => {
                            if !is_group && session.lock().await.is_contact_blocked(&partner_id) {
                                let _ = gui_tx.send(GuiEvent::CallStateChanged("free".into()));
                                let _ = gui_tx.send(GuiEvent::StatusUpdate("Không thể gọi người dùng đã chặn.".into()));
                                continue;
                            }
                            let kind_label = if is_video { "Gọi video" } else { "Gọi thoại" };
                            call_bridge.make_call(
                                &partner_id,
                                &partner_name,
                                partner_avatar.as_deref(),
                                is_video,
                                is_group,
                            );
                            let status_msg = format!(
                                "📞 Đang khởi tạo {kind_label} trực tiếp (Pure-Rust) tới {partner_name} ({partner_id})…"
                            );
                            let _ = gui_tx.send(GuiEvent::StatusUpdate(status_msg));
                            egui_ctx.request_repaint();
                        }
                        WorkerCmd::AnswerCall {
                            accept,
                            cam_start_off,
                        } => {
                            call_bridge.answer_call(accept, cam_start_off);
                            egui_ctx.request_repaint();
                        }
                        WorkerCmd::SetCallMediaState {
                            is_on_mic,
                            is_on_cam,
                        } => {
                            call_bridge.set_media_state(is_on_mic, is_on_cam);
                            egui_ctx.request_repaint();
                        }
                        WorkerCmd::InviteGroupCallMembers { user_ids } => {
                            call_bridge.invite_group_members(user_ids);
                            egui_ctx.request_repaint();
                        }
                        WorkerCmd::EndCall => {
                            call_bridge.end_call();
                            let _ = gui_tx.send(GuiEvent::CallStateChanged("free".into()));
                            let _ = gui_tx.send(GuiEvent::StatusUpdate(
                                "Đã kết thúc cuộc gọi".into(),
                            ));
                            egui_ctx.request_repaint();
                        }
                        WorkerCmd::CheckFriendStatus { user_id } => {
                            let session_clone = session.clone();
                            let gui_tx_clone = gui_tx.clone();
                            let ctx_clone = egui_ctx.clone();
                            tokio::spawn(async move {
                                let s = session_clone.lock().await.clone();
                                if let Ok((status, is_oa)) =
                                    crate::chat::check_friendship_or_oa(&s, &user_id).await
                                {
                                    let online_opt = if is_oa {
                                        None
                                    } else {
                                        crate::chat::get_user_online_status(&s, &user_id).await.ok()
                                    };
                                    let _ = gui_tx_clone.send(GuiEvent::FriendStatusChecked {
                                        user_id,
                                        status,
                                        online: online_opt,
                                        is_oa,
                                    });
                                    ctx_clone.request_repaint();
                                }
                            });
                        }
                        WorkerCmd::LoadBlockedContacts { uin, request_id } => {
                            let s = session.lock().await.clone();
                            let tx = gui_tx.clone();
                            tokio::spawn(async move {
                                if s.login.as_ref().is_some_and(|login| login.uin == uin) {
                                    let result = crate::chat::get_blocked_contacts(&s)
                                        .await.map_err(|error| error.to_string());
                                    let _ = tx.send(GuiEvent::BlockedContactsLoaded { uin, request_id, result });
                                }
                            });
                        }
                        WorkerCmd::ChangeRelationship { uin, request_id, contact, action } => {
                            let s = session.lock().await.clone();
                            let tx = gui_tx.clone();
                            tokio::spawn(async move {
                                if s.login.as_ref().is_some_and(|login| login.uin == uin) {
                                    let result = crate::chat::change_relationship(&s, &contact.id, action)
                                        .await.map_err(|error| error.to_string());
                                    let _ = tx.send(GuiEvent::RelationshipChanged { uin, request_id, contact, action, result });
                                }
                            });
                        }
                        WorkerCmd::AcceptFriend { user_id, user_name } => {
                            let session_clone = session.clone();
                            let gui_tx_clone = gui_tx.clone();
                            let ctx_clone = egui_ctx.clone();
                            tokio::spawn(async move {
                                let s = session_clone.lock().await.clone();
                                match crate::chat::accept_friend_request(&s, &user_id).await {
                                    Ok(_) => {
                                        let _ = gui_tx_clone.send(GuiEvent::FriendStatusChecked {
                                            user_id,
                                            status: crate::chat::FriendshipStatus::Friend,
                                            online: None,
                                            is_oa: false,
                                        });
                                        let _ = gui_tx_clone.send(GuiEvent::StatusUpdate(format!(
                                            "Đã đồng ý kết bạn với {user_name}!"
                                        )));
                                    }
                                    Err(e) => {
                                        let _ = gui_tx_clone.send(GuiEvent::StatusUpdate(format!(
                                            "Không thể đồng ý kết bạn với {user_name}: {e}"
                                        )));
                                    }
                                }
                                ctx_clone.request_repaint();
                            });
                        }
                        WorkerCmd::RejectFriend { user_id, user_name } => {
                            let session_clone = session.clone();
                            let gui_tx_clone = gui_tx.clone();
                            let ctx_clone = egui_ctx.clone();
                            tokio::spawn(async move {
                                let s = session_clone.lock().await.clone();
                                if crate::chat::reject_friend_request(&s, &user_id)
                                    .await
                                    .is_ok()
                                {
                                    let _ = gui_tx_clone.send(GuiEvent::FriendStatusChecked {
                                        user_id,
                                        status: crate::chat::FriendshipStatus::Stranger,
                                        online: None,
                                        is_oa: false,
                                    });
                                    let _ = gui_tx_clone.send(GuiEvent::StatusUpdate(format!(
                                        "Đã từ chối lời mời kết bạn của {user_name}."
                                    )));
                                    ctx_clone.request_repaint();
                                }
                            });
                        }
                        WorkerCmd::UndoFriend { user_id, user_name } => {
                            let session_clone = session.clone();
                            let gui_tx_clone = gui_tx.clone();
                            let ctx_clone = egui_ctx.clone();
                            tokio::spawn(async move {
                                let s = session_clone.lock().await.clone();
                                if crate::chat::undo_friend_request(&s, &user_id).await.is_ok() {
                                    let _ = gui_tx_clone.send(GuiEvent::FriendStatusChecked {
                                        user_id,
                                        status: crate::chat::FriendshipStatus::Stranger,
                                        online: None,
                                        is_oa: false,
                                    });
                                    let _ = gui_tx_clone.send(GuiEvent::StatusUpdate(format!(
                                        "Đã hủy lời mời kết bạn tới {user_name}."
                                    )));
                                    ctx_clone.request_repaint();
                                }
                            });
                        }
                        WorkerCmd::AddFriend {
                            user_id,
                            user_name,
                            message,
                        } => {
                            let session_clone = session.clone();
                            let gui_tx_clone = gui_tx.clone();
                            let ctx_clone = egui_ctx.clone();
                            let greeting = crate::gui::normalize_friend_request_message(&message);
                            tokio::spawn(async move {
                                let s = session_clone.lock().await.clone();
                                // Check if there is an incoming request we can accept directly
                                if crate::chat::accept_friend_request(&s, &user_id).await.is_ok() {
                                    let _ = gui_tx_clone.send(GuiEvent::FriendStatusChecked {
                                        user_id,
                                        status: crate::chat::FriendshipStatus::Friend,
                                        online: None,
                                        is_oa: false,
                                    });
                                    let _ = gui_tx_clone.send(GuiEvent::StatusUpdate(format!(
                                        "Đã đồng ý kết bạn với {user_name}! Bạn có thể gọi lại ngay."
                                    )));
                                    ctx_clone.request_repaint();
                                    return;
                                }
                                match crate::chat::send_friend_request(&s, &user_id, &greeting)
                                    .await
                                {
                                    Ok(_) => {
                                        let _ = gui_tx_clone.send(GuiEvent::FriendStatusChecked {
                                            user_id: user_id.clone(),
                                            status: crate::chat::FriendshipStatus::OutgoingPending,
                                            online: None,
                                            is_oa: false,
                                        });
                                        let _ = gui_tx_clone.send(GuiEvent::StatusUpdate(format!(
                                            "Đã gửi lời mời kết bạn tới {user_name} ({user_id})."
                                        )));
                                    }
                                    Err(e) => {
                                        let _ = gui_tx_clone.send(GuiEvent::StatusUpdate(format!(
                                            "Không thể gửi lời mời kết bạn tới {user_name}: {e}"
                                        )));
                                    }
                                }
                                ctx_clone.request_repaint();
                            });
                        }
                        WorkerCmd::CardPhone { uin, phone } => {
                            let session = session.clone();
                            let tx = gui_tx.clone();
                            let ctx = egui_ctx.clone();
                            tokio::spawn(async move {
                                let s = session.lock().await.clone();
                                if s.login.as_ref().is_some_and(|l| l.uin == uin) {
                                    let profile = crate::chat::find_user_by_phone(&s, &phone).await.ok();
                                    let _ = tx.send(GuiEvent::CardPhone(uin, phone, profile));
                                    ctx.request_repaint();
                                }
                            });
                        }
                        WorkerCmd::LookupPhone { phone } => {
                            let session_clone = session.clone();
                            let gui_tx_clone = gui_tx.clone();
                            let ctx_clone = egui_ctx.clone();
                            tokio::spawn(async move {
                                let s = session_clone.lock().await.clone();
                                match crate::chat::find_user_by_phone(&s, &phone).await {
                                    Ok(profile) => {
                                        let _ = gui_tx_clone
                                            .send(GuiEvent::PhoneLookupSuccess(profile));
                                    }
                                    Err(e) => {
                                        crate::logger::log_error(
                                            "gui::lookup_phone",
                                            &e.to_string(),
                                        );
                                        let _ = gui_tx_clone
                                            .send(GuiEvent::PhoneLookupFailed(e.to_string()));
                                    }
                                }
                                ctx_clone.request_repaint();
                            });
                        }
                        WorkerCmd::LoginPassword { phone, pass } => {
                            if let Some(task) = current_qr_task.take() {
                                task.abort();
                                let _ = task.await;
                            }
                            QR_LOGIN_ACTIVE.store(false, std::sync::atomic::Ordering::SeqCst);
                            let session_clone = session.clone();
                            let poll_clone = poll_state.clone();
                            let gui_tx_clone = gui_tx.clone();
                            let ctx_clone = egui_ctx.clone();
                            if let Some(task) = current_password_task.take() {
                                task.abort();
                            }
                            current_password_task = Some(tokio::spawn(async move {
                                let _ = gui_tx_clone.send(GuiEvent::StatusUpdate(
                                    "Đang xác thực tài khoản…".into(),
                                ));
                                ctx_clone.request_repaint();
                                let mut s = session_clone.lock().await;
                                match crate::login::login_by_password(&mut s, &phone, &pass, "VN")
                                    .await
                                {
                                    Ok(_) => {
                                        QR_LOGIN_ACTIVE.store(false, std::sync::atomic::Ordering::SeqCst);
                                        bump_poll_reset_epoch();
                                        if let Ok(info) = crate::login::get_login_info(&s).await {
                                            if let Some(cfg) = info.get("data") {
                                                crate::login::apply_login_config(&mut s, cfg);
                                                s.apply_server_info(cfg);
                                                // Labels the account when no profile name is known.
                                                if let Some(ref mut li) = s.login {
                                                    li.phone = crate::session::display_phone(&phone);
                                                }
                                                let _ = s.save_to_file("session.json");

                                                let uin = s
                                                    .login
                                                    .as_ref()
                                                    .map(|l| l.uin.clone())
                                                    .unwrap_or_default();
                                                crate::account_manager::set_active_uin(&uin);
                                                crate::history_sync::reset_for_account_switch();
                                                if let Ok(mut kt) = KNOWN_THREADS.lock() {
                                                    kt.clear();
                                                }
                                                let _ = crate::account_manager::save_current_account_snapshot(&uin);
                                                let name = s
                                                    .login
                                                    .as_ref()
                                                    .map(|l| l.display_name.clone())
                                                    .unwrap_or_default();
                                                let u_ava = s
                                                    .login
                                                    .as_ref()
                                                    .map(|l| l.avatar.clone())
                                                    .filter(|a| !a.is_empty());
                                                let _ = gui_tx_clone.send(GuiEvent::LoginSuccess {
                                                    name,
                                                    uin: uin.clone(),
                                                    avatar: u_ava,
                                                });
                                                ctx_clone.request_repaint();

                                                let mut list: Vec<Thread> = Vec::new();
                                                if let Ok(friends) =
                                                    crate::chat::get_friends(&s).await
                                                {
                                                    for ft in friends {
                                                        if let Some(ex) =
                                                            list.iter_mut().find(|t| t.id == ft.id)
                                                        {
                                                            crate::chat::adopt_thread_name(
                                                                ex,
                                                                ft.name,
                                                                ft.presentation.contact_name,
                                                            );
                                                            if crate::chat::should_replace_avatar(
                                                                ex.avatar.as_deref(),
                                                                ft.avatar.as_deref(),
                                                            ) {
                                                                ex.avatar = ft.avatar;
                                                            }
                                                            ex.is_group =
                                                                ex.is_group || ft.is_group;
                                                        } else {
                                                            list.push(ft);
                                                        }
                                                    }
                                                }
                                                if let Ok(groups) =
                                                    crate::chat::get_groups(&s).await
                                                {
                                                    for gt in groups {
                                                        if let Some(ex) =
                                                            list.iter_mut().find(|t| t.id == gt.id)
                                                        {
                                                            if !gt.name.is_empty() {
                                                                ex.name = gt.name;
                                                            }
                                                            if crate::chat::should_replace_avatar(
                                                                ex.avatar.as_deref(),
                                                                gt.avatar.as_deref(),
                                                            ) {
                                                                ex.avatar = gt.avatar;
                                                            }
                                                            ex.presentation.posting_restricted = gt.presentation.posting_restricted;
                                                            ex.is_group = true;
                                                        } else {
                                                            list.push(gt);
                                                        }
                                                    }
                                                }
                                                let db_path = crate::store::db_path_for_account(&uin);
                                                crate::store::load_history_into_threads(
                                                    &db_path,
                                                    &mut list,
                                                    crate::store::MessageStore::PRELOAD_MSGS,
                                                );
                                                {
                                                    let mut ps = poll_clone.lock().await;
                                                    *ps = crate::chat::PollState::default();
                                                    let _ = crate::chat::poll_new_messages(
                                                        &s, &mut ps, &mut list,
                                                    )
                                                    .await;
                                                }
                                                sync_mute_snapshot_for_session(
                                                    &s,
                                                    &mut list,
                                                    &gui_tx_clone,
                                                )
                                                .await;
                                                let sync_snapshot = list.clone();
                                                if session_matches_active(&s) {
                                                    let _ = gui_tx_clone
                                                        .send(GuiEvent::ThreadsUpdated(list));
                                                    ctx_clone.request_repaint();

                                                    // Automatically sync Cloud/Group messages upon password login without spamming phone prompt (#73)
                                                    if let Some(wtx) = WORKER_TX.get() {
                                                        let _ = wtx.send(
                                                            WorkerCmd::SyncPhoneMessages {
                                                                threads: sync_snapshot,
                                                                send_phone_prompt: false,
                                                            },
                                                        );
                                                    }
                                                }
                                            }
                                        }
                                    }
                                    Err(e) => {
                                        let _ = gui_tx_clone
                                            .send(GuiEvent::LoginFailed(e.to_string()));
                                        ctx_clone.request_repaint();
                                    }
                                }
                            }));
                        }
                        WorkerCmd::CheckForUpdates { silent } => {
                            let gui_tx_clone = gui_tx.clone();
                            let ctx_clone = egui_ctx.clone();
                            tokio::spawn(async move {
                                let res = fetch_latest_release(!silent).await;
                                let _ = gui_tx_clone.send(GuiEvent::UpdateCheckFinished {
                                    result: res,
                                    silent,
                                });
                                ctx_clone.request_repaint();
                            });
                        }
                        WorkerCmd::DownloadAndApplyUpdate {
                            download_url,
                            asset_name,
                            target_version,
                            expected_sha256,
                        } => {
                            let gui_tx_clone = gui_tx.clone();
                            let ctx_clone = egui_ctx.clone();
                            tokio::spawn(async move {
                                let _ = gui_tx_clone.send(GuiEvent::UpdateDownloadStatus {
                                    downloading: true,
                                    message: format!(
                                        "Đang tải bản cập nhật v{target_version}…"
                                    ),
                                });
                                ctx_clone.request_repaint();
                                match apply_github_release_update(
                                    &download_url,
                                    &asset_name,
                                    &target_version,
                                    expected_sha256.as_deref(),
                                    &gui_tx_clone,
                                    &ctx_clone,
                                )
                                .await
                                {
                                    Ok(restarting) => {
                                        if restarting {
                                            let _ = gui_tx_clone.send(
                                                GuiEvent::UpdateAppliedAndRestarting(target_version),
                                            );
                                        } else {
                                            let _ = gui_tx_clone.send(
                                                GuiEvent::UpdateDownloadStatus {
                                                    downloading: false,
                                                    message: format!(
                                                        "Đã tải và mở bộ cài đặt {asset_name} (v{target_version})"
                                                    ),
                                                },
                                            );
                                        }
                                    }
                                    Err(e) => {
                                        let _ = gui_tx_clone.send(GuiEvent::UpdateDownloadStatus {
                                            downloading: false,
                                            message: format!("Lỗi cập nhật: {e}"),
                                        });
                                    }
                                }
                                ctx_clone.request_repaint();
                            });
                        }
                        WorkerCmd::FetchSocialProfile { target_uid } => {
                            let session_clone = session.clone();
                            let gui_tx_clone = gui_tx.clone();
                            let ctx_clone = egui_ctx.clone();
                            tokio::spawn(async move {
                                let s = session_clone.lock().await.clone();
                                let res = s
                                    .get_friend_social_profile(&target_uid)
                                    .await
                                    .map_err(|e| e.to_string());
                                let _ = gui_tx_clone.send(GuiEvent::SocialProfileLoaded(res));
                                ctx_clone.request_repaint();
                            });
                        }
                        WorkerCmd::FetchGroupPostingRestriction {
                            account_id,
                            group_id,
                            requested_at,
                        } => {
                            let s = session.lock().await.clone();
                            if s.login.as_ref().is_some_and(|login| login.uin == account_id) {
                                let gui_tx = gui_tx.clone();
                                tokio::spawn(async move {
                                    let result = tokio::time::timeout(
                                        Duration::from_secs(8),
                                        crate::chat::fetch_group_posting_restriction(&s, &group_id),
                                    )
                                    .await;
                                    if let Ok(Ok(Some((restricted, roster)))) = result {
                                        let _ = gui_tx.send(GuiEvent::GroupPostingRestrictionLoaded {
                                            requested_at,
                                            restricted,
                                            roster,
                                        });
                                    }
                                });
                            }
                        }
                        WorkerCmd::FetchGroupMembers { group_id } => {
                            let session_clone = session.clone();
                            let account_epoch = crate::account_manager::account_epoch();
                            let repair_session = session.clone();
                            let repair_group = group_id.clone();
                            let repair_tx = gui_tx.clone();
                            let repair_ctx = egui_ctx.clone();
                            tokio::spawn(async move {
                                let s = repair_session.lock().await.clone();
                                let Some(login) = &s.login else { return };
                                let db = crate::store::db_path_for_account(&login.uin);
                                let ids = crate::store::MessageStore::open(&db)
                                    .and_then(|store| store.unresolved_history_senders(&repair_group))
                                    .unwrap_or_default();
                                let senders = crate::history_sync::resolve_history_senders(&s, ids).await;
                                if senders.is_empty()
                                    || account_epoch != crate::account_manager::account_epoch()
                                    || !session_matches_active(&s)
                                {
                                    return;
                                }
                                if let Err(e) = crate::store::MessageStore::open(&db)
                                    .and_then(|mut store| store.repair_history_senders(&repair_group, &senders))
                                {
                                    crate::logger::log_error("repair_history_senders", &e.to_string());
                                }
                                let _ = repair_tx.send(GuiEvent::GroupHistorySendersResolved {
                                    group_id: repair_group,
                                    account_epoch,
                                    senders,
                                });
                                repair_ctx.request_repaint();
                            });
                            let gui_tx_clone = gui_tx.clone();
                            let ctx_clone = egui_ctx.clone();
                            tokio::spawn(async move {
                                let s = session_clone.lock().await.clone();
                                if let Ok((info_map, _)) = crate::chat::fetch_group_profiles(&s, &[group_id.clone()]).await {
                                    if let Some(info) = info_map.get(&group_id) {
                                        let mut member_uids = crate::chat::visible_member_ids(info);
                                        let creator_id = crate::chat::pick_str(info, &["creatorId"]).unwrap_or_default();
                                        if !creator_id.is_empty() && !member_uids.contains(&creator_id) {
                                            member_uids.insert(0, creator_id.clone());
                                        }
                                        let mut admin_ids: Vec<String> = Vec::new();
                                        if let Some(admins) = info.get("adminIds").and_then(serde_json::Value::as_array) {
                                            for a in admins {
                                                if let Some(aid) = a.as_str() {
                                                    let aid_s = aid.to_string();
                                                    if !member_uids.contains(&aid_s) {
                                                        member_uids.push(aid_s.clone());
                                                    }
                                                    if !admin_ids.contains(&aid_s) {
                                                        admin_ids.push(aid_s);
                                                    }
                                                }
                                            }
                                        }
                                        let mut profiles = serde_json::Map::new();
                                        for chunk in member_uids.chunks(50) {
                                            if let Ok(mp) = crate::chat::get_mini_profiles(&s, chunk).await {
                                                for (k, v) in mp {
                                                    profiles.insert(k, v);
                                                }
                                            }
                                        }
                                        let mut members = Vec::new();
                                        for uid in &member_uids {
                                            let mut m_name = "Thành viên".to_string();
                                            let mut m_ava = None;
                                            if let Some(p) = profiles.get(uid) {
                                                if let Some(n) = crate::chat::pick_str(p, &["displayName", "zaloName", "name"]) {
                                                    if !n.is_empty() {
                                                        m_name = n;
                                                    }
                                                }
                                                if let Some(a) = crate::chat::pick_str(p, &["avatar", "avt"]) {
                                                    if !a.is_empty() && !a.ends_with("/default") {
                                                        m_ava = Some(a);
                                                    }
                                                }
                                            }
                                            let role = if uid == &creator_id {
                                                "creator".to_string()
                                            } else if admin_ids.contains(uid) {
                                                "admin".to_string()
                                            } else {
                                                "member".to_string()
                                            };
                                            members.push(crate::chat::SidebarMember {
                                                id: uid.clone(),
                                                name: m_name,
                                                avatar: m_ava,
                                                role,
                                            });
                                        }
                                        let _ = gui_tx_clone.send(GuiEvent::GroupMembersLoaded {
                                            roster: Some(crate::chat::RosterSummary::parse(info)),
                                            account_epoch,
                                            group_id,
                                            members,
                                        });
                                        ctx_clone.request_repaint();
                                        return;
                                    }
                                }
                                let _ = gui_tx_clone.send(GuiEvent::GroupMembersLoaded {
                                    roster: None,
                                    account_epoch,
                                    group_id,
                                    members: Vec::new(),
                                });
                                ctx_clone.request_repaint();
                            });
                        }
                        WorkerCmd::FetchMySocialAvatars { page, count } => {
                            let session_clone = session.clone();
                            let gui_tx_clone = gui_tx.clone();
                            let ctx_clone = egui_ctx.clone();
                            tokio::spawn(async move {
                                let s = session_clone.lock().await.clone();
                                let res = s
                                    .get_my_social_avatar_list(page, count)
                                    .await
                                    .map_err(|e| e.to_string());
                                let _ = gui_tx_clone.send(GuiEvent::SocialAvatarsLoaded(res));
                                ctx_clone.request_repaint();
                            });
                        }
                        WorkerCmd::FetchTimelineFeed {
                            friend_uids,
                        } => {
                            let session_clone = session.clone();
                            let gui_tx_clone = gui_tx.clone();
                            let ctx_clone = egui_ctx.clone();
                            tokio::spawn(async move {
                                let s = session_clone.lock().await.clone();
                                let res = s
                                    .fetch_timeline_feed(&friend_uids)
                                    .await
                                    .map_err(|e| e.to_string());
                                let _ = gui_tx_clone.send(GuiEvent::SocialTimelineLoaded(res));
                                ctx_clone.request_repaint();
                            });
                        }
                        WorkerCmd::SyncPhoneMessages {
                            mut threads,
                            send_phone_prompt,
                        } => {
                            use std::sync::atomic::Ordering;
                            crate::logger::log_sync(&format!(
                                "Sync worker request: version={}, phone={send_phone_prompt}, threads={}",
                                env!("CARGO_PKG_VERSION"), threads.len()
                            ));
                            let background_guard = if send_phone_prompt {
                                if crate::history_sync::PHONE_SYNC_RUNNING.swap(true, Ordering::SeqCst) {
                                    continue;
                                }
                                crate::history_sync::PHONE_SYNC_CANCEL.store(false, Ordering::Relaxed);
                                None
                            } else {
                                if crate::history_sync::PHONE_SYNC_RUNNING.load(Ordering::SeqCst) {
                                    continue;
                                }
                                let Ok(guard) = sync_lock.clone().try_lock_owned() else {
                                    continue;
                                };
                                Some(guard)
                            };
                            let requested_uin = crate::account_manager::active_uin();
                            let sync_lock = sync_lock.clone();
                            let session_clone = session.clone();
                            let poll_clone = poll_state.clone();
                            let gui_tx_clone = gui_tx.clone();
                            let ctx_clone = egui_ctx.clone();
                            tokio::spawn(async move {
                                let _sync_guard = match background_guard {
                                    Some(guard) => guard,
                                    None => sync_lock.lock_owned().await,
                                };
                                let s = session_clone.lock().await.clone();
                                if !session_matches_active(&s)
                                    || s.login.as_ref().map(|login| login.uin.as_str()) != Some(requested_uin.as_str())
                                {
                                    if send_phone_prompt {
                                        crate::history_sync::PHONE_SYNC_RUNNING.store(false, Ordering::SeqCst);
                                    }
                                    return;
                                }
                                let gui_tx_prog = gui_tx_clone.clone();
                                let ctx_prog = ctx_clone.clone();
                                let res = if send_phone_prompt && crate::history_sync::PHONE_SYNC_CANCEL.load(Ordering::Relaxed) {
                                    Ok(crate::history_sync::PhoneSyncReport::default())
                                } else {
                                    crate::history_sync::sync_phone_messages_with_report(
                                        &s,
                                        &poll_clone,
                                        &mut threads,
                                        send_phone_prompt,
                                        move |progress, status| {
                                            if send_phone_prompt || !crate::history_sync::PHONE_SYNC_RUNNING.load(Ordering::SeqCst) {
                                                let _ = gui_tx_prog.send(GuiEvent::PhoneSyncProgress { progress, status });
                                                ctx_prog.request_repaint();
                                            }
                                        },
                                    )
                                    .await
                                };
                                let cancelled = send_phone_prompt
                                    && crate::history_sync::PHONE_SYNC_CANCEL.load(Ordering::Relaxed);
                                let phone_error = send_phone_prompt
                                    .then(crate::history_sync::last_phone_sync_error)
                                    .flatten();
                                let phone_added = (send_phone_prompt && res.is_ok() && !cancelled)
                                    .then(crate::history_sync::sync_v2_imported_count);
                                crate::logger::log_sync(&format!(
                                    "Sync worker finished: phone={send_phone_prompt}, imported={}, phone_error={}, cancelled={cancelled}, run_ok={}",
                                    crate::history_sync::sync_v2_imported_count(),
                                    send_phone_prompt && phone_error.is_some(), res.is_ok()
                                ));
                                if session_matches_active(&s) {
                                    match res {
                                        Ok(report) => {
                                            let _ = gui_tx_clone.send(GuiEvent::PhoneSyncFinished {
                                                threads,
                                                added: report.added,
                                                active_threads: report.active_threads,
                                                cancelled,
                                                error: None,
                                                phone_error,
                                                phone_added,
                                                background: !send_phone_prompt,
                                                warnings: report.warnings,
                                            });
                                        }
                                        Err(e) => {
                                            let _ = gui_tx_clone.send(GuiEvent::PhoneSyncFinished {
                                                threads,
                                                added: 0,
                                                active_threads: 0,
                                                cancelled,
                                                error: Some(e.to_string()),
                                                phone_error,
                                                phone_added: None,
                                                background: !send_phone_prompt,
                                                warnings: Vec::new(),
                                            });
                                        }
                                    }
                                    ctx_clone.request_repaint();
                                }
                                if send_phone_prompt {
                                    crate::history_sync::PHONE_SYNC_RUNNING.store(false, Ordering::SeqCst);
                                    ctx_clone.request_repaint();
                                }
                            });
                        }
                        WorkerCmd::SetProxy { proxy_url } => {
                            let session_clone = session.clone();
                            let gui_tx_clone = gui_tx.clone();
                            let ctx_clone = egui_ctx.clone();
                            tokio::spawn(async move {
                                let res = {
                                    let mut s = session_clone.lock().await;
                                    let r = s
                                        .set_proxy(Some(&proxy_url))
                                        .map_err(|e| e.to_string());
                                    if r.is_ok() {
                                        let _ = s.save_to_file("session.json");
                                    }
                                    r
                                };
                                let _ = gui_tx_clone.send(GuiEvent::ProxyUpdated(res));
                                ctx_clone.request_repaint();
                            });
                        }
                        WorkerCmd::PlayVoice { url, cancelled, updates } => {
                            let session = session.clone();
                            let ctx = egui_ctx.clone();
                            tokio::spawn(super::voice_playback::run(
                                session, url, cancelled, updates, ctx,
                            ));
                        }
                        WorkerCmd::DownloadFile {
                            open_after,
                            url,
                            file_name,
                            download_dir,
                        } => {
                            let session_clone = session.clone();
                            let gui_tx_clone = gui_tx.clone();
                            let ctx_clone = egui_ctx.clone();
                            tokio::spawn(async move {
                                let (client, uin) = {
                                    let s = session_clone.lock().await;
                                    (
                                        s.http.clone(),
                                        s.login.as_ref().map(|l| l.uin.clone()).unwrap_or_default(),
                                    )
                                };
                                let res = download_attachment_with_original_name(
                                    &client,
                                    &url,
                                    &file_name,
                                    &download_dir,
                                    &uin,
                                )
                                .await;
                                let mut open_error = None;
                                if let (true, Ok((_, path))) = (open_after, &res) {
                                    let path = std::path::PathBuf::from(path);
                                    open_error = tokio::task::spawn_blocking(move || {
                                        #[cfg(any(windows, target_os = "macos"))]
                                        return file_manager::open_download(&path).map_err(|e| e.to_string());
                                        #[cfg(not(any(windows, target_os = "macos")))]
                                        Err("Nền tảng chưa hỗ trợ".to_owned())
                                    }).await.unwrap_or_else(|e| Err(e.to_string())).err();
                                }
                                let _ = gui_tx_clone.send(GuiEvent::FileDownloaded(res, open_error));
                                ctx_clone.request_repaint();
                            });
                        }
                        WorkerCmd::SaveMedia { url, file_name, download_dir } => {
                            let session_clone = session.clone();
                            let gui_tx_clone = gui_tx.clone();
                            let ctx_clone = egui_ctx.clone();
                            tokio::spawn(async move {
                                let client = session_clone.lock().await.http.clone();
                                let result =
                                    save_media_to_downloads(&client, &url, &file_name, &download_dir).await;
                                let _ = gui_tx_clone.send(GuiEvent::MediaSaved { url, result });
                                ctx_clone.request_repaint();
                            });
                        }
                        WorkerCmd::FetchDocPreview {
                            msg_id,
                            url,
                            file_name,
                        } => {
                            let client = preview_http.clone();
                            let gui_tx_clone = gui_tx.clone();
                            let ctx_clone = egui_ctx.clone();
                            tokio::spawn(async move {
                                let res = download_preview_bytes(&client, &url).await;
                                match res {
                                    Ok(bytes) => {
                                        let ext = file_name
                                            .rsplit('.')
                                            .next()
                                            .unwrap_or_default()
                                            .to_ascii_lowercase();
                                        // Extract trên blocking thread (zip/pdf CPU-bound).
                                        let extracted = tokio::task::spawn_blocking(move || {
                                            let text = crate::doc_preview::extract_text(&bytes, &ext);
                                            let text = match text {
                                                Ok(text) => text,
                                                Err(_) if crate::doc_preview::is_spreadsheet_ext(&ext) => "Mở bảng tính để xem dữ liệu.".into(),
                                                Err(_) if ext == "pdf" && bytes.starts_with(b"%PDF-") => "Mở trong trình duyệt để xem PDF này.".into(),
                                                Err(err) => return Err(err),
                                            };
                                            Ok((text, (bytes, ext)))
                                        })
                                        .await
                                        .map_err(|e| format!("Lỗi tác vụ trích text: {e}"))
                                        .and_then(|r| r);
                                        match extracted {
                                            Ok((text, source)) => {
                                                let _ = gui_tx_clone.send(
                                                    GuiEvent::DocPreviewReady { msg_id, source, text },
                                                );
                                            }
                                            Err(err) => {
                                                let _ = gui_tx_clone.send(
                                                    GuiEvent::DocPreviewFailed { msg_id, err },
                                                );
                                            }
                                        }
                                    }
                                    Err(err) => {
                                        let _ = gui_tx_clone
                                            .send(GuiEvent::DocPreviewFailed { msg_id, err });
                                    }
                                }
                                ctx_clone.request_repaint();
                            });
                        }
                        WorkerCmd::FetchVideoThumbnail { key, url } => {
                            let session_clone = session.clone();
                            let gui_tx_clone = gui_tx.clone();
                            let ctx_clone = egui_ctx.clone();
                            tokio::spawn(async move {
                                let (client, uin) = {
                                    let s = session_clone.lock().await;
                                    let u = s
                                        .login
                                        .as_ref()
                                        .map(|l| l.uin.clone())
                                        .unwrap_or_default();
                                    (s.media_download_client(), u)
                                };
                                let video_dir = crate::storage_manager::ensure_media_category_dir(
                                    &uin,
                                    crate::storage_manager::MediaCategory::Videos,
                                );
                                let hash = crate::crypto::md5_hex(&url);
                                let thumb_disk = video_dir.join(format!("thumb_{hash}.png"));
                                let cached_video = video_dir.join(format!("zlite_video_{hash}.mp4"));

                                // 1. Instant disk cache hit for previously extracted video thumbnail.
                                if thumb_disk.is_file() {
                                    let td = thumb_disk.clone();
                                    if let Ok(Some(rgba)) = tokio::task::spawn_blocking(move || {
                                        std::fs::read(&td)
                                            .ok()
                                            .and_then(|b| image::load_from_memory(&b).ok())
                                            .map(|d| d.to_rgba8())
                                    })
                                    .await
                                    {
                                        let size = [rgba.width() as usize, rgba.height() as usize];
                                        let color_img = egui::ColorImage::from_rgba_unmultiplied(
                                            size,
                                            rgba.as_flat_samples().as_slice(),
                                        );
                                        let _ = gui_tx_clone.send(GuiEvent::StickerImageReady {
                                            key,
                                            image: color_img,
                                        });
                                        ctx_clone.request_repaint();
                                        return;
                                    }
                                }

                                // 2. Extract directly from already-cached video on disk (zero network).
                                if cached_video.is_file()
                                    && std::fs::metadata(&cached_video)
                                        .map(|m| m.len() > 0)
                                        .unwrap_or(false)
                                {
                                    let vp = cached_video.clone();
                                    let td = thumb_disk.clone();
                                    if let Ok(Some(rgba)) = tokio::task::spawn_blocking(move || {
                                        let img = extract_video_thumbnail_from_path(&vp)?;
                                        let _ = img.save(&td);
                                        Some(img)
                                    })
                                    .await
                                    {
                                        let size = [rgba.width() as usize, rgba.height() as usize];
                                        let color_img = egui::ColorImage::from_rgba_unmultiplied(
                                            size,
                                            rgba.as_flat_samples().as_slice(),
                                        );
                                        let _ = gui_tx_clone.send(GuiEvent::StickerImageReady {
                                            key,
                                            image: color_img,
                                        });
                                        ctx_clone.request_repaint();
                                        return;
                                    }
                                }

                                // If neither native Windows Shell thumbnailer nor ffmpeg is available,
                                // skip downloading bytes that we cannot decode.
                                if !cfg!(windows) && !crate::media::is_ffmpeg_available() {
                                    let _ = gui_tx_clone.send(GuiEvent::StickerImageFailed {
                                        key,
                                        permanent: false,
                                    });
                                    ctx_clone.request_repaint();
                                    return;
                                }

                                // 3. Probe size via HEAD: small videos (known <= 15 MB) are downloaded
                                //    in full (NO Range cap!) so they are never truncated; unknown-size
                                //    or large videos download a 4 MB probe to a temporary `probe_` file
                                //    (NEVER written to `cached_video` so a truncated prefix can never
                                //    poison playback with `0xC00D36E5`).
                                const FULL_CACHE_MAX_BYTES: u64 = 15 * 1024 * 1024;
                                const PREFIX_PROBE_BYTES: u64 = 4 * 1024 * 1024;
                                let head_len = client
                                    .head(&url)
                                    .timeout(Duration::from_secs(10))
                                    .send()
                                    .await
                                    .ok()
                                    .filter(|r| r.status().is_success())
                                    .and_then(|r| r.content_length());

                                let sample_path = if head_len
                                    .is_some_and(|n| n > 0 && n <= FULL_CACHE_MAX_BYTES)
                                {
                                    match stream_url_to_file_atomic(
                                        &client,
                                        &url,
                                        &cached_video,
                                        None,
                                        |_, _| {},
                                    )
                                    .await
                                    {
                                        Ok(()) => Some((cached_video.clone(), false)),
                                        Err(_) => None,
                                    }
                                } else {
                                    let probe = video_dir.join(format!("probe_{hash}.mp4"));
                                    match stream_url_to_file_atomic(
                                        &client,
                                        &url,
                                        &probe,
                                        Some(PREFIX_PROBE_BYTES),
                                        |_, _| {},
                                    )
                                    .await
                                    {
                                        Ok(()) => Some((probe, true)),
                                        Err(_) => None,
                                    }
                                };

                                let Some((path_for_thumb, remove_after)) = sample_path else {
                                    let _ = gui_tx_clone.send(GuiEvent::StickerImageFailed {
                                        key,
                                        permanent: false,
                                    });
                                    ctx_clone.request_repaint();
                                    return;
                                };

                                let td = thumb_disk.clone();
                                let frame = tokio::task::spawn_blocking(move || {
                                    let img = extract_video_thumbnail_from_path(&path_for_thumb);
                                    if let Some(ref rgba) = img {
                                        let _ = rgba.save(&td);
                                    }
                                    if remove_after {
                                        let _ = std::fs::remove_file(&path_for_thumb);
                                    }
                                    img
                                })
                                .await
                                .ok()
                                .flatten();

                                let Some(rgba) = frame else {
                                    let _ = gui_tx_clone.send(GuiEvent::StickerImageFailed {
                                        key,
                                        permanent: false,
                                    });
                                    ctx_clone.request_repaint();
                                    return;
                                };
                                let size = [rgba.width() as usize, rgba.height() as usize];
                                let pixels = rgba.as_flat_samples();
                                let color_img = egui::ColorImage::from_rgba_unmultiplied(
                                    size,
                                    pixels.as_slice(),
                                );
                                let _ = gui_tx_clone.send(GuiEvent::StickerImageReady {
                                    key,
                                    image: color_img,
                                });
                                ctx_clone.request_repaint();
                            });
                        }
                        WorkerCmd::DownloadVideoForPlay {
                            url,
                            uin,
                            thumb_key,
                        } => {
                            let session_clone = session.clone();
                            let gui_tx_clone = gui_tx.clone();
                            let ctx_clone = egui_ctx.clone();
                            tokio::spawn(async move {
                                let client = { session_clone.lock().await.media_download_client() };
                                let video_dir = crate::storage_manager::ensure_media_category_dir(
                                    &uin,
                                    crate::storage_manager::MediaCategory::Videos,
                                );
                                let hash = crate::crypto::md5_hex(&url);
                                let target_path = video_dir.join(format!("zlite_video_{hash}.mp4"));
                                let thumb_disk = video_dir.join(format!("thumb_{hash}.png"));

                                let already_cached = target_path.is_file()
                                    && std::fs::metadata(&target_path)
                                        .map(|m| m.len() > 0)
                                        .unwrap_or(false);

                                if !already_cached {
                                    let url_p = url.clone();
                                    let tx_p = gui_tx_clone.clone();
                                    let ctx_p = ctx_clone.clone();
                                    let mut last_emit = std::time::Instant::now()
                                        .checked_sub(Duration::from_secs(1))
                                        .unwrap_or_else(std::time::Instant::now);
                                    if let Err(err) = stream_url_to_file_atomic(
                                        &client,
                                        &url,
                                        &target_path,
                                        None,
                                        |downloaded, total| {
                                            if last_emit.elapsed() >= Duration::from_millis(160) {
                                                last_emit = std::time::Instant::now();
                                                let _ = tx_p.send(GuiEvent::VideoDownloadProgress {
                                                    url: url_p.clone(),
                                                    downloaded,
                                                    total,
                                                });
                                                ctx_p.request_repaint();
                                            }
                                        },
                                    )
                                    .await
                                    {
                                        let _ = gui_tx_clone.send(GuiEvent::VideoDownloadFailed {
                                            url,
                                            error: err,
                                        });
                                        ctx_clone.request_repaint();
                                        return;
                                    }
                                }

                                // Also generate/cache thumbnail from the downloaded video so the
                                // chat bubble gets its preview image immediately.
                                let tp = target_path.clone();
                                let td = thumb_disk.clone();
                                let thumb_image = tokio::task::spawn_blocking(move || {
                                    let rgba = if td.is_file() {
                                        std::fs::read(&td)
                                            .ok()
                                            .and_then(|b| image::load_from_memory(&b).ok())
                                            .map(|d| d.to_rgba8())
                                    } else {
                                        let img = extract_video_thumbnail_from_path(&tp)?;
                                        let _ = img.save(&td);
                                        Some(img)
                                    }?;
                                    let size = [rgba.width() as usize, rgba.height() as usize];
                                    Some(egui::ColorImage::from_rgba_unmultiplied(
                                        size,
                                        rgba.as_flat_samples().as_slice(),
                                    ))
                                })
                                .await
                                .ok()
                                .flatten();

                                let _ = gui_tx_clone.send(GuiEvent::VideoDownloadReady {
                                    url,
                                    path: target_path,
                                    thumb_key: (!thumb_key.is_empty()).then_some(thumb_key),
                                    thumb_image,
                                });
                                ctx_clone.request_repaint();
                            });
                        }
                        WorkerCmd::SendTyping {
                            thread_id,
                            is_group,
                        } => {
                            let session_clone = session.clone();
                            tokio::spawn(async move {
                                let s = session_clone.lock().await.clone();
                                let _ = crate::chat::send_typing_indicator(&s, &thread_id, is_group).await;
                            });
                        }
                        WorkerCmd::SendSeen {
                            thread_id,
                            is_group,
                            last_msg_id,
                        } => {
                            let session_clone = session.clone();
                            tokio::spawn(async move {
                                let s = session_clone.lock().await.clone();
                                let _ = crate::chat::send_seen_v2(&s, &thread_id, is_group, &last_msg_id).await;
                            });
                        }
                    }
                }
            });
        })
    {
        let _ = gui_tx_spawn_err.send(GuiEvent::StatusUpdate(format!(
            "Không thể khởi tạo luồng nền zalo-worker: {err}"
        )));
    }
}

/// ZepLao local update feed (same idea as Map AI): `scripts/build-windows.ps1` copies the new
/// `ZepLao-<version>.exe` into `%LOCALAPPDATA%\ZepLao\updates` and writes `latest-version`
/// last, so the app never sees a version whose exe is still being copied.
#[cfg(not(target_os = "macos"))]
pub(crate) fn local_update_feed() -> std::path::PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("ZepLao")
        .join("updates")
}

/// Prefix marking a `download_url` that points into the local feed instead of HTTP.
pub(crate) const LOCAL_FEED_SCHEME: &str = "local-feed:";

/// Check the local feed for a newer build. Cheap (one tiny file read), so it can poll often.
#[cfg(not(target_os = "macos"))]
fn check_local_feed() -> Result<UpdateCheckResult, String> {
    let current_ver = env!("CARGO_PKG_VERSION").to_string();
    let feed = local_update_feed();
    let none = |current: &str| UpdateCheckResult {
        current_version: current.to_string(),
        latest_version: current.to_string(),
        has_update: false,
        release_title: String::new(),
        release_notes: String::new(),
        html_url: feed.display().to_string(),
        download_url: None,
        asset_name: None,
        asset_size: 0,
        expected_sha256: None,
        published_at: String::new(),
    };
    let latest = match std::fs::read_to_string(feed.join("latest-version")) {
        Ok(text) => text.trim().trim_start_matches('v').to_string(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(none(&current_ver)),
        Err(e) => return Err(format!("Không đọc được thư mục cập nhật: {e}")),
    };
    if latest.is_empty() || !crate::updater::is_newer_semver(&latest, &current_ver) {
        return Ok(none(&current_ver));
    }
    let asset_name = format!("ZepLao-{latest}.exe");
    let asset_path = feed.join(&asset_name);
    // Only metadata here: this runs every 15 s while an update is pending. The exe is read and
    // hashed once, when the user applies it.
    let meta = std::fs::metadata(&asset_path)
        .map_err(|e| format!("Thiếu file {asset_name} trong thư mục cập nhật: {e}"))?;
    let notes = std::fs::read_to_string(feed.join("release-notes.txt")).unwrap_or_default();
    let published_at = meta
        .modified()
        .ok()
        .map(|t| chrono::DateTime::<chrono::Local>::from(t).format("%Y-%m-%d %H:%M").to_string())
        .unwrap_or_default();
    Ok(UpdateCheckResult {
        current_version: current_ver,
        latest_version: latest.clone(),
        has_update: true,
        release_title: format!("ZepLao v{latest}"),
        release_notes: notes,
        html_url: feed.display().to_string(),
        download_url: Some(format!("{LOCAL_FEED_SCHEME}{}", asset_path.display())),
        asset_name: Some(asset_name),
        asset_size: meta.len(),
        expected_sha256: None,
        published_at,
    })
}

/// GitHub repository whose Releases page publishes ZepLao builds (`owner/repo`).
pub(crate) const ZEPLAO_GITHUB_REPO: &str = "tuancris/zeplao";

/// How long a GitHub Releases answer is reused. The background checker runs every 15 s for the
/// local feed; GitHub allows only 60 unauthenticated API calls per hour.
const REMOTE_CHECK_TTL: Duration = Duration::from_secs(30 * 60);

/// Local build feed first (developer machine), then GitHub Releases (everyone else).
/// The GitHub answer is cached for [`REMOTE_CHECK_TTL`]; see [`fetch_latest_release`].
pub(crate) async fn fetch_github_latest_release() -> Result<UpdateCheckResult, String> {
    fetch_latest_release(false).await
}

/// Like [`fetch_github_latest_release`]; `force` skips the cache (user pressed "Kiểm tra").
pub(crate) async fn fetch_latest_release(force: bool) -> Result<UpdateCheckResult, String> {
    #[cfg(not(target_os = "macos"))]
    let local = check_local_feed();
    #[cfg(not(target_os = "macos"))]
    if local.as_ref().is_ok_and(|r| r.has_update) {
        return local;
    }
    static REMOTE: std::sync::Mutex<Option<(std::time::Instant, Result<UpdateCheckResult, String>)>> =
        std::sync::Mutex::new(None);
    if let Ok(guard) = REMOTE.lock() {
        if let Some((at, cached)) = guard.as_ref() {
            if !force && at.elapsed() < REMOTE_CHECK_TTL {
                return cached.clone();
            }
        }
    }
    let remote = fetch_remote_release().await;
    if let Ok(mut guard) = REMOTE.lock() {
        *guard = Some((std::time::Instant::now(), remote.clone()));
    }
    #[cfg(target_os = "macos")]
    return remote;
    #[cfg(not(target_os = "macos"))]
    match (&remote, local) {
        // Offline or no release yet: report "up to date" from the local check instead of an error.
        (Err(_), Ok(local)) => Ok(local),
        _ => remote,
    }
}

async fn fetch_remote_release() -> Result<UpdateCheckResult, String> {
    let current_ver = env!("CARGO_PKG_VERSION").to_string();
    let client = reqwest::Client::builder()
        .user_agent(format!("ZepLao/{current_ver}"))
        .timeout(Duration::from_secs(12))
        .build()
        .map_err(|e| format!("Khởi tạo HTTP client thất bại: {e}"))?;

    let latest_url = format!("https://api.github.com/repos/{ZEPLAO_GITHUB_REPO}/releases/latest");
    let mut rel_json: Option<serde_json::Value> = None;

    if let Ok(resp) = client
        .get(&latest_url)
        .header("Accept", "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2022-11-28")
        .send()
        .await
    {
        if resp.status().is_success() {
            if let Ok(v) = resp.json::<serde_json::Value>().await {
                rel_json = Some(v);
            }
        }
    }

    if rel_json.is_none() {
        let list_url = format!("https://api.github.com/repos/{ZEPLAO_GITHUB_REPO}/releases?per_page=5");
        if let Ok(resp) = client
            .get(&list_url)
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2022-11-28")
            .send()
            .await
        {
            if resp.status().is_success() {
                if let Ok(arr) = resp.json::<serde_json::Value>().await {
                    if let Some(first) = arr
                        .as_array()
                        .and_then(|a| {
                            a.iter()
                                .find(|r| {
                                    !r.get("draft").and_then(|v| v.as_bool()).unwrap_or(false)
                                })
                                .or_else(|| a.first())
                        })
                        .cloned()
                    {
                        rel_json = Some(first);
                    }
                }
            }
        }
    }

    // Rate-limit resilient fallback: fetch static `latest.json` directly from GitHub Release CDN
    if rel_json.is_none() {
        let cdn_manifest_url =
            format!("https://github.com/{ZEPLAO_GITHUB_REPO}/releases/latest/download/latest.json");
        if let Ok(resp) = client.get(&cdn_manifest_url).send().await {
            if resp.status().is_success() {
                if let Ok(manifest) = resp.json::<serde_json::Value>().await {
                    rel_json = Some(manifest);
                }
            }
        }
    }

    let Some(rel) = rel_json else {
        return Err("Không truy cập được máy chủ GitHub Releases API".into());
    };

    let mut meta = crate::updater::parse_github_release_value(
        &rel,
        &current_ver,
        ZEPLAO_GITHUB_REPO,
        std::env::consts::OS,
        std::env::consts::ARCH,
    );

    if meta.expected_sha256.is_none() {
        if let (Some(ref s_url), Some(ref b_name)) = (&meta.sha256sums_url, &meta.asset_name) {
            if let Ok(resp) = client.get(s_url).send().await {
                if let Ok(txt) = resp.text().await {
                    meta.expected_sha256 = crate::updater::parse_sha256sums_for_asset(&txt, b_name);
                }
            }
        }
    }

    Ok(UpdateCheckResult {
        current_version: meta.current_version,
        latest_version: meta.latest_version,
        has_update: meta.has_update,
        release_title: meta.release_title,
        release_notes: meta.release_notes,
        html_url: meta.html_url,
        download_url: meta.download_url,
        asset_name: meta.asset_name,
        asset_size: meta.asset_size,
        expected_sha256: meta.expected_sha256,
        published_at: meta.published_at,
    })
}

#[cfg(target_os = "macos")]
async fn apply_github_release_update(
    download_url: &str,
    asset_name: &str,
    target_version: &str,
    expected_sha256: Option<&str>,
    gui_tx: &GuiTx,
    ctx: &egui::Context,
) -> Result<bool, String> {
    let client = reqwest::Client::builder()
        .user_agent(format!("ZepLao/{target_version}"))
        .timeout(Duration::from_secs(240))
        .build()
        .map_err(|e| format!("Khởi tạo HTTP client thất bại: {e}"))?;

    let req = crate::updater::DownloadRequest {
        url: download_url,
        asset_name,
        expected_sha256,
        expected_size: None,
        limits: crate::updater::DownloadLimits::default(),
    };

    if !asset_name.ends_with(".dmg") {
        return Err("Bản cập nhật macOS cần gói DMG của ZepLao.".into());
    }
    let stage = tokio::task::spawn_blocking(crate::updater::macos::UpdateStage::current)
        .await
        .map_err(|e| e.to_string())??;
    let mut file = tokio::fs::File::create(stage.image_path())
        .await
        .map_err(|e| e.to_string())?;
    crate::updater::download_release_to_file(&client, &req, &mut file, |downloaded, total| {
        let _ = gui_tx.send(GuiEvent::UpdateDownloadProgress { downloaded, total });
        ctx.request_repaint();
    })
    .await?;
    drop(file);
    let version = target_version.to_owned();
    tokio::task::spawn_blocking(move || stage.install(&version))
        .await
        .map_err(|e| e.to_string())??;
    Ok(true)
}

/// Stream-download the release asset from GitHub Releases with real-time progress reporting,
/// verify binary integrity (PE/ELF magic + SHA-256 checksum when provided) via [`crate::updater`],
/// and atomically replace the running executable in-place with automatic rollback on failure.
#[cfg(not(target_os = "macos"))]
async fn apply_github_release_update(
    download_url: &str,
    asset_name: &str,
    target_version: &str,
    expected_sha256: Option<&str>,
    gui_tx: &GuiTx,
    ctx: &egui::Context,
) -> Result<bool, String> {
    let client = reqwest::Client::builder()
        .user_agent(format!("ZepLao/{target_version}"))
        .timeout(Duration::from_secs(240))
        .build()
        .map_err(|e| format!("Khởi tạo HTTP client thất bại: {e}"))?;

    let req = crate::updater::DownloadRequest {
        url: download_url,
        asset_name,
        expected_sha256,
        expected_size: None,
        limits: crate::updater::DownloadLimits::default(),
    };

    let bytes = if let Some(path) = download_url.strip_prefix(LOCAL_FEED_SCHEME) {
        let bytes =
            std::fs::read(path).map_err(|e| format!("Không đọc được bản cập nhật: {e}"))?;
        let sha = {
            use sha2::{Digest, Sha256};
            format!("{:x}", Sha256::digest(&bytes))
        };
        // Local file: the hash only guards the name/magic checks shared with HTTP updates.
        crate::updater::verify_asset_integrity(asset_name, &bytes, Some(&sha))?;
        let len = bytes.len() as u64;
        let _ = gui_tx.send(GuiEvent::UpdateDownloadProgress {
            downloaded: len,
            total: len,
        });
        ctx.request_repaint();
        bytes
    } else {
        crate::updater::download_release(&client, &req, |downloaded, total| {
            let _ = gui_tx.send(GuiEvent::UpdateDownloadProgress { downloaded, total });
            ctx.request_repaint();
        })
        .await?
    };

    let name_low = asset_name.to_lowercase();
    let is_portable_bin =
        (cfg!(target_os = "windows") && name_low.ends_with(".exe") && !name_low.contains("setup"))
            || (cfg!(target_os = "linux") && name_low.ends_with(".appimage"));

    if is_portable_bin {
        if let Ok(exe_path) = std::env::current_exe() {
            #[cfg(target_os = "windows")]
            {
                // On Windows a running .exe cannot be overwritten directly, so rename current exe
                // to `.exe.old` and atomically place the new portable binary at `exe_path`.
                let new_path = exe_path.with_extension("exe.new");
                let old_path = exe_path.with_extension("exe.old");
                if std::fs::write(&new_path, &bytes).is_ok() {
                    let _ = std::fs::remove_file(&old_path);
                    if std::fs::rename(&exe_path, &old_path).is_ok() {
                        if std::fs::rename(&new_path, &exe_path).is_ok() {
                            // `--after-update` makes the new process wait for this one's
                            // single-instance lock instead of exiting at once.
                            let mut args: Vec<String> = std::env::args()
                                .skip(1)
                                .filter(|a| a != "--after-update")
                                .collect();
                            args.push("--after-update".into());
                            if std::process::Command::new(&exe_path)
                                .args(&args)
                                .spawn()
                                .is_ok()
                            {
                                return Ok(true);
                            }
                            let _ = std::fs::rename(&old_path, &exe_path);
                        } else {
                            let _ = std::fs::rename(&old_path, &exe_path);
                        }
                    }
                    let _ = std::fs::remove_file(&new_path);
                }
            }
            #[cfg(not(target_os = "windows"))]
            {
                let args: Vec<String> = std::env::args().skip(1).collect();
                if crate::updater::install_release(
                    &bytes,
                    &crate::updater::InstallTarget::Portable(exe_path),
                    |installed_path| {
                        std::process::Command::new(installed_path)
                            .args(&args)
                            .spawn()
                            .map(|_| ())
                            .map_err(|e| e.to_string())
                    },
                )
                .is_ok()
                {
                    return Ok(true);
                }
            }
        }
    }

    // Fallback / Installer mode: save to Downloads (or current directory) via transactional installer
    let dl_dir = std::env::var("USERPROFILE")
        .ok()
        .map(|p| std::path::PathBuf::from(p).join("Downloads"))
        .or_else(|| {
            std::env::var("HOME")
                .ok()
                .map(|h| std::path::PathBuf::from(h).join("Downloads"))
        })
        .unwrap_or_else(|| std::path::PathBuf::from("."));
    let _ = std::fs::create_dir_all(&dl_dir);
    let dest_path = dl_dir.join(asset_name);

    crate::updater::install_release(
        &bytes,
        &crate::updater::InstallTarget::Installer(dest_path),
        |installer_path| {
            #[cfg(target_os = "windows")]
            {
                std::process::Command::new(installer_path)
                    .spawn()
                    .map(|_| ())
                    .map_err(|e| e.to_string())
            }
            #[cfg(not(any(target_os = "windows", target_os = "macos")))]
            {
                std::process::Command::new("xdg-open")
                    .arg(installer_path)
                    .spawn()
                    .map(|_| ())
                    .map_err(|e| e.to_string())
            }
        },
    )?;
    Ok(false)
}

/// Download a Zalo file attachment (`share.file` / `chat.file` / `/renewMedia`) and save it
/// directly inside `download_dir` using the sender's original filename instead of
/// `renewMedia.doc` (#74).
async fn download_attachment_with_original_name(
    client: &reqwest::Client,
    url: &str,
    file_name: &str,
    download_dir: &str,
    account_uin: &str,
) -> Result<(String, String), String> {
    let clean_name = crate::chat::resolve_attachment_file_name(Some(file_name), file_name, url);
    let resp = client
        .get(url)
        .send()
        .await
        .map_err(|e| format!("Không thể tải tập tin: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("Máy chủ trả về mã HTTP {}", resp.status()));
    }
    let bytes = resp
        .bytes()
        .await
        .map_err(|e| format!("Lỗi đọc dữ liệu tập tin: {e}"))?;

    // Save where the user asked (Cài đặt chung → Thư mục lưu file, default
    // `Downloads\Zalo Received Files` like Zalo PC), not under `media/<uin>/files`.
    let _ = account_uin;
    let target_dir = if download_dir.trim().is_empty() {
        crate::account_manager::os_downloads_dir().join("Zalo Received Files")
    } else {
        std::path::PathBuf::from(download_dir.trim())
    };

    tokio::task::spawn_blocking(move || {
        std::fs::create_dir_all(&target_dir)
            .map_err(|e| format!("Không tạo được thư mục {}: {e}", target_dir.display()))?;
        crate::storage_manager::write_unique_file_atomic(&target_dir, &clean_name, &bytes)
    })
    .await
    .map_err(|e| format!("Lỗi tác vụ lưu file: {e}"))?
}

async fn save_media_to_downloads(
    client: &reqwest::Client,
    url: &str,
    hint: &str,
    download_dir: &str,
) -> Result<(String, String), String> {
    let resp = client
        .get(url)
        .send()
        .await
        .map_err(|e| format!("Không thể tải tập tin: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("Máy chủ trả về mã HTTP {}", resp.status()));
    }
    let content_type = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_string();
    let bytes = resp
        .bytes()
        .await
        .map_err(|e| format!("Lỗi đọc dữ liệu tập tin: {e}"))?;
    let name = media_file_name(hint, url, &content_type, crate::login::unix_now());
    let uin = crate::account_manager::active_uin();
    let category = crate::storage_manager::MediaCategory::from_filename(&name);
    let media_dir = crate::storage_manager::ensure_media_category_dir(&uin, category);
    let target_dir = std::path::PathBuf::from(download_dir);
    tokio::task::spawn_blocking(move || {
        let media_copy = media_dir.join(&name);
        if !media_copy.exists() {
            let _ = std::fs::write(&media_copy, &bytes);
        }
        crate::storage_manager::write_unique_file_atomic(&target_dir, &name, &bytes)
    })
    .await
    .map_err(|e| format!("Lỗi tác vụ lưu file: {e}"))?
}

const MEDIA_EXTENSIONS: [&str; 12] = [
    "jpg", "jpeg", "png", "webp", "gif", "bmp", "heic", "mp4", "mov", "webm", "mkv", "m4v",
];

/// Pick a safe file name for saved media: the hint when it already carries a media extension,
/// else the URL's last path segment, else `zalo_<ts>`; the extension comes from the
/// `Content-Type` when neither source has one.
pub(super) fn media_file_name(hint: &str, url: &str, content_type: &str, ts: i64) -> String {
    fn media_ext(name: &str) -> Option<&str> {
        let (stem, ext) = name.rsplit_once('.')?;
        (!stem.is_empty() && MEDIA_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str()))
            .then_some(ext)
    }
    fn sanitize(name: &str) -> String {
        let cleaned: String = name
            .chars()
            .map(|c| match c {
                '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
                c if c.is_control() => '_',
                c => c,
            })
            .collect();
        cleaned.trim().trim_matches('.').to_string()
    }

    let hint = sanitize(hint);
    if media_ext(&hint).is_some() {
        return hint;
    }
    let path = url.split(['?', '#']).next().unwrap_or_default();
    let segment = sanitize(path.rsplit('/').next().unwrap_or_default());
    if media_ext(&segment).is_some() {
        return segment;
    }
    let mime = content_type
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    let ext = match mime.as_str() {
        "image/png" => "png",
        "image/webp" => "webp",
        "image/gif" => "gif",
        "image/bmp" => "bmp",
        "image/heic" => "heic",
        "video/quicktime" => "mov",
        "video/webm" => "webm",
        m if m.starts_with("video/") => "mp4",
        _ => "jpg",
    };
    format!("zalo_{ts}.{ext}")
}

/// Download attachment bytes for in-app preview, bounded at 10 MiB (no disk write).
fn looks_like_svg(bytes: &[u8]) -> bool {
    let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
    let head = bytes.trim_ascii_start();
    head.starts_with(b"<?xml")
        || head.strip_prefix(b"<svg").is_some_and(|rest| {
            rest.first()
                .is_some_and(|b| b.is_ascii_whitespace() || matches!(b, b'>' | b'/'))
        })
}

#[cfg(test)]
#[test]
fn svg_sniff_does_not_reject_valid_png_with_svg_marker() {
    use image::ImageEncoder;

    assert!(looks_like_svg(b" \n<svg viewBox='0 0 1 1'/>"));
    assert!(looks_like_svg(b"\xef\xbb\xbf\n<?xml version='1.0'?><svg/>"));
    assert!(!looks_like_svg(b"<svgish>"));

    let mut png = Vec::new();
    image::codecs::png::PngEncoder::new(&mut png)
        .write_image(&[0, 0, 0], 1, 1, image::ExtendedColorType::Rgb8)
        .unwrap();
    // Valid ancillary tEXt chunk containing the same byte sequence as the reported PNG.
    let iend = png.len() - 12;
    png.splice(
        iend..iend,
        [
            0, 0, 0, 13, b't', b'E', b'X', b't', b'N', b'o', b't', b'e', 0, b'a', b' ', b'<', b's',
            b'v', b'g', b' ', b'b', 0x77, 0xfd, 0x65, 0x62,
        ],
    );
    assert!(png.windows(5).any(|w| w == b"<svg "));
    assert!(!looks_like_svg(&png));
    assert!(image::load_from_memory(&png).is_ok());
}

async fn fetch_and_parse_zinstant_card(
    url: &str,
    base: &crate::chat::OaRichCard,
) -> Option<crate::chat::OaRichCard> {
    const MAX_ZINSTANT_HTML_BYTES: usize = 512 * 1024;
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .ok()?;
    let mut resp = client
        .get(url)
        .header("User-Agent", "Mozilla/5.0 (Windows NT 10.0; Win64; x64)")
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    if resp
        .content_length()
        .is_some_and(|len| len > MAX_ZINSTANT_HTML_BYTES as u64)
    {
        return None;
    }
    let mut buf = Vec::new();
    while let Some(chunk) = resp.chunk().await.ok()? {
        if buf.len().saturating_add(chunk.len()) > MAX_ZINSTANT_HTML_BYTES {
            return None;
        }
        buf.extend_from_slice(&chunk);
    }
    let html = String::from_utf8_lossy(&buf);
    crate::chat::parse_zinstant_html(&html, base)
}

async fn download_preview_bytes(
    client: &reqwest::Client,
    url: &str,
) -> Result<Vec<u8>, String> {
    let mut resp = client
        .get(url)
        .send()
        .await
        .map_err(|e| format!("Không thể tải tập tin: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("Máy chủ trả về mã HTTP {}", resp.status()));
    }
    if resp
        .content_length()
        .is_some_and(|len| len > crate::doc_preview::MAX_PREVIEW_BYTES as u64)
    {
        return Err("File quá lớn để xem trước (>10MB), hãy tải về.".to_string());
    }
    let cap = resp
        .content_length()
        .map(|len| len.min(crate::doc_preview::MAX_PREVIEW_BYTES as u64) as usize)
        .unwrap_or(0);
    let mut buf = Vec::with_capacity(cap);
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| format!("Lỗi đọc dữ liệu tập tin: {e}"))?
    {
        if buf.len().saturating_add(chunk.len()) > crate::doc_preview::MAX_PREVIEW_BYTES {
            return Err("File quá lớn để xem trước (>10MB), hãy tải về.".to_string());
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(buf)
}

/// Maximum pixel dimension for decoded GUI textures by key prefix.
pub(crate) fn target_decode_max_dim(key: &str) -> u32 {
    if key.starts_with("avt_") || key.starts_with("ava_") {
        128
    } else if key.starts_with("hd_") {
        2048
    } else {
        720
    }
}

/// Extract the first video frame via the system `ffmpeg` into a downscaled RGBA thumbnail.
/// Called on a blocking thread; returns `None` on any failure (no ffmpeg, bad bytes,
/// decode error) so the caller can keep the fallback card.
/// Decode an image in memory using `image::load_from_memory` (PNG/JPEG/GIF/WebP/BMP/ICO/TIFF/QOI/PNM),
/// then extension-hinted `load_from_memory_with_format` (e.g. TGA), falling back to `ffmpeg` pipe
/// transcoding (e.g. AVIF/HEIC/JXL) when available.
fn decode_image_with_fallback(
    bytes: &[u8],
    hint_url_or_path: &str,
) -> Option<(image::DynamicImage, Option<Vec<u8>>)> {
    if let Ok(img) = image::load_from_memory(bytes) {
        return Some((img, None));
    }
    let clean_hint = hint_url_or_path
        .split(['?', '#'])
        .next()
        .unwrap_or(hint_url_or_path);
    if let Some(ext) = std::path::Path::new(clean_hint)
        .extension()
        .and_then(|e| e.to_str())
    {
        if let Some(fmt) = image::ImageFormat::from_extension(ext) {
            if let Ok(img) = image::load_from_memory_with_format(bytes, fmt) {
                return Some((img, None));
            }
        }
    }
    if !crate::media::is_ffmpeg_available() {
        return None;
    }
    let png_bytes = transcode_pipe_to_png_with_ffmpeg(bytes, None)?;
    let img = image::load_from_memory(&png_bytes).ok()?;
    Some((img, Some(png_bytes)))
}

/// Transcode stdin media bytes to PNG via `ffmpeg` without flashing a console window on Windows.
fn transcode_pipe_to_png_with_ffmpeg(bytes: &[u8], vf: Option<&str>) -> Option<Vec<u8>> {
    let mut cmd = crate::media::ffmpeg_command();
    cmd.args(["-hide_banner", "-loglevel", "error", "-i", "pipe:0", "-vframes", "1"]);
    if let Some(filter) = vf {
        cmd.args(["-vf", filter]);
    }
    cmd.args(["-f", "image2pipe", "-vcodec", "png", "pipe:1"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    let mut child = cmd.spawn().ok()?;
    use std::io::Write;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(bytes);
    }
    let out = child.wait_with_output().ok()?;
    if !out.status.success() || out.stdout.is_empty() {
        return None;
    }
    Some(out.stdout)
}

/// Stream an HTTP media URL to `dest` via a `.part` temp file and rename atomically on finish.
/// When `max_bytes` is `Some(limit)` and `Range` is needed for a large file probe, sends
/// `Range: bytes=0-<limit-1>` and stops cleanly once `limit` bytes are written.
async fn stream_url_to_file_atomic<F>(
    client: &reqwest::Client,
    url: &str,
    dest: &std::path::Path,
    max_bytes: Option<u64>,
    mut on_progress: F,
) -> Result<(), String>
where
    F: FnMut(u64, Option<u64>),
{
    use std::io::Write;
    let mut req = client.get(url);
    if let Some(limit) = max_bytes {
        req = req.header(reqwest::header::RANGE, format!("bytes=0-{}", limit.saturating_sub(1)));
    }
    let mut resp = req
        .send()
        .await
        .map_err(|e| format!("Lỗi kết nối máy chủ video: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("Máy chủ trả mã HTTP {}", resp.status().as_u16()));
    }
    if let Some(ct) = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
    {
        let ct_lower = ct.to_ascii_lowercase();
        if ct_lower.starts_with("text/") || ct_lower.contains("application/json") {
            return Err(format!("Liên kết video đã hết hạn hoặc không hợp lệ ({ct})"));
        }
    }
    let total = resp.content_length();
    if let Some(parent) = dest.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let part_path = dest.with_extension(format!(
        "mp4.part.{}",
        crate::login::unix_now()
    ));
    let mut file = std::fs::File::create(&part_path)
        .map_err(|e| format!("Không tạo được tệp tạm video: {e}"))?;
    let mut written: u64 = 0;
    let mut header_checked = false;
    on_progress(0, total);
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| {
            let _ = std::fs::remove_file(&part_path);
            format!("Lỗi khi tải dữ liệu video: {e}")
        })?
    {
        if chunk.is_empty() {
            continue;
        }
        if !header_checked {
            header_checked = true;
            let trim_head = chunk
                .iter()
                .copied()
                .skip_while(|b| b.is_ascii_whitespace())
                .take(16)
                .collect::<Vec<u8>>();
            let head_lower = String::from_utf8_lossy(&trim_head).to_ascii_lowercase();
            if head_lower.starts_with("<!doctype")
                || head_lower.starts_with("<html")
                || head_lower.starts_with("{\"error")
            {
                drop(file);
                let _ = std::fs::remove_file(&part_path);
                return Err("Liên kết video đã hết hạn hoặc bị máy chủ từ chối".into());
            }
        }
        let slice = if let Some(limit) = max_bytes {
            let remain = limit.saturating_sub(written) as usize;
            if remain == 0 {
                break;
            }
            &chunk[..chunk.len().min(remain)]
        } else {
            &chunk[..]
        };
        file.write_all(slice).map_err(|e| {
            let _ = std::fs::remove_file(&part_path);
            format!("Không ghi được dữ liệu video: {e}")
        })?;
        written += slice.len() as u64;
        on_progress(written, total);
        if max_bytes.is_some_and(|limit| written >= limit) {
            break;
        }
    }
    drop(file);
    if written == 0 {
        let _ = std::fs::remove_file(&part_path);
        return Err("Tệp video tải về bị trống".into());
    }
    if max_bytes.is_none() {
        if let Some(expected) = total.filter(|&n| n > 0) {
            if written < expected {
                let _ = std::fs::remove_file(&part_path);
                return Err(format!(
                    "Tải video chưa hoàn tất ({written}/{expected} byte)"
                ));
            }
        }
    }
    if dest.exists() {
        let _ = std::fs::remove_file(dest);
    }
    std::fs::rename(&part_path, dest).map_err(|e| {
        let _ = std::fs::remove_file(&part_path);
        format!("Không lưu được tệp video vào bộ nhớ đệm: {e}")
    })?;
    Ok(())
}

/// Extract a video preview frame from a local file:
/// - On Windows: uses the built-in Windows Shell / Media Foundation thumbnailer (`IShellItemImageFactory`)
///   so video previews work out of the box with zero `ffmpeg` dependency.
/// - Fallback (and non-Windows): uses `ffmpeg` when available.
pub(crate) fn extract_video_thumbnail_from_path(
    path: &std::path::Path,
) -> Option<image::RgbaImage> {
    #[cfg(windows)]
    if let Some(img) = extract_video_thumbnail_windows(path, 480) {
        return Some(img);
    }
    #[cfg(windows)]
    if let Some(img) = crate::gui::video_player::extract_first_frame_mf(path) {
        return Some(img);
    }
    if crate::media::is_ffmpeg_available() {
        if let Ok(bytes) = std::fs::read(path) {
            return extract_first_video_frame(&bytes);
        }
    }
    None
}

#[cfg(windows)]
fn extract_video_thumbnail_windows(
    path: &std::path::Path,
    max_dim: i32,
) -> Option<image::RgbaImage> {
    use windows::core::HSTRING;
    use windows::Win32::Foundation::SIZE;
    use windows::Win32::Graphics::Gdi::{
        BITMAP, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, DeleteObject, GetDC,
        GetDIBits, GetObjectW, ReleaseDC,
    };
    use windows::Win32::System::Com::{
        CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE,
    };
    use windows::Win32::UI::Shell::{
        IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF_BIGGERSIZEOK,
        SIIGBF_THUMBNAILONLY,
    };

    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().ok()?.join(path)
    };
    let clean_str = abs.to_string_lossy();
    let shell_path = clean_str
        .strip_prefix(r"\\?\")
        .unwrap_or(&clean_str);
    let wide_path = HSTRING::from(shell_path);

    unsafe {
        let com_hr = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
        struct ComGuard(bool);
        impl Drop for ComGuard {
            fn drop(&mut self) {
                if self.0 {
                    unsafe { CoUninitialize() };
                }
            }
        }
        let _com = ComGuard(com_hr.is_ok());

        let factory: IShellItemImageFactory =
            SHCreateItemFromParsingName(&wide_path, None).ok()?;
        let hbmp = factory
            .GetImage(
                SIZE {
                    cx: max_dim,
                    cy: max_dim,
                },
                SIIGBF_THUMBNAILONLY | SIIGBF_BIGGERSIZEOK,
            )
            .ok()?;

        let mut bm = BITMAP::default();
        let got_obj = GetObjectW(
            hbmp,
            std::mem::size_of::<BITMAP>() as i32,
            Some((&mut bm as *mut BITMAP).cast()),
        );
        if got_obj == 0 || bm.bmWidth <= 2 || bm.bmHeight <= 2 {
            let _ = DeleteObject(hbmp);
            return None;
        }
        let w = bm.bmWidth as usize;
        let h = bm.bmHeight as usize;
        let mut bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: bm.bmWidth,
                biHeight: -bm.bmHeight, // top-down DIB
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut pixels = vec![0u8; w.checked_mul(h)?.checked_mul(4)?];
        let hdc = GetDC(None);
        let lines = GetDIBits(
            hdc,
            hbmp,
            0,
            h as u32,
            Some(pixels.as_mut_ptr().cast()),
            &mut bmi,
            DIB_RGB_COLORS,
        );
        ReleaseDC(None, hdc);
        let _ = DeleteObject(hbmp);
        if lines == 0 {
            return None;
        }
        for px in pixels.chunks_exact_mut(4) {
            px.swap(0, 2); // BGRA -> RGBA
            px[3] = 255;
        }
        image::RgbaImage::from_raw(w as u32, h as u32, pixels)
    }
}

fn extract_first_video_frame(bytes: &[u8]) -> Option<image::RgbaImage> {
    // Lấy kích thước frame đã scale trực tiếp từ header PNG của ffmpeg
    // (image2pipe + png): không còn lệch 480x360 vs 320x240 (#4226).
    let png_bytes = transcode_pipe_to_png_with_ffmpeg(bytes, Some("scale=480:-1"))?;
    image::load_from_memory(&png_bytes).ok().map(|d| d.to_rgba8())
}


pub(crate) fn capture_screen_interactive(gui_tx: crate::gui::GuiTx, ctx: egui::Context) {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        let _ = std::process::Command::new("powershell")
            .args(["-NoProfile", "-Command", "Start-Process ms-screenclip:"])
            .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
            .status();
        let _ = gui_tx.send(crate::gui::GuiEvent::StatusUpdate(
            "Đã mở công cụ chụp ảnh màn hình — sau khi chụp hãy nhấn Ctrl+V để dán".into(),
        ));
        ctx.request_repaint();
    }

    #[cfg(not(target_os = "windows"))]
    {
        let now = crate::login::unix_now();
        let temp_path = std::env::temp_dir().join(format!("ctdozlite_screenshot_{now}.png"));

        #[cfg(target_os = "macos")]
        let status = std::process::Command::new("/usr/sbin/screencapture")
            .args(["-i", "-x", temp_path.to_str().unwrap_or("")])
            .status();

        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        let status = {
            let temp_str = temp_path.to_str().unwrap_or("");
            std::process::Command::new("flameshot")
                .args(["gui", "-r", "-p", temp_str])
                .status()
                .or_else(|_| {
                    std::process::Command::new("gnome-screenshot")
                        .args(["-a", "-f", temp_str])
                        .status()
                })
                .or_else(|_| {
                    std::process::Command::new("spectacle")
                        .args(["-b", "-r", "-o", temp_str])
                        .status()
                })
                .or_else(|_| {
                    std::process::Command::new("scrot")
                        .args(["-s", temp_str])
                        .status()
                })
        };

        if let Ok(st) = status {
            if st.success() && temp_path.exists() {
                if let Ok(meta) = std::fs::metadata(&temp_path) {
                    if meta.len() > 0 {
                        if let Ok(bytes) = std::fs::read(&temp_path) {
                            if let Ok(dyn_img) = image::load_from_memory(&bytes) {
                                if let Some((final_path, w, h, col_img)) =
                                    crate::gui::messages::finalize_clipboard_rgba_image(
                                        dyn_img.to_rgba8(),
                                    )
                                {
                                    let _ = std::fs::remove_file(&temp_path);
                                    let _ = gui_tx.send(crate::gui::GuiEvent::ScreenshotCaptured {
                                        path: final_path,
                                        width: w,
                                        height: h,
                                        image: col_img,
                                    });
                                    ctx.request_repaint();
                                    return;
                                }
                            }
                        }
                    }
                }
            }
        }
        let _ = std::fs::remove_file(&temp_path);
        let _ = gui_tx.send(crate::gui::GuiEvent::StatusUpdate(
            "Đã huỷ chụp màn hình".into(),
        ));
        ctx.request_repaint();
    }
}

#[cfg(test)]
mod video_download_and_thumb_tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    #[test]
    fn stream_url_to_file_atomic_streams_cleanly_and_supports_range_cap() {
        let payload = vec![0xAB_u8; 64 * 1024];
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let addr = listener.local_addr().unwrap();
        let body_clone = payload.clone();
        let srv = std::thread::spawn(move || {
            for _ in 0..2 {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                let mut req_buf = [0u8; 2048];
                let n = stream.read(&mut req_buf).unwrap_or(0);
                let req_str = String::from_utf8_lossy(&req_buf[..n]);
                let is_range = req_str.to_ascii_lowercase().contains("range: bytes=0-4095");
                let out = if is_range {
                    &body_clone[..4096]
                } else {
                    &body_clone[..]
                };
                let status = if is_range { "206 Partial Content" } else { "200 OK" };
                let header = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: video/mp4\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    out.len()
                );
                let _ = stream.write_all(header.as_bytes());
                let _ = stream.write_all(out);
            }
        });

        let tmp_dir = std::env::temp_dir().join(format!(
            "zeplao_vid_test_{}",
            std::process::id()
        ));
        let _ = std::fs::create_dir_all(&tmp_dir);
        let full_dest = tmp_dir.join("full.mp4");
        let probe_dest = tmp_dir.join("probe.mp4");

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let client = reqwest::Client::new();
        let url = format!("http://{addr}/test.mp4");

        let mut progress_hits = 0usize;
        rt.block_on(stream_url_to_file_atomic(
            &client,
            &url,
            &full_dest,
            None,
            |_, _| progress_hits += 1,
        ))
        .expect("full atomic download");
        assert!(progress_hits >= 2);
        assert_eq!(std::fs::read(&full_dest).unwrap(), payload);

        rt.block_on(stream_url_to_file_atomic(
            &client,
            &url,
            &probe_dest,
            Some(4096),
            |_, _| {},
        ))
        .expect("range probe download");
        assert_eq!(std::fs::read(&probe_dest).unwrap().len(), 4096);

        let leftover_parts: Vec<_> = std::fs::read_dir(&tmp_dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().contains(".part"))
            .collect();
        assert!(leftover_parts.is_empty());

        let _ = std::fs::remove_dir_all(&tmp_dir);
        let _ = srv.join();
    }

    #[test]
    fn stream_url_to_file_atomic_rejects_html_error_body() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let addr = listener.local_addr().unwrap();
        let srv = std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut req_buf = [0u8; 1024];
                let _ = stream.read(&mut req_buf);
                let body = b"<!DOCTYPE html><html><body>403 Forbidden</body></html>";
                let header = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(header.as_bytes());
                let _ = stream.write_all(body);
            }
        });

        let tmp_dir = std::env::temp_dir().join(format!(
            "zeplao_vid_html_reject_{}",
            std::process::id()
        ));
        let _ = std::fs::create_dir_all(&tmp_dir);
        let dest = tmp_dir.join("bad.mp4");

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let client = reqwest::Client::new();
        let url = format!("http://{addr}/expired.mp4");

        let err = rt.block_on(stream_url_to_file_atomic(
            &client,
            &url,
            &dest,
            None,
            |_, _| {},
        ));
        assert!(err.is_err(), "HTML error page must not be saved as cached MP4");
        assert!(!dest.exists(), "rejected video file must not exist on disk");

        let _ = std::fs::remove_dir_all(&tmp_dir);
        let _ = srv.join();
    }

    #[cfg(windows)]
    #[test]
    fn windows_shell_extracts_real_thumbnail_when_sample_mp4_is_provided() {
        let Ok(sample) = std::env::var("ZEPLAO_TEST_MP4_PATH") else {
            return;
        };
        let path = std::path::PathBuf::from(sample);
        let img = extract_video_thumbnail_from_path(&path)
            .expect("Windows IShellItemImageFactory should decode MP4 thumbnail");
        assert!(img.width() >= 32 && img.height() >= 32);
        let has_non_black = img.pixels().any(|p| p[0] > 8 || p[1] > 8 || p[2] > 8);
        assert!(has_non_black, "decoded video frame should not be all black");
    }
}
