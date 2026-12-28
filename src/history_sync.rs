//! Paged history sync for groups, "Cloud của tôi", and mobile message sync (`Đồng bộ tin nhắn từ điện thoại`, #19, #23, #68).
//!
//! - Group & Cloud history walks `/api/cm/getoldv2` backwards 50 messages at a time from the oldest
//!   message already in `zalo_history.db`, so a second run resumes where the first stopped.
//! - Phone message sync (`sync_phone_messages`, #68) triggers Zalo's mobile pull endpoints
//!   (`/api/message/pull_mobile_msg` cmd `12000` & `/api/transfer-sync-v2/request-sync` cmd `12888`),
//!   drains `lp_chat` multi-batch queues (`getChatFromPolling`), batch-queries `/api/preloadconvers/get-last-msgs`
//!   across all 1-1 and group threads in 25-thread chunks, and syncs recent cloud/group history into `zalo_history.db`.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use anyhow::Result;

use crate::chat::{self, Thread};
use crate::session::Session;
use crate::store::{self, MessageStore};

const PAGE: u32 = 50;
/// Pages per thread per run (1 000 messages); run again to go further back.
const MAX_PAGES: usize = 20;
const PAUSE: Duration = Duration::from_millis(400);

/// Set by the GUI's "Dừng" button; checked between pages.
pub static CANCEL: AtomicBool = AtomicBool::new(false);
/// True while a Cloud/Group sync runs, so a second click doesn't start a parallel one.
pub static RUNNING: AtomicBool = AtomicBool::new(false);

/// Set by the GUI's "Dừng đồng bộ điện thoại" button (#68).
pub static PHONE_SYNC_CANCEL: AtomicBool = AtomicBool::new(false);
/// True while a phone message sync (`sync_phone_messages`) is active (#68).
pub static PHONE_SYNC_RUNNING: AtomicBool = AtomicBool::new(false);
pub(crate) static PHONE_SYNC_V1_REQUESTED: AtomicBool = AtomicBool::new(false);
/// Nút "Đồng bộ lại toàn bộ": lần bấm kế tiếp xin toàn bộ lịch sử thay vì chỉ phần thiếu.
pub static FORCE_FULL_PHONE_SYNC: AtomicBool = AtomicBool::new(false);

struct PhoneSyncV1Request;

impl Drop for PhoneSyncV1Request {
    fn drop(&mut self) {
        PHONE_SYNC_V1_REQUESTED.store(false, Ordering::Release);
    }
}

async fn persist_thread_snapshot(db_path: &str, snapshot: Thread) -> Result<usize> {
    let acc_db = db_path.to_string();
    tokio::task::spawn_blocking(move || {
        let n = store::persist_threads(
            &mut MessageStore::open(&acc_db)?,
            std::slice::from_ref(&snapshot),
        )?;
        Ok(n)
    })
    .await?
}

/// Fetch older pages for `t` until the server has nothing older, `MAX_PAGES` is hit, or the user
/// cancels. Each page is committed immediately so a crash or cancel loses nothing. SQLite work
/// runs on the blocking pool; no connection is held across an await.
/// Returns how many messages were new to the database.
pub async fn sync_thread(s: &Session, t: &mut Thread) -> Result<usize> {
    let id = t.id.clone();
    let uin = s
        .login
        .as_ref()
        .map(|l| l.uin.as_str())
        .unwrap_or_default()
        .to_string();
    let db_path = store::db_path_for_account(&uin);

    let db_for_load = db_path.clone();
    let id_for_load = id.clone();
    let mut loaded_vec = vec![t.clone()];
    let (loaded_thread, oldest_db) = tokio::task::spawn_blocking(move || {
        store::load_history_into_threads(&db_for_load, &mut loaded_vec, 1000);
        let oldest = MessageStore::open(&db_for_load)
            .ok()
            .and_then(|st| st.oldest_msg_id(&id_for_load));
        let loaded = loaded_vec.into_iter().next().unwrap_or_default();
        (loaded, oldest)
    })
    .await?;
    *t = loaded_thread;

    let mut added = 0;
    let mut is_old = false;
    let mut cursor = oldest_db.unwrap_or_default();

    if t.messages.is_empty() {
        let resp = match chat::get_cloud_messages(s, &t.id, "0", false, PAGE).await {
            Ok(r) => r,
            Err(e) if chat::is_cloud_stop_retry(&e) => return Ok(0),
            Err(e) => return Err(e),
        };
        let before = t.messages.len();
        chat::merge_group_history(t, &resp);
        if t.messages.len() > before {
            added += persist_thread_snapshot(&db_path, t.clone()).await?;
        }
        let (has_more, next_is_old, resp_cursor) = chat::parse_cloud_page_meta(&resp);
        if !has_more {
            return Ok(added);
        }
        is_old = next_is_old;
        cursor = require_next_cursor(resp_cursor.or_else(|| next_cursor(t, "")), "")?;
        tokio::time::sleep(PAUSE).await;
    } else if cursor.is_empty() {
        cursor = next_cursor(t, "").unwrap_or_else(|| "0".to_string());
    }

    for _ in 0..MAX_PAGES {
        if CANCEL.load(Ordering::Relaxed) {
            break;
        }
        let resp = match chat::get_cloud_messages(s, &t.id, &cursor, is_old, PAGE).await {
            Ok(r) => r,
            Err(e) if chat::is_cloud_stop_retry(&e) => break,
            Err(e) => return Err(e),
        };
        let (has_more, next_is_old, resp_cursor) = chat::parse_cloud_page_meta(&resp);
        let before = t.messages.len();
        chat::merge_group_history(t, &resp);
        if t.messages.len() > before {
            added += persist_thread_snapshot(&db_path, t.clone()).await?;
        }
        if t.messages.len() == before && !is_old && next_is_old && has_more {
            // Server signaled cold-storage pagination (`isOld = 1`) for this cursor; retry page once via getoldv2.
            is_old = true;
            tokio::time::sleep(PAUSE).await;
            continue;
        }
        is_old = next_is_old;
        if !has_more {
            break;
        }
        cursor = require_next_cursor(resp_cursor.or_else(|| next_cursor(t, &cursor)), &cursor)?;
        tokio::time::sleep(PAUSE).await;
    }
    Ok(added)
}

fn sync_error_summary(error: &anyhow::Error) -> String {
    if let Some(error) = error.downcast_ref::<crate::session::SessionError>() {
        format!("Zalo trả mã lỗi {}", error.code)
    } else if let Some(error) = error.downcast_ref::<reqwest::Error>() {
        if error.is_timeout() {
            "hết thời gian chờ kết nối".into()
        } else {
            "lỗi kết nối đến Zalo".into()
        }
    } else {
        "lỗi đồng bộ; xem log --dev".into()
    }
}

/// The oldest server message id after a merge, or `None` when the page didn't move the cursor
/// back (the server returned only messages we already had); continuing would loop forever.
/// Local echoes (`out_*`) are not valid cursors, hence the digits-only filter.
fn next_cursor(t: &Thread, current: &str) -> Option<String> {
    let oldest = t
        .messages
        .iter()
        .map(|m| m.id.as_str())
        .find(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()))?;
    (oldest != current).then(|| oldest.to_string())
}

fn require_next_cursor(candidate: Option<String>, current: &str) -> Result<String> {
    candidate
        .filter(|cursor| !cursor.is_empty() && cursor != current)
        .ok_or_else(|| {
            anyhow::anyhow!("server indicated more history but the cursor did not advance")
        })
}

static LATEST_MOBILE_TEMP_KEY: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());

/// Record a fresh `temp_key` received from a `transfer_after_login` control event.
pub fn set_latest_mobile_temp_key(temp_key: &str) {
    if let Ok(mut g) = LATEST_MOBILE_TEMP_KEY.lock() {
        *g = temp_key.trim().to_string();
    }
}

/// Return the most recent `temp_key` issued by the user's phone on login (if any).
pub fn latest_mobile_temp_key() -> String {
    LATEST_MOBILE_TEMP_KEY
        .lock()
        .map(|g| g.clone())
        .unwrap_or_default()
}
static LAST_MOBILE_SYNC_STATUS: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

/// Record the latest status returned by the user's phone (`WaitingConfirmOnPhone`, `MobileBusyRestoring`, etc.).
pub fn set_last_mobile_sync_status(status: Option<String>) {
    if let Ok(mut g) = LAST_MOBILE_SYNC_STATUS.lock() {
        *g = status;
    }
}

static LAST_PHONE_SYNC_ERROR: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

fn set_last_phone_sync_error(error: Option<String>) {
    if let Ok(mut g) = LAST_PHONE_SYNC_ERROR.lock() {
        *g = error;
    }
}

/// Why the phone (Sync V2) step of the last `sync_phone_messages` run could not start,
/// e.g. no Zalo PC WASM on this machine. `None` when it started or was not attempted.
pub fn last_phone_sync_error() -> Option<String> {
    LAST_PHONE_SYNC_ERROR.lock().ok().and_then(|g| g.clone())
}

/// Read the latest status returned by the user's phone during `sync_phone_messages`.
pub fn last_mobile_sync_status() -> Option<String> {
    LAST_MOBILE_SYNC_STATUS.lock().ok().and_then(|g| g.clone())
}


static CURRENT_SYNC_KEYS: std::sync::Mutex<Option<(rsa::RsaPrivateKey, String)>> =
    std::sync::Mutex::new(None);

/// Retrieve the active RSA 2048 keys used for mobile sync decryption without consuming them.
pub fn get_sync_keys() -> Option<(rsa::RsaPrivateKey, String)> {
    CURRENT_SYNC_KEYS.lock().ok().and_then(|g| g.clone())
}

/// Retrieve the active RSA 2048 public key.
pub fn get_sync_public_key() -> Option<String> {
    CURRENT_SYNC_KEYS.lock().ok().and_then(|g| g.as_ref().map(|(_, pub_k)| pub_k.clone()))
}
/// Clear the active sync keys once sync is finalized.
pub fn clear_sync_keys() {
    if let Ok(mut g) = CURRENT_SYNC_KEYS.lock() {
        *g = None;
    }
}

/// Load (hoặc gen 1 lần + lưu `accounts/<uin>/sync_rsa_identity.json`) RSA-2048 key cố định của
/// tài khoản cho V1 `pullMobileMsg` (`cmd 12000`). Đúng Zalo PC: phone match
/// `pc_name`+`public_key` khi gửi `user_confirm` về — key mới mỗi lần khiến
/// phone thấy thiết bị lạ, bấm vào thông báo không mở được.
pub fn generate_sync_public_key_for(uin: &str) -> String {
    use rsa::pkcs8::{DecodePrivateKey, EncodePrivateKey, EncodePublicKey};
    use rsa::{RsaPrivateKey, RsaPublicKey};
    use base64::Engine;

    let path = crate::account_manager::sync_rsa_path_for(uin);
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(raw) = std::fs::read_to_string(&path) {
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw) {
            if let Some(pem) = v.get("private_pem").and_then(|x| x.as_str()) {
                if let Ok(priv_key) = RsaPrivateKey::from_pkcs8_pem(pem) {
                    let pub_key = RsaPublicKey::from(&priv_key);
                    if let Ok(der) = pub_key.to_public_key_der() {
                        let b64 = base64::engine::general_purpose::STANDARD.encode(der.as_bytes());
                        if let Ok(mut g) = CURRENT_SYNC_KEYS.lock() {
                            *g = Some((priv_key, b64.clone()));
                        }
                        crate::logger::log_sync("rsa: dùng key đã lưu");
                        return b64;
                    }
                }
            }
        }
    }
    let mut rng = rsa::rand_core::OsRng;
    if let Ok(priv_key) = RsaPrivateKey::new(&mut rng, 2048) {
        let pub_key = RsaPublicKey::from(&priv_key);
        if let Ok(der) = pub_key.to_public_key_der() {
            let b64 = base64::engine::general_purpose::STANDARD.encode(der.as_bytes());
            if let Ok(pem) = priv_key.to_pkcs8_pem(rsa::pkcs8::LineEnding::LF) {
                let doc = serde_json::json!({ "private_pem": pem.as_str() });
                let text = serde_json::to_string_pretty(&doc).unwrap_or_default();
                let _ = crate::data_dir::write_private_atomic(&path, text.as_bytes());
            }
            if let Ok(mut g) = CURRENT_SYNC_KEYS.lock() {
                *g = Some((priv_key, b64.clone()));
            }
            crate::logger::log_sync("rsa: đã gen key mới + lưu");
            return b64;
        }
    }
    String::new()
}

/// Wrapper giữ tương thích chữ ký cũ, tự đọc theo `active_uin()`.
pub fn generate_sync_public_key() -> String {
    let uin = crate::account_manager::active_uin();
    generate_sync_public_key_for(&uin)
}
/// Synchronize 1-1 and group messages from the user's phone and Zalo cloud (`Đồng bộ tin nhắn từ điện thoại`, #68).
///
/// Workflow:
/// 1. Sends mobile pull signal (tries Sync V2 `cmd 590` first for iOS, and automatically falls back
///    to Sync V1 `/api/message/pull_mobile_msg` `cmd 12000` for Android if V2 receives no response).
/// 2. Drains `lp_chat` (`get_chat_from_polling`) across multiple batches to collect queued 1-1 & group messages.
/// 3. Queries `/api/preloadconvers/get-last-msgs` (`get_last_msgs`) in 25-thread batches across all
///    1-1 and group conversations and merges messages into `threads`.
/// 4. Fetches recent & older pages via `/api/cm/getrecentv2` and `/api/cm/getoldv2` for Cloud & groups.
/// 5. Persists all merged messages to per-account SQLite (`accounts/<uin>_history.db`) and cache.
///
/// Returns `(added_messages, synced_threads_count)`.
pub async fn sync_phone_messages<F>(
    s: &Session,
    poll_state: &tokio::sync::Mutex<chat::PollState>,
    threads: &mut Vec<Thread>,
    on_progress: F,
) -> Result<(usize, usize)>
where
    F: FnMut(f32, String),
{
    sync_phone_messages_opts(s, poll_state, threads, true, on_progress).await
}

/// Detailed result for the GUI so partial fetch failures are not reported as success.
#[derive(Debug, Default)]
pub(crate) struct PhoneSyncReport {
    pub(crate) added: usize,
    pub(crate) active_threads: usize,
    pub(crate) warnings: Vec<String>,
}

/// Synchronize messages with explicit control over whether to send a wake-up/pull prompt
/// (`send_phone_prompt`) to the user's phone or only drain server/cloud queues.
pub async fn sync_phone_messages_opts<F>(
    s: &Session,
    poll_state: &tokio::sync::Mutex<chat::PollState>,
    threads: &mut Vec<Thread>,
    send_phone_prompt: bool,
    on_progress: F,
) -> Result<(usize, usize)>
where
    F: FnMut(f32, String),
{
    let report =
        sync_phone_messages_with_report(s, poll_state, threads, send_phone_prompt, on_progress)
            .await?;
    Ok((report.added, report.active_threads))
}

/// Kết quả bước đồng bộ điện thoại qua Sync V2.
enum V2Outcome {
    /// Đã chạy hết các phiên (thành công toàn bộ hoặc một phần).
    Finished,
    /// Người dùng bấm Dừng.
    Cancelled,
    /// Người dùng từ chối trên điện thoại.
    Rejected,
    /// Không mở được Sync V2 hoặc điện thoại không phản hồi → thử V1.
    NotStarted(String),
}

/// Số hội thoại mỗi phiên "tất cả tin nhắn" — Zalo PC 26.11.20 chia đúng 30 hội thoại/phiên.
const V2_CONVS_PER_SESSION: usize = 30;
/// Số hội thoại mới nhất lấy trước (`maxNumberOfConv.recentMessages`).
const V2_RECENT_CONVS: usize = 10;
/// Số tin mỗi hội thoại ở bước lấy trước (`maxNumberOfMsgPerConv.recentMessages`).
const V2_RECENT_LIMIT: i64 = 100;
/// `priority` Zalo PC dùng cho hội thoại (0) và cho bước lấy toàn bộ tin (2, `Mge.g`).
const V2_PRIORITY_RECENT: u8 = 0;
const V2_PRIORITY_ALL: u8 = 2;
/// Chờ điện thoại phản hồi phiên đầu tiên trước khi chuyển sang V1.
const V2_FIRST_RESPONSE_WAIT: Duration = Duration::from_secs(45);
/// `connectTimeout` của Zalo PC: chờ người dùng bấm xác nhận trên điện thoại tối đa 15 phút.
const V2_CONFIRM_WAIT: Duration = Duration::from_secs(900);
/// Không có gói/ trạng thái nào từ điện thoại trong khoảng này thì dừng chờ.
const V2_STALL_TIMEOUT: Duration = Duration::from_secs(120);
/// Điện thoại im ngần này thì gửi `cmd 592` đánh thức (một lần mỗi phiên).
const V2_WAKEUP_AFTER: Duration = Duration::from_secs(40);
/// Giới hạn tổng thời gian chờ tin nhắn.
const V2_TOTAL_WAIT: Duration = Duration::from_secs(45 * 60);

/// Mốc thời gian (ms) tin cuối của hội thoại — Zalo PC dùng làm `to` của từng query.
fn thread_last_ts_ms(t: &Thread) -> i64 {
    let mut ts = t.presentation.last_message_ts;
    for m in &t.messages {
        ts = ts.max(m.ts);
    }
    if ts > 0 && ts < 100_000_000_000 {
        ts *= 1000;
    }
    ts
}

/// Mã hội thoại không tiền tố nhóm (`g123`/`group_123` → `123`) để so khớp.
fn bare_thread_id(tid: &str) -> &str {
    tid.trim_start_matches("group_").trim_start_matches('g')
}

/// Kế hoạch một lần đồng bộ điện thoại (như `syncType` của Zalo PC).
#[derive(Debug, Default, Clone)]
pub(crate) struct SyncPlan {
    /// `FULL`: xin toàn bộ lịch sử mọi hội thoại.
    pub(crate) full: bool,
    /// `INCREMENTAL`: hội thoại cần xin → mốc `from` (ms). Hội thoại không có ở đây bị bỏ qua.
    pub(crate) from_by_thread: std::collections::HashMap<String, i64>,
    /// Các khoảng thiếu đưa vào lần này.
    pub(crate) gaps_used: Vec<crate::sync_state::Gap>,
}

impl SyncPlan {
    fn from_for(&self, tid: &str) -> i64 {
        if self.full {
            return 0;
        }
        self.from_by_thread
            .get(tid)
            .or_else(|| self.from_by_thread.get(bare_thread_id(tid)))
            .copied()
            .unwrap_or(0)
    }
}

/// Sắp các partition theo tin cuối mới nhất trước (như danh sách hội thoại `DESC` của Zalo PC).
/// Trả về `(thread_id, query)`; `from` lấy theo kế hoạch (0 khi đồng bộ toàn bộ).
fn order_partitions_by_recency(
    threads: &[Thread],
    resolved: &[(String, String)],
    plan: &SyncPlan,
) -> Vec<(String, chat::SyncV2Query)> {
    let mut items: Vec<(i64, String, chat::SyncV2Query)> = resolved
        .iter()
        .map(|(partition, tid)| {
            let bare = bare_thread_id(tid);
            let ts = threads
                .iter()
                .find(|t| t.id == *tid || bare_thread_id(&t.id) == bare)
                .map(thread_last_ts_ms)
                .unwrap_or(0);
            let to = if ts > 0 { ts } else { chat::SYNC_V2_MAX_TS };
            let from = plan.from_for(tid).min(to);
            (
                ts,
                tid.clone(),
                chat::SyncV2Query {
                    partition: partition.clone(),
                    from,
                    to,
                    limit: chat::SYNC_V2_NO_LIMIT,
                },
            )
        })
        .collect();
    items.sort_by(|a, b| b.0.cmp(&a.0));
    items.into_iter().map(|(_, tid, q)| (tid, q)).collect()
}

/// Gửi `cmd 590` cho một phiên; thử lại 1 lần nếu máy chủ không trả lời (như `withRetry`).
async fn request_v2_with_retry(
    s: &Session,
    kind: V2Kind,
    priority: u8,
    queries: &[chat::SyncV2Query],
    temp_key: &str,
    ussidx: &mut u32,
) -> Result<String> {
    let mut last_err = None;
    for _ in 0..2 {
        let idx = *ussidx;
        *ussidx += 1;
        match chat::request_sync_v2_session(s, kind, priority, queries, temp_key, idx).await {
            Ok(id) => return Ok(id),
            Err(e) => last_err = Some(e),
        }
    }
    Err(last_err.unwrap_or_else(|| anyhow::anyhow!("không gửi được yêu cầu đồng bộ")))
}

/// Đồng bộ tin nhắn từ điện thoại qua Sync V2, theo đúng trình tự Zalo PC 26.11.20
/// (đọc từ log `shared-worker` của một lần đồng bộ thành công):
///
/// 1. Phiên `conversation` (1 query, `limit 2147483647`, `priority 0`, kèm `tempKey`, `ussidx 0`).
///    Điện thoại xác nhận (hoặc tự xác nhận) ở phiên này.
/// 2. Phiên lấy trước 100 tin của 10 hội thoại mới nhất (`priority 0`).
/// 3. Các phiên lấy toàn bộ tin, mỗi phiên 30 hội thoại (`priority 2`, `limit 2147483647`,
///    `to` = mốc tin cuối của từng hội thoại).
///
/// Mỗi phiên có `syncId` và khóa `ek` riêng; các `cmd 590` gửi tuần tự, chờ máy chủ trả lời
/// từng lệnh; `ussidx` tăng dần. Hết phiên nào gửi `cmd 591` cho phiên đó.
async fn run_sync_v2<F>(
    s: &Session,
    threads: &[Thread],
    resolved: &[(String, String)],
    plan: &SyncPlan,
    on_progress: &mut F,
) -> (V2Outcome, Option<crate::sync_state::SyncOutcome>)
where
    F: FnMut(f32, String),
{
    if !crate::zproto_host::is_available() {
        return (V2Outcome::NotStarted("máy chưa có module đồng bộ của Zalo PC".into()), None);
    }
    if !crate::socket::is_connected() {
        return (V2Outcome::NotStarted("WebSocket chưa kết nối".into()), None);
    }
    let cancelled = || PHONE_SYNC_CANCEL.load(Ordering::Relaxed);
    let temp_key = latest_mobile_temp_key();
    let mut ussidx: u32 = 0;
    crate::logger::log_sync(&format!(
        "V2 bắt đầu: partitions={} temp_key={}",
        resolved.len(),
        !temp_key.is_empty()
    ));

    // Bước 1 — phiên danh sách hội thoại.
    on_progress(
        0.08,
        "📲 Đang gửi yêu cầu đồng bộ tới Zalo trên điện thoại…".to_string(),
    );
    let conv_query = [chat::SyncV2Query {
        partition: String::new(),
        from: 0,
        to: chat::SYNC_V2_MAX_TS,
        limit: chat::SYNC_V2_NO_LIMIT,
    }];
    let conv_id = match request_v2_with_retry(
        s,
        V2Kind::Conversation,
        V2_PRIORITY_RECENT,
        &conv_query,
        &temp_key,
        &mut ussidx,
    )
    .await
    {
        Ok(id) => id,
        Err(e) => return (V2Outcome::NotStarted(e.to_string()), None),
    };

    // Chờ điện thoại phản hồi / người dùng xác nhận (`connectTimeout`).
    let started = std::time::Instant::now();
    let mut prompted = false;
    loop {
        if cancelled() {
            close_all_v2_sessions(crate::socket::SYNC_DISPOSE_USER_CANCEL);
            return (V2Outcome::Cancelled, None);
        }
        match v2_session_phase(&conv_id) {
            Some(V2Phase::Requested) => {
                if started.elapsed() >= V2_FIRST_RESPONSE_WAIT {
                    crate::logger::log_sync(&format!(
                        "V2: điện thoại không phản hồi sau {}s",
                        started.elapsed().as_secs()
                    ));
                    close_v2_session(&conv_id, crate::socket::SYNC_DISPOSE_OUTDATED);
                    return (V2Outcome::NotStarted("điện thoại không phản hồi Sync V2".into()), None);
                }
            }
            Some(V2Phase::WaitingConfirm) => {
                if !prompted {
                    prompted = true;
                    on_progress(
                        0.10,
                        "📲 Mở Zalo trên điện thoại và bấm 'Đồng bộ' để tiếp tục…".to_string(),
                    );
                }
                if started.elapsed() >= V2_CONFIRM_WAIT {
                    close_v2_session(&conv_id, crate::socket::SYNC_DISPOSE_OUTDATED);
                    set_last_phone_sync_error(Some(
                        "⚠️ Hết thời gian chờ xác nhận đồng bộ trên điện thoại.".into(),
                    ));
                    return (V2Outcome::Finished, None);
                }
            }
            Some(V2Phase::Confirmed | V2Phase::Done) => break,
            Some(V2Phase::Rejected) => {
                close_v2_session(&conv_id, crate::socket::SYNC_DISPOSE_USER_CANCEL);
                set_last_phone_sync_error(Some(
                    "⚠️ Bạn đã từ chối yêu cầu đồng bộ tin nhắn trên điện thoại".into(),
                ));
                return (V2Outcome::Rejected, None);
            }
            Some(V2Phase::Failed) => {
                let code = v2_session_error(&conv_id).unwrap_or(-1);
                close_v2_session(&conv_id, crate::socket::SYNC_DISPOSE_ERROR);
                set_last_phone_sync_error(Some(format!(
                    "⚠️ Zalo trên điện thoại báo lỗi đồng bộ (mã {code})."
                )));
                return (V2Outcome::Finished, None);
            }
            None => return (V2Outcome::NotStarted("phiên đồng bộ bị đóng".into()), None),
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
    crate::logger::log_sync(&format!(
        "V2 điện thoại đã xác nhận sau {}ms",
        started.elapsed().as_millis()
    ));
    on_progress(
        0.12,
        "📲 Điện thoại đã xác nhận — đang nhận danh sách hội thoại…".to_string(),
    );

    // Đợi phiên hội thoại xong (Zalo PC cần danh sách này trước khi xin tin nhắn).
    let conv_wait = std::time::Instant::now();
    while !v2_session_phase(&conv_id).is_none_or(V2Phase::is_final)
        && conv_wait.elapsed() < Duration::from_secs(60)
        && v2_session_idle_secs(&conv_id).unwrap_or(0) < 30
    {
        if cancelled() {
            close_all_v2_sessions(crate::socket::SYNC_DISPOSE_USER_CANCEL);
            return (V2Outcome::Cancelled, None);
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
    let conv_ok = v2_session_phase(&conv_id) == Some(V2Phase::Done);
    crate::logger::log_sync(&format!("V2 phiên hội thoại kết thúc: done={conv_ok}"));
    close_v2_session(
        &conv_id,
        if conv_ok {
            crate::socket::SYNC_DISPOSE_SUCCESS
        } else {
            crate::socket::SYNC_DISPOSE_ERROR
        },
    );

    let ordered = order_partitions_by_recency(threads, resolved, plan);
    if ordered.is_empty() {
        set_last_phone_sync_error(Some(
            "⚠️ Không tìm được hội thoại nào để xin tin nhắn từ điện thoại.".into(),
        ));
        return (V2Outcome::Finished, None);
    }
    crate::logger::log_sync(&format!(
        "V2 kế hoạch: mode={} hội_thoại={} khoảng_thiếu={}",
        if plan.full { "full" } else { "incremental" },
        ordered.len(),
        plan.gaps_used.len()
    ));

    // Bước 2 — 100 tin của 10 hội thoại mới nhất (tempKey gửi ở phiên tin nhắn đầu tiên).
    // Chỉ khi đồng bộ toàn bộ: lần đồng bộ phần thiếu đã ít hội thoại, lấy luôn ở bước 3.
    let mut sessions: Vec<String> = Vec::new();
    // Phiên lấy toàn bộ → (thread_id, from) để biết hội thoại nào cần xin lại khi phiên lỗi.
    let mut session_threads: std::collections::HashMap<String, Vec<(String, i64)>> =
        std::collections::HashMap::new();
    let mut unsent_threads: Vec<(String, i64)> = Vec::new();
    let mut first_msg_temp_key = temp_key.clone();
    if plan.full {
        let recent: Vec<chat::SyncV2Query> = ordered
            .iter()
            .take(V2_RECENT_CONVS)
            .map(|(_, q)| chat::SyncV2Query {
                limit: V2_RECENT_LIMIT,
                ..q.clone()
            })
            .collect();
        match request_v2_with_retry(
            s,
            V2Kind::Message,
            V2_PRIORITY_RECENT,
            &recent,
            &first_msg_temp_key,
            &mut ussidx,
        )
        .await
        {
            Ok(id) => {
                sessions.push(id);
                first_msg_temp_key.clear();
            }
            Err(e) => crate::logger::log_sync(&format!("V2 phiên tin gần đây lỗi: {e}")),
        }
    }

    // Bước 3 — toàn bộ tin (hoặc phần thiếu), mỗi phiên 30 hội thoại.
    let chunks: Vec<&[(String, chat::SyncV2Query)]> = ordered.chunks(V2_CONVS_PER_SESSION).collect();
    let total_chunks = chunks.len();
    let mut failed_requests = 0usize;
    for (i, chunk) in chunks.into_iter().enumerate() {
        if cancelled() {
            close_all_v2_sessions(crate::socket::SYNC_DISPOSE_USER_CANCEL);
            return (V2Outcome::Cancelled, None);
        }
        on_progress(
            0.14 + 0.06 * ((i + 1) as f32 / total_chunks.max(1) as f32),
            format!("📲 Đang xin tin nhắn từ điện thoại ({}/{total_chunks} nhóm hội thoại)…", i + 1),
        );
        let queries: Vec<chat::SyncV2Query> = chunk.iter().map(|(_, q)| q.clone()).collect();
        let members: Vec<(String, i64)> = chunk.iter().map(|(t, q)| (t.clone(), q.from)).collect();
        match request_v2_with_retry(
            s,
            V2Kind::Message,
            V2_PRIORITY_ALL,
            &queries,
            &first_msg_temp_key,
            &mut ussidx,
        )
        .await
        {
            Ok(id) => {
                crate::logger::log_sync(&format!(
                    "V2 phiên {}/{total_chunks}: sync={} hội_thoại={}",
                    i + 1,
                    id.chars().take(8).collect::<String>(),
                    members.len()
                ));
                session_threads.insert(id.clone(), members);
                sessions.push(id);
                first_msg_temp_key.clear();
            }
            Err(e) => {
                failed_requests += 1;
                crate::logger::log_sync(&format!("V2 phiên {}/{total_chunks} lỗi gửi: {e}", i + 1));
                unsent_threads.extend(members);
            }
        }
    }
    crate::logger::log_sync(&format!(
        "V2 đã gửi {} phiên tin nhắn ({} lỗi gửi)",
        sessions.len(),
        failed_requests
    ));
    if sessions.is_empty() {
        set_last_phone_sync_error(Some(
            "⚠️ Máy chủ Zalo không nhận yêu cầu lấy tin nhắn — thử lại sau ít phút.".into(),
        ));
        return (V2Outcome::Finished, None);
    }

    // Chờ các phiên nhận đủ gói (`isLast = 1`).
    let wait_started = std::time::Instant::now();
    let total = sessions.len();
    let mut woken: std::collections::HashSet<String> = std::collections::HashSet::new();
    loop {
        if cancelled() {
            close_all_v2_sessions(crate::socket::SYNC_DISPOSE_USER_CANCEL);
            return (V2Outcome::Cancelled, None);
        }
        let finished = sessions
            .iter()
            .filter(|id| v2_session_phase(id).is_none_or(V2Phase::is_final))
            .count();
        let all_final = finished == total
            && sync_v2_inflight_count() == 0
            && sessions.iter().all(|id| pending_sync_v2_batch_count(id) == 0);
        if all_final {
            break;
        }
        let min_idle = sessions
            .iter()
            .filter(|id| !v2_session_phase(id).is_none_or(V2Phase::is_final))
            .filter_map(|id| v2_session_idle_secs(id))
            .min()
            .unwrap_or(0);
        // Điện thoại im lâu (thường do Zalo trên điện thoại bị đẩy xuống nền) → gửi `cmd 592`
        // đánh thức một lần cho mỗi phiên chưa xong, như Zalo PC khi nhận `mobile idle`.
        if Duration::from_secs(min_idle) >= V2_WAKEUP_AFTER {
            for id in sessions
                .iter()
                .filter(|id| !v2_session_phase(id).is_none_or(V2Phase::is_final))
            {
                if woken.insert(id.clone()) {
                    let ok = crate::socket::send_mobile_wakeup(id);
                    crate::logger::log_sync(&format!(
                        "V2 điện thoại im {min_idle}s → đánh thức sync={} ok={ok}",
                        id.chars().take(8).collect::<String>()
                    ));
                }
            }
        }
        if Duration::from_secs(min_idle) >= V2_STALL_TIMEOUT
            && sync_v2_inflight_count() == 0
        {
            crate::logger::log_sync(&format!(
                "V2 dừng chờ: không có gói mới sau {min_idle}s ({finished}/{total} phiên xong)"
            ));
            break;
        }
        if wait_started.elapsed() >= V2_TOTAL_WAIT {
            crate::logger::log_sync("V2 dừng chờ: quá thời gian tối đa");
            break;
        }
        on_progress(
            0.20 + 0.25 * (finished as f32 / total as f32),
            format!(
                "📥 Đang nhận tin nhắn từ điện thoại: {finished}/{total} phần, {} tin đã nhập…",
                sync_v2_imported_count()
            ),
        );
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    // Gói `isLast` có thể tới sớm hơn các gói song song vài trăm ms.
    tokio::time::sleep(Duration::from_millis(1200)).await;
    let _ = sync_v2_batch_lock().lock().await;

    let mut done = 0usize;
    let mut failed = 0usize;
    let mut outcome = crate::sync_state::SyncOutcome {
        full: plan.full,
        gaps_used: plan.gaps_used.clone(),
        ok_threads: Vec::new(),
        failed_threads: unsent_threads,
    };
    for id in &sessions {
        let phase = v2_session_phase(id);
        let members = session_threads.get(id);
        let ok = phase == Some(V2Phase::Done);
        let reason = if ok {
            done += 1;
            crate::socket::SYNC_DISPOSE_SUCCESS
        } else {
            failed += 1;
            crate::socket::SYNC_DISPOSE_ERROR
        };
        if let Some(members) = members {
            if ok {
                outcome.ok_threads.extend(members.iter().map(|(t, _)| t.clone()));
            } else {
                outcome.failed_threads.extend(members.iter().cloned());
            }
        }
        let line = format!(
            "V2 phiên {}: phase={phase:?} err={:?} imported={} partitions={} idle={:?}s",
            id.chars().take(8).collect::<String>(),
            v2_session_error(id),
            v2_session_imported(id),
            v2_session_partitions(id),
            v2_session_idle_secs(id),
        );
        if ok {
            crate::logger::log_sync(&line);
        } else {
            let tids: Vec<&str> = members
                .map(|m| m.iter().map(|(t, _)| t.as_str()).collect())
                .unwrap_or_default();
            crate::logger::log_sync_error(&format!("{line} CHƯA XONG — hội thoại: {}", tids.join(",")));
        }
        if phase.is_some() {
            close_v2_session(id, reason);
        }
    }
    // Phiên lỗi do chưa nhận đủ: lần sau xin lại từ đầu (không biết đã tới đâu).
    for (_, from) in &mut outcome.failed_threads {
        *from = if plan.full { 0 } else { *from };
    }
    let imported = sync_v2_imported_count();
    let retry_n = outcome.failed_threads.len();
    let total = sessions.len();
    crate::logger::log_sync(&format!(
        "V2 kết thúc: {done}/{total} phiên xong, {failed} chưa xong, {imported} tin đã nhập, {retry_n} hội thoại chờ xin lại"
    ));
    if failed == 0 && failed_requests == 0 {
        set_last_mobile_sync_status(Some(format!(
            "🎉 Đã đồng bộ thành công {imported} tin nhắn từ điện thoại!"
        )));
    } else if imported > 0 || done > 0 {
        set_last_mobile_sync_status(Some(format!(
            "⚠️ Đã đồng bộ {imported} tin nhắn từ điện thoại; {retry_n} hội thoại chưa nhận đủ — bấm Đồng bộ lại, app chỉ xin lại đúng các hội thoại này.",
        )));
    } else {
        set_last_phone_sync_error(Some(
            "⚠️ Điện thoại chưa gửi tin nhắn nào — giữ Zalo trên điện thoại mở rồi thử lại.".into(),
        ));
        return (V2Outcome::Finished, None);
    }
    (V2Outcome::Finished, Some(outcome))
}

/// Đồng bộ qua V1 (`pull_mobile_msg`, cmd 12000) cho điện thoại không hỗ trợ Sync V2.
/// Trả về `true` khi người dùng bấm Dừng hoặc từ chối.
async fn run_sync_v1<F>(s: &Session, uin: &str, on_progress: &mut F) -> bool
where
    F: FnMut(f32, String),
{
    set_last_mobile_sync_status(None);
    let pub_key = generate_sync_public_key_for(uin);
    if pub_key.is_empty() {
        let err = "⚠️ Không tạo được khoá RSA đồng bộ cho điện thoại".to_string();
        set_last_phone_sync_error(Some(err.clone()));
        on_progress(0.15, err);
        return false;
    }
    PHONE_SYNC_V1_REQUESTED.store(true, Ordering::Release);
    let _request = PhoneSyncV1Request;
    match chat::request_phone_sync(s, &pub_key).await {
        Ok(resp) => {
            let ec = resp.get("error_code").and_then(serde_json::Value::as_i64);
            let code = ec.map_or_else(|| "missing".to_owned(), |code| code.to_string());
            crate::logger::log_sync(&format!("V1 pull_mobile_msg response: error_code={code}"));
            if ec != Some(0) {
                let em = resp
                    .get("error_message")
                    .and_then(|v| v.as_str())
                    .unwrap_or("máy chủ từ chối yêu cầu đồng bộ V1");
                let err = format!("⚠️ Yêu cầu đồng bộ V1 thất bại (code {code}): {em}");
                set_last_phone_sync_error(Some(err.clone()));
                on_progress(0.15, err);
                return false;
            }
            on_progress(
                0.15,
                "📲 Đã gửi yêu cầu đồng bộ tới Zalo trên điện thoại — hãy mở Zalo trên điện thoại và bấm 'Đồng bộ'…".to_string(),
            );
        }
        Err(e) => {
            crate::logger::log_sync(&format!("V1 pull_mobile_msg FAIL: {e}"));
            let err = format!("⚠️ Không gửi được yêu cầu đồng bộ tới điện thoại: {e}");
            set_last_phone_sync_error(Some(err.clone()));
            on_progress(0.15, err);
            return false;
        }
    }

    let is_error = |st: &str| st.contains("Lỗi") || st.contains("Không thể") || st.contains("thất bại");
    let deadline = std::time::Instant::now() + Duration::from_secs(90);
    let mut confirmed = false;
    while std::time::Instant::now() < deadline {
        if PHONE_SYNC_CANCEL.load(Ordering::Relaxed) {
            let _ = chat::cancel_phone_sync(s, &pub_key).await;
            return true;
        }
        if let Some(st) = last_mobile_sync_status() {
            if is_error(&st) {
                set_last_phone_sync_error(Some(st.clone()));
                on_progress(0.17, st);
                break;
            } else if st.contains("từ chối") {
                set_last_phone_sync_error(Some(st.clone()));
                let _ = chat::cancel_phone_sync(s, &pub_key).await;
                return true;
            } else if st.contains("đã xác nhận")
                || st.contains("đang nén")
                || st.contains("Đang tải và giải mã")
                || st.contains("thành công")
            {
                confirmed = true;
                on_progress(0.40, st);
                break;
            }
            on_progress(0.20, st);
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }

    let mut ok = false;
    if confirmed {
        // V1: điện thoại nén cả kho tin rồi mới gửi (~4 phút với tài khoản vừa phải).
        let finish = std::time::Instant::now() + Duration::from_secs(600);
        while std::time::Instant::now() < finish {
            if PHONE_SYNC_CANCEL.load(Ordering::Relaxed) {
                let _ = chat::cancel_phone_sync(s, &pub_key).await;
                return true;
            }
            if let Some(st) = last_mobile_sync_status() {
                if st.contains("thành công") {
                    ok = true;
                    on_progress(0.95, st);
                    break;
                } else if is_error(&st) {
                    set_last_phone_sync_error(Some(st.clone()));
                    on_progress(1.0, st);
                    break;
                }
                on_progress(0.70, st);
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }
    if !ok && last_phone_sync_error().is_none() {
        set_last_phone_sync_error(Some(
            "⚠️ Hết thời gian chờ dữ liệu đồng bộ từ điện thoại.".to_string(),
        ));
    }
    if ok {
        let _ = chat::clean_sync(s, &pub_key).await;
    } else {
        let _ = chat::cancel_phone_sync(s, &pub_key).await;
    }
    clear_sync_keys();
    false
}

/// Synchronize messages and retain non-fatal endpoint failures for the completion event.
///
/// # Errors
/// Returns an error when there is no active login or required local persistence fails.
pub(crate) async fn sync_phone_messages_with_report<F>(
    s: &Session,
    poll_state: &tokio::sync::Mutex<chat::PollState>,
    threads: &mut Vec<Thread>,
    send_phone_prompt: bool,
    mut on_progress: F,
) -> Result<PhoneSyncReport>
where
    F: FnMut(f32, String),
{
    if s.login.is_none() {
        anyhow::bail!("chưa đăng nhập");
    }
    let uin = s
        .login
        .as_ref()
        .map(|l| l.uin.as_str())
        .unwrap_or_default()
        .to_string();
    let before_total: usize = threads.iter().map(|t| t.messages.len()).sum();
    let mut warnings = Vec::new();
    // Đồng bộ phần thiếu: các bước tải từ máy chủ cũng chỉ làm với hội thoại có tin mới.
    let mut sync_mode_incremental = false;
    let since_ms = if send_phone_prompt {
        let st = crate::sync_state::load(&uin);
        st.gaps
            .iter()
            .map(|g| g.from)
            .chain(std::iter::once(st.last_sync_success_ts))
            .filter(|ts| *ts > 0)
            .min()
            .map_or(0, |ts| (ts - crate::sync_state::RANGE_MARGIN_MS).max(0))
    } else {
        0
    };

    if send_phone_prompt {
        set_last_mobile_sync_status(None);
        set_last_phone_sync_error(None);
        reset_sync_v2_imported_count();
        // Phiên cũ còn sót (lần bấm trước bị ngắt) → báo điện thoại bỏ (`OutDated`).
        close_all_v2_sessions(crate::socket::SYNC_DISPOSE_OUTDATED);

        on_progress(0.04, "Đang chuẩn bị danh sách hội thoại để đồng bộ…".to_string());
        let prepare_started = std::time::Instant::now();
        let force_full = FORCE_FULL_PHONE_SYNC.swap(false, Ordering::SeqCst);
        let state = crate::sync_state::load(&uin);
        let full = force_full || state.needs_full();
        sync_mode_incremental = !full;
        crate::logger::log_sync(&format!(
            "Sync plan: mode={} force_full={force_full} full_done_ts={} last_success_ts={} last_alive_ts={} gaps={:?} failed_threads={}",
            if full { "full" } else { "incremental" },
            state.full_sync_done_ts,
            state.last_sync_success_ts,
            state.last_alive_ts,
            state.gaps,
            state.failed_threads.len()
        ));
        let mut discovered = Vec::new();
        if !threads.is_empty() && !full {
            // Cần mốc tin cuối mới nhất từ máy chủ để biết hội thoại nào có tin trong khoảng thiếu.
            match chat::get_last_msgs(s, &[]).await {
                Ok(response) => chat::merge_previews(threads, &response),
                Err(error) => warnings.push(format!(
                    "Tải danh sách hội thoại: {}",
                    sync_error_summary(&error)
                )),
            }
        }
        let candidates: &[Thread] = if threads.is_empty() {
            let (friends, groups, recent) = tokio::join!(
                chat::get_friends(s),
                chat::get_groups(s),
                chat::get_last_msgs(s, &[]),
            );
            crate::logger::log_sync(&format!(
                "Phone sync cold start: friends={:?}, groups={:?}, previews_ok={}",
                friends.as_ref().ok().map(Vec::len),
                groups.as_ref().ok().map(Vec::len),
                recent.is_ok()
            ));
            discovered.extend(friends.unwrap_or_default());
            discovered.extend(groups.unwrap_or_default());
            if let Ok(response) = recent {
                chat::merge_previews(&mut discovered, &response);
            }
            discovered.as_slice()
        } else {
            threads.as_slice()
        };
        if PHONE_SYNC_CANCEL.load(Ordering::Relaxed) {
            return Ok(PhoneSyncReport::default());
        }

        // Kế hoạch như Zalo PC: FULL khi chưa đồng bộ toàn bộ lần nào; còn lại chỉ xin các
        // hội thoại có tin trong khoảng thiếu hoặc thuộc phiên lỗi lần trước.
        let mut plan = SyncPlan {
            full,
            ..SyncPlan::default()
        };
        let needed: Vec<Thread> = if full {
            Vec::new()
        } else {
            plan.gaps_used = state.gaps.clone();
            let mut out = Vec::new();
            for t in candidates {
                let from_gap = state.gap_from_for(thread_last_ts_ms(t));
                let from_failed = state
                    .failed_threads
                    .get(&t.id)
                    .or_else(|| state.failed_threads.get(bare_thread_id(&t.id)))
                    .copied();
                let from = match (from_gap, from_failed) {
                    (Some(a), Some(b)) => Some(a.min(b)),
                    (a, b) => a.or(b),
                };
                if let Some(from) = from {
                    plan.from_by_thread.insert(t.id.clone(), from);
                    out.push(t.clone());
                }
            }
            out
        };
        let candidates: &[Thread] = if full { candidates } else { &needed };

        if !full && candidates.is_empty() {
            // `request_aborted_pc` / `no_missing_ms`: không thiếu gì → không hỏi điện thoại.
            crate::logger::log_sync(&format!(
                "Sync: không thiếu tin (no_missing_ms) — bỏ qua điện thoại, xoá {} khoảng thiếu",
                plan.gaps_used.len()
            ));
            crate::sync_state::record_outcome(
                &uin,
                &crate::sync_state::SyncOutcome {
                    full: false,
                    gaps_used: plan.gaps_used.clone(),
                    ..Default::default()
                },
            );
            set_last_mobile_sync_status(Some(
                "✅ Tin nhắn trên máy đã đầy đủ — không cần lấy thêm từ điện thoại.".into(),
            ));
        } else {
            let resolved = chat::resolve_thread_partitions_with_ids(s, candidates).await;
            crate::logger::log_sync(&format!(
                "V2 partition lookup finished: count={}, elapsed_ms={}",
                resolved.len(),
                prepare_started.elapsed().as_millis()
            ));
            if PHONE_SYNC_CANCEL.load(Ordering::Relaxed) {
                return Ok(PhoneSyncReport::default());
            }

            let (v2, outcome) = run_sync_v2(s, candidates, &resolved, &plan, &mut on_progress).await;
            if let Some(outcome) = &outcome {
                crate::sync_state::record_outcome(&uin, outcome);
            }
            match v2 {
                V2Outcome::Finished => {}
                V2Outcome::Cancelled | V2Outcome::Rejected => return Ok(PhoneSyncReport::default()),
                V2Outcome::NotStarted(reason) => {
                    crate::logger::log_sync_error(&format!("V2 không chạy được ({reason}); chuyển sang V1"));
                    if !crate::zproto_host::is_available() {
                        on_progress(
                            0.12,
                            "⚠️ Máy chưa cài Zalo PC → dùng cách đồng bộ cũ (chậm, có thể mất vài phút). Nên cài Zalo PC để đồng bộ nhanh và đầy đủ hơn.".to_string(),
                        );
                    }
                    if run_sync_v1(s, &uin, &mut on_progress).await {
                        return Ok(PhoneSyncReport::default());
                    }
                }
            }
        }
    }
    // Phase 1b: Synchronize pinned conversations from server (/api/pinconvers/list, #87)
    on_progress(
        0.18,
        "📌 Đang đồng bộ danh sách hội thoại đã ghim từ máy chủ Zalo…".to_string(),
    );
    if let Ok(pinned_val) = chat::get_pinned(s).await {
        let pinned_ids = chat::parse_pinned_conversations(&pinned_val);
        chat::apply_pinned_threads(threads, &pinned_ids);
    }

    if send_phone_prompt && PHONE_SYNC_CANCEL.load(Ordering::Relaxed) {
        return Ok(PhoneSyncReport::default());
    }

    // Phase 2: Drain `lp_chat` only when native WebSocket is offline (matches Zalo PC,
    // which relies on WS 510/511 pull instead of web HTTP long-polling when socket is open).
    if !crate::socket::is_connected() {
        on_progress(
            0.22,
            "📥 WebSocket ngoại tuyến — nhận hàng đợi tin nhắn dự phòng qua HTTP…".to_string(),
        );
        for batch_idx in 0..5 {
            if send_phone_prompt && PHONE_SYNC_CANCEL.load(Ordering::Relaxed) {
                return Ok(PhoneSyncReport {
                    warnings,
                    ..PhoneSyncReport::default()
                });
            }
            let lp_res = {
                let mut ps = poll_state.lock().await;
                chat::get_chat_from_polling(s, &mut ps).await
            };
            let lp_resp = match lp_res {
                Ok(response) => response,
                Err(error) => {
                    warnings.push(format!("Hàng đợi tin nhắn: {}", sync_error_summary(&error)));
                    break;
                }
            };
            chat::merge_previews(threads, &lp_resp);
            if let Some(data_node) = lp_resp.get("data") {
                crate::unread::merge_read_points(threads, data_node);
            }
            let data_node = lp_resp.get("data").unwrap_or(&lp_resp);
            let more = data_node
                .get("more")
                .and_then(serde_json::Value::as_i64)
                .unwrap_or(0);
            let has_reset = data_node
                .get("resetLastActionId")
                .and_then(serde_json::Value::as_str)
                .is_some_and(|r| !r.is_empty() && r != "0");
            on_progress(
                0.22 + (batch_idx as f32 + 1.0) * 0.04,
                format!("📥 Đã nhận lô hàng đợi #{} từ điện thoại…", batch_idx + 1),
            );
            if more == 0 && !has_reset {
                break;
            }
        }
    }

    // Phase 3: Batch-query `/api/preloadconvers/get-last-msgs` across all 1-1 and group conversations
    on_progress(
        0.45,
        "🔄 Đang đồng bộ tin nhắn các cuộc trò chuyện 1-1 & nhóm…".to_string(),
    );
    match chat::get_last_msgs(s, &[]).await {
        Ok(response) => chat::merge_previews(threads, &response),
        Err(error) => warnings.push(format!(
            "Tải danh sách hội thoại: {}",
            sync_error_summary(&error)
        )),
    }
    // Đồng bộ phần thiếu: danh sách gần đây ở trên đã đủ; chỉ lần đồng bộ toàn bộ mới quét
    // xem trước của mọi hội thoại.
    let known_ids: Vec<String> = threads
        .iter()
        .filter(|t| !t.id.is_empty() && !sync_mode_incremental)
        .map(|t| {
            if t.is_group && !t.id.starts_with('g') && !t.id.starts_with("group_") {
                format!("g{}", t.id)
            } else {
                t.id.clone()
            }
        })
        .collect();
    let chunks: Vec<&[String]> = known_ids.chunks(25).collect();
    let total_chunks = chunks.len().max(1);
    for (idx, chunk) in chunks.into_iter().enumerate() {
        if send_phone_prompt && PHONE_SYNC_CANCEL.load(Ordering::Relaxed) {
            break;
        }
        match chat::get_last_msgs(s, chunk).await {
            Ok(response) => chat::merge_previews(threads, &response),
            Err(error) => warnings.push(format!(
                "Tải tin nhắn xem trước lô {}: {}",
                idx + 1,
                sync_error_summary(&error)
            )),
        }
        let frac = 0.45 + 0.25 * ((idx + 1) as f32 / total_chunks as f32);
        on_progress(
            frac,
            format!(
                "🔄 Đang đồng bộ hội thoại 1-1 & nhóm ({}/{total_chunks} nhóm lô)…",
                idx + 1
            ),
        );
        tokio::time::sleep(Duration::from_millis(120)).await;
    }

    // Phase 4: Sync Cloud & group conversations via `/api/cm/getrecentv2` + `/api/cm/getoldv2`
    let send2me_id = s
        .login
        .as_ref()
        .map(|l| l.send2me_id.clone())
        .unwrap_or_default();
    let cm_targets: Vec<usize> = threads
        .iter()
        .enumerate()
        .filter(|(_, t)| {
            !t.id.is_empty()
                && (t.is_group
                    || t.name.contains("Cloud của tôi")
                    || (!send2me_id.is_empty() && t.id == send2me_id))
                && (!sync_mode_incremental || thread_last_ts_ms(t) >= since_ms)
        })
        .map(|(i, _)| i)
        .collect();
    crate::logger::log_sync(&format!(
        "Sync máy chủ: incremental={sync_mode_incremental} xem_trước_lô={} nhóm/Cloud={}",
        known_ids.len().div_ceil(25),
        cm_targets.len()
    ));
    let total_cm = cm_targets.len().max(1);
    for (pos, tidx) in cm_targets.into_iter().enumerate() {
        if send_phone_prompt && PHONE_SYNC_CANCEL.load(Ordering::Relaxed) {
            break;
        }
        let (tid, tname) = {
            let t = &threads[tidx];
            (t.id.clone(), t.name.clone())
        };
        let frac = 0.70 + 0.25 * ((pos + 1) as f32 / total_cm as f32);
        on_progress(
            frac,
            format!("☁️ Đang đồng bộ lịch sử: {tname} ({}/{total_cm})…", pos + 1),
        );
        match chat::get_cloud_messages(s, &tid, "0", false, PAGE).await {
            Ok(response) => {
                chat::merge_group_history(&mut threads[tidx], &response);
                let (has_more, is_old, last_msg_id) = chat::parse_cloud_page_meta(&response);
                if has_more {
                    if let Some(oldest) = last_msg_id.or_else(|| next_cursor(&threads[tidx], "")) {
                        match chat::get_cloud_messages(s, &tid, &oldest, is_old, PAGE).await {
                            Ok(old_response) => {
                                chat::merge_group_history(&mut threads[tidx], &old_response);
                            }
                            Err(error) if chat::is_cloud_stop_retry(&error) => {}
                            Err(error) => warnings.push(format!(
                                "Tải trang lịch sử Cloud/Nhóm: {}",
                                sync_error_summary(&error)
                            )),
                        }
                    } else {
                        warnings.push(
                            "Cloud/Nhóm: máy chủ báo còn lịch sử nhưng không có mốc phân trang"
                                .into(),
                        );
                    }
                }
            }
            Err(error) if chat::is_cloud_stop_retry(&error) => {}
            Err(error) => warnings.push(format!(
                "Tải lịch sử Cloud/Nhóm: {}",
                sync_error_summary(&error)
            )),
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
    }

    // Phase 5: Resolve contact/group display names, deduplicate, and persist to per-account SQLite & cache
    let uin_str = s.login.as_ref().map(|l| l.uin.clone()).unwrap_or_default();
    let db_path = store::db_path_for_account(&uin_str);
    on_progress(
        0.96,
        format!("💾 Đang lưu tin nhắn đã đồng bộ vào cơ sở dữ liệu {db_path}…"),
    );
    chat::resolve_thread_names(s, threads).await;
    chat::deduplicate_threads(threads, None);

    let mut snapshot = threads.clone();
    let db_path_clone = db_path.clone();
    let uin_for_cache = uin_str.clone();
    let (db_added, hydrated_threads) = tokio::task::spawn_blocking(move || -> Result<(usize, Vec<Thread>)> {
        let mut st = MessageStore::open(&db_path_clone)?;
        let n = store::persist_threads(&mut st, &snapshot)?;
        // Hydrate ngược từ SQLite để nạp toàn bộ tin nhắn 1-1 & nhóm vừa giải mã
        // từ Sync V2/V1 trước khi ghi `accounts/<uin>_threads.json`.
        let _ = st.hydrate_threads(&mut snapshot, 100);
        chat::save_threads_cache_for(&uin_for_cache, &snapshot);
        Ok((n, snapshot))
    })
    .await??;
    *threads = hydrated_threads;
    chat::resolve_thread_names(s, threads).await;
    chat::deduplicate_threads(threads, None);
    chat::save_threads_cache_for(&uin_str, threads);
    let after_total: usize = threads.iter().map(|t| t.messages.len()).sum();
    let mobile_added = if send_phone_prompt { sync_v2_imported_count() } else { 0 };
    let added = (db_added + mobile_added).max(after_total.saturating_sub(before_total));
    let active_threads = threads.iter().filter(|t| !t.messages.is_empty()).count();
    let final_msg = if !warnings.is_empty() {
        format!(
            "⚠️ Đồng bộ chưa đầy đủ: +{added} tin nhắn ({active_threads} hội thoại), {} lỗi tải dữ liệu (vd. {})",
            warnings.len(),
            warnings[0]
        )
    } else if let Some(phone_note) = send_phone_prompt
        .then(|| last_phone_sync_error().or_else(last_mobile_sync_status))
        .flatten()
    {
        format!(
            "{phone_note} · Đã đồng bộ Cloud/Nhóm: +{added} tin nhắn ({active_threads} hội thoại)"
        )
    } else {
        format!("Đã tải lịch sử từ máy chủ Zalo: +{added} tin nhắn ({active_threads} hội thoại).")
    };
    on_progress(1.0, final_msg);
    Ok(PhoneSyncReport {
        added,
        active_threads,
        warnings,
    })
}

const XZ_MAGIC: [u8; 6] = [0xFD, b'7', b'z', b'X', b'Z', 0x00];

fn find_subslice(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

/// Thử đọc mục lục (TOC) bắt đầu từ `offset`: `u32 n_files` rồi lặp `u32 name_len, name, u32 size`.
/// Trả về `None` nếu dữ liệu không giống một TOC hợp lệ.
fn try_parse_toc(d: &[u8], mut offset: usize, le: bool) -> Option<(Vec<(String, usize)>, usize)> {
    let rd = |b: &[u8]| -> u32 {
        let a: [u8; 4] = b.try_into().unwrap_or_default();
        if le { u32::from_le_bytes(a) } else { u32::from_be_bytes(a) }
    };
    let n_files = rd(d.get(offset..offset + 4)?) as usize;
    offset += 4;
    if n_files == 0 || n_files > 200_000 {
        return None;
    }
    let mut toc = Vec::with_capacity(n_files.min(4096));
    for _ in 0..n_files {
        let name_len = rd(d.get(offset..offset + 4)?) as usize;
        offset += 4;
        if name_len == 0 || name_len > 512 {
            return None;
        }
        let name_b = d.get(offset..offset + name_len)?;
        if name_b.iter().any(|&c| c < 0x20 || c == 0x7f) {
            return None;
        }
        let name = String::from_utf8(name_b.to_vec()).ok()?;
        offset += name_len;
        let size = rd(d.get(offset..offset + 4)?) as usize;
        offset += 4;
        toc.push((name, size));
    }
    Some((toc, offset))
}

/// Đọc header container `ZDB4.0` của gói đồng bộ điện thoại.
/// Zalo có ít nhất 2 biến thể: byte thứ 7 = 0 (cũ, TOC ở offset 14, big-endian) và = 1 (mới).
/// Với biến thể chưa biết bố cục, dò TOC ở các offset gần đầu file và chọn cách đọc
/// kết thúc đúng tại (hoặc ngay trước) đầu luồng XZ.
fn parse_backup_container_toc(d: &[u8]) -> Result<(Vec<(String, usize)>, usize)> {
    if d.len() < 18 || &d[..6] != b"ZDB4.0" {
        anyhow::bail!("invalid backup container magic (bytes={})", d.len());
    }
    let variant = d[6];
    let xz_pos = find_subslice(&d[..d.len().min(16 << 20)], &XZ_MAGIC);
    crate::logger::log_sync(&format!(
        "backup container: variant={variant} len={} xz_at={xz_pos:?}",
        d.len()
    ));

    // Bố cục đã biết trước.
    if variant == 0 {
        if let Some(r) = try_parse_toc(d, 14, false) {
            return Ok(r);
        }
    }

    // Dò: mọi offset 7..=64, cả BE và LE; ưu tiên TOC kết thúc sát đầu XZ.
    let mut best: Option<(usize, (Vec<(String, usize)>, usize))> = None;
    for off in 7..=64usize {
        for le in [false, true] {
            let Some((toc, end)) = try_parse_toc(d, off, le) else { continue };
            let names_ok = toc
                .iter()
                .filter(|(n, _)| n.ends_with(".db") || n.contains('/') || n.contains('\\'))
                .count()
                * 2
                >= toc.len();
            if !names_ok {
                continue;
            }
            let gap = match xz_pos {
                Some(x) if x >= end => x - end,
                Some(_) => continue,
                None => usize::MAX / 2,
            };
            if gap > 4096 {
                continue;
            }
            crate::logger::log_sync(&format!(
                "backup container: TOC hợp lệ off={off} le={le} files={} gap={gap}",
                toc.len()
            ));
            if best.as_ref().map_or(true, |(g, _)| gap < *g) {
                best = Some((gap, (toc, end)));
            }
        }
    }
    best.map(|(_, r)| r).ok_or_else(|| {
        anyhow::anyhow!("không đọc được mục lục gói đồng bộ (variant={variant})")
    })
}

fn backup_photo_url(content: &str, attachment: Option<&[u8]>) -> Option<String> {
    fn is_photo_url(candidate: &str) -> bool {
        let Ok(parsed) = reqwest::Url::parse(candidate) else {
            return false;
        };
        parsed.scheme() == "https"
            && parsed.username().is_empty()
            && parsed.password().is_none()
            && parsed.port().is_none()
            && parsed.host_str().is_some_and(|host| {
                host.ends_with(".zdn.vn") || host.ends_with(".zadn.vn")
            })
            && crate::chat::is_zalo_photo_cdn_url(candidate)
    }

    if let Some(att) = attachment.and_then(|bytes| {
        parse_proto_metadata(bytes)
            .and_then(|(mut attachments, _)| (attachments.len() == 1).then(|| attachments.remove(0)))
            .or_else(|| parse_proto_attach(bytes))
    }) {
        if let Some(url) = [att.href, att.thumb].into_iter().flatten().find(|url| is_photo_url(url)) {
            return Some(url);
        }
    }

    // Older backups can carry a single CDN URL inside a binary record or JSON text.
    // If the record is ambiguous, leave it unresolved instead of showing another photo.
    let structured_content = content.starts_with(['{', '[']).then_some(content);
    let binary = attachment.map(String::from_utf8_lossy);
    let mut found = is_photo_url(content).then(|| content.to_owned());
    for source in binary.as_deref().into_iter().chain(structured_content) {
        let unescaped = source.replace(r"\/", "/");
        for (start, _) in unescaped.match_indices("https://") {
            let tail = &unescaped[start..];
            let end = tail
                .find(|c: char| {
                    !c.is_ascii_graphic() || matches!(c, '"' | '\'' | '\\' | '<' | '>' | '{' | '}' | '[' | ']' | ')')
                })
                .unwrap_or(tail.len());
            let url = &tail[..end];
            if is_photo_url(url) {
                if found.as_deref().is_some_and(|previous| previous != url) {
                    return None;
                }
                found = Some(url.to_owned());
            }
        }
    }
    found
}

/// Download, decrypt, decompress and ingest a mobile backup container (.db.crypt)
/// into `accounts/<uin>_history.db` and hydrate `accounts/<uin>_threads.json`.
pub async fn import_mobile_backup_container(
    s: &Session,
    url: &str,
    encrypted_key: &str,
) -> Result<usize> {
    use aes::cipher::{BlockDecryptMut, KeyIvInit};
    use base64::Engine;
    use rsa::Pkcs1v15Encrypt;
    use rusqlite::Connection;
    use serde_json::json;
    use std::collections::{HashMap, HashSet};
    use std::io::Cursor;
    use crate::store::StoredMessage;

    if url.is_empty() {
        anyhow::bail!("empty backup url");
    }

    // Gói V1 có thể tới vài phút sau khi vòng chờ đã kết thúc và xoá khoá khỏi bộ nhớ
    // (điện thoại tự thử lại sau lỗi tạm). Khoá RSA là khoá cố định của tài khoản, lưu
    // trên ổ, nên nạp lại thay vì bỏ gói.
    let (priv_key, pub_key_b64) = match get_sync_keys() {
        Some(keys) => keys,
        None => {
            let uin = s.login.as_ref().map(|l| l.uin.clone()).unwrap_or_default();
            if uin.is_empty() || !crate::account_manager::sync_rsa_path_for(&uin).is_file() {
                anyhow::bail!("Không tìm thấy khoá RSA phiên đồng bộ hiện tại");
            }
            crate::logger::log_sync("backup: khoá RSA không còn trong bộ nhớ, nạp lại từ ổ");
            generate_sync_public_key_for(&uin);
            get_sync_keys()
                .ok_or_else(|| anyhow::anyhow!("Không nạp lại được khoá RSA đồng bộ"))?
        }
    };

    let raw_key = if !encrypted_key.is_empty() {
        let enc_bytes = base64::engine::general_purpose::STANDARD.decode(encrypted_key)?;
        priv_key.decrypt(Pkcs1v15Encrypt, &enc_bytes)?
    } else {
        anyhow::bail!("encrypted_key is empty");
    };

    let uin = s.login.as_ref().map(|l| l.uin.clone()).unwrap_or_default();
    let sek = s.zpw_sek.clone().unwrap_or_default();
    let cookie_hdr = format!("zpw_sek={sek}; zpw_uin={uin}");

    let resp = s
        .http
        .get(url)
        .header("Cookie", cookie_hdr)
        .header("User-Agent", "ZaloPC-win32-26.11.12")
        .send()
        .await?;

    if !resp.status().is_success() {
        anyhow::bail!("failed to download backup: HTTP {}", resp.status());
    }

    let crypt_data = resp.bytes().await?;
    if crypt_data.len() < 48 {
        anyhow::bail!("backup file too small: {} bytes", crypt_data.len());
    }

    let hex_key: String = raw_key.iter().map(|b| format!("{:02X}", b)).collect();
    let key_32 = &hex_key.as_bytes()[..32];
    type Aes256CbcDec = cbc::Decryptor<aes::Aes256>;

    let chunk_size = 65536;
    let iv_zero = [0u8; 16];
    let mut decrypted = Vec::with_capacity(crypt_data.len());

    for chunk in crypt_data.chunks(chunk_size) {
        let rem = chunk.len() % 16;
        let aligned_len = chunk.len() - rem;
        let mut buf = chunk[..aligned_len].to_vec();

        let dec = Aes256CbcDec::new(key_32.into(), &iv_zero.into());
        dec.decrypt_padded_mut::<cipher::block_padding::NoPadding>(&mut buf)
            .map_err(|e| anyhow::anyhow!("{e:?}"))?;

        decrypted.extend_from_slice(&buf);
        if rem > 0 {
            decrypted.extend_from_slice(&chunk[aligned_len..]);
        }
    }

    let (raw_toc, toc_end) = parse_backup_container_toc(&decrypted)?;

    let mut toc = Vec::new();
    let mut fids = Vec::new();
    let mut gids = Vec::new();
    for (raw_name, size) in raw_toc {
        let safe_name = std::path::Path::new(&raw_name)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_string();
        if safe_name.is_empty() {
            toc.push((String::new(), size));
            continue;
        }
        let stem = safe_name.trim_end_matches(".db");
        if stem.starts_with("group_") {
            if let Ok(gid) = stem[6..].parse::<i64>() {
                gids.push(gid);
            }
        } else if let Ok(fid) = stem.parse::<i64>() {
            fids.push(fid);
        }
        toc.push((safe_name, size));
    }

    if toc_end >= decrypted.len() {
        anyhow::bail!("corrupted container: toc extends beyond payload");
    }
    let xz_start = find_subslice(&decrypted[toc_end..], &XZ_MAGIC)
        .map(|p| toc_end + p)
        .unwrap_or(toc_end);
    let xz_slice = &decrypted[xz_start..];
    let end_pos = xz_slice
        .windows(2)
        .rposition(|w| w == b"YZ")
        .ok_or_else(|| anyhow::anyhow!("XZ footer not found"))?
        + 2;

    let mut cursor = Cursor::new(&xz_slice[..end_pos]);
    let mut payload = Vec::new();
    lzma_rs::xz_decompress(&mut cursor, &mut payload)?;

    let temp_dir = std::env::temp_dir().join(format!(
        "ctdozlite_sync_{}",
        crate::param_cipher::random_hex(8)
    ));
    let _ = std::fs::create_dir_all(&temp_dir);

    let mut curr_offset = 0;
    let mut extracted_files: Vec<(String, std::path::PathBuf, Option<i64>, bool)> = Vec::new();
    let mut seen_fids: HashSet<i64> = fids.iter().copied().collect();
    let mut all_fids: Vec<i64> = fids.clone();

    for (name, size) in &toc {
        if curr_offset + size > payload.len() {
            break;
        }
        let db_bytes = &payload[curr_offset..curr_offset + size];
        curr_offset += size;
        if name.is_empty() {
            continue;
        }
        let stem = name.trim_end_matches(".db");
        let is_group_db = stem.starts_with("group_");
        let file_fid = if is_group_db {
            None
        } else {
            stem.parse::<i64>().ok()
        };
        let temp_db_path = temp_dir.join(name);
        if std::fs::write(&temp_db_path, db_bytes).is_err() {
            continue;
        }
        if let Ok(conn) = Connection::open(&temp_db_path) {
            if let Ok(mut stmt) =
                conn.prepare("SELECT DISTINCT SenderId FROM ChatContent WHERE SenderId > 0")
            {
                if let Ok(rows) = stmt.query_map([], |row| row.get::<_, i64>(0)) {
                    for sid in rows.flatten() {
                        if sid > 0 && seen_fids.insert(sid) {
                            all_fids.push(sid);
                        }
                    }
                }
            }
        }
        extracted_files.push((name.clone(), temp_db_path, file_fid, is_group_db));
    }

    let mut fid_to_uid: HashMap<i64, String> = HashMap::new();
    let mut id_map: HashMap<String, String> = HashMap::new();
    let fid_chunks: Vec<&[i64]> = if all_fids.is_empty() {
        Vec::new()
    } else {
        all_fids.chunks(200).collect()
    };
    let gid_chunks: Vec<&[i64]> = if gids.is_empty() {
        Vec::new()
    } else {
        gids.chunks(200).collect()
    };
    let n_calls = fid_chunks.len().max(gid_chunks.len());
    for i in 0..n_calls {
        let f_slice = fid_chunks.get(i).copied().unwrap_or(&[]);
        let g_slice = gid_chunks.get(i).copied().unwrap_or(&[]);
        let noise_body = json!({
            "fids": f_slice,
            "gids": g_slice
        });
        let enc_params = s.encoded_params(&noise_body)?;
        let znoise_url = format!("https://zwid.api.zalo.me/api/znoise?{}", s.common_params());
        let resp = s.post_form(&znoise_url, format!("params={enc_params}")).await?;
        let dec = s.maybe_decrypt(resp, s.session_key_bytes()).await;
        if let Some(data) = dec.get("data") {
            if let Some(arr) = data.get("fids").and_then(|v| v.as_array()) {
                for (fid, thread_id_val) in f_slice.iter().zip(arr.iter()) {
                    if let Some(tid) = thread_id_val.as_str() {
                        let tid_str = tid.trim().to_string();
                        if !tid_str.is_empty() {
                            fid_to_uid.insert(*fid, tid_str.clone());
                            if fids.contains(fid) {
                                id_map.insert(format!("{fid}.db"), tid_str);
                            }
                        }
                    }
                }
            }
            if let Some(arr) = data.get("gids").and_then(|v| v.as_array()) {
                for (gid, thread_id_val) in g_slice.iter().zip(arr.iter()) {
                    if let Some(tid) = thread_id_val.as_str() {
                        let tid_str = tid.trim().to_string();
                        if !tid_str.is_empty() {
                            id_map.insert(format!("group_{gid}.db"), tid_str);
                        }
                    }
                }
            }
        }
    }

    crate::logger::log_sync(&format!(
        "backup: {} bytes giải nén, {} file trong gói, {} file tách được, map được {} hội thoại",
        payload.len(),
        toc.len(),
        extracted_files.len(),
        id_map.len()
    ));
    let db_path = crate::store::db_path_for_account(&uin);
    let mut store = crate::store::MessageStore::open(&db_path)?;

    let my_uid = s.login.as_ref().map(|l| l.uin.clone()).unwrap_or_default();
    let my_name = s.login.as_ref().map(|l| l.display_name.clone()).unwrap_or_else(|| "Tôi".into());
    let mut cached_threads = crate::chat::load_threads_cache_for(&uin);
    let mut total_imported = 0;
    let mut imported_photo_sources = 0;
    let mut photos_without_source = 0;

    for (name, temp_db_path, file_fid, is_group_db) in extracted_files {
        let Some(thread_id) = id_map.get(&name).cloned() else {
            continue;
        };

        if !thread_id.is_empty() && !cached_threads.iter().any(|t| t.id == thread_id) {
            let short: String = thread_id.chars().take(8).collect();
            cached_threads.push(Thread {
                id: thread_id.clone(),
                name: format!("Hội thoại {short}"),
                is_group: is_group_db,
                ..Default::default()
            });
        }

        let Ok(conn) = Connection::open(&temp_db_path) else {
            continue;
        };

        let Ok(mut stmt) = conn.prepare(
            "SELECT SenderId, CliMsgId, GlbMsgId, MsgStatus, MsgType, TimeStamp, MsgContent, BinNet 
             FROM ChatContent ORDER BY TimeStamp ASC",
        ) else {
            continue;
        };

        let Ok(rows) = stmt.query_map([], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, i64>(3)?,
                row.get::<_, i64>(4)?,
                row.get::<_, i64>(5)?,
                row.get::<_, Option<String>>(6)?,
                row.get::<_, Option<Vec<u8>>>(7)?,
            ))
        }) else {
            continue;
        };

        for r in rows.flatten() {
            let (sender_id_num, cli_msg_id, glb_msg_id, _status, msg_type_num, ts, content_opt, bin_net_opt) = r;
            let mapped_sender = fid_to_uid.get(&sender_id_num);
            let is_outgoing = mapped_sender.is_some_and(|u| !my_uid.is_empty() && u == &my_uid)
                || (!is_group_db && file_fid.is_some_and(|f| sender_id_num > 0 && sender_id_num != f));
            let sender_id = if is_outgoing {
                my_uid.clone()
            } else if let Some(u) = mapped_sender {
                u.clone()
            } else if !is_group_db {
                thread_id.clone()
            } else {
                sender_id_num.to_string()
            };
            let sender_name = if is_outgoing { my_name.clone() } else { String::new() };

            let msg_id = if glb_msg_id > 0 {
                glb_msg_id.to_string()
            } else {
                cli_msg_id.to_string()
            };

            let mut text = content_opt.unwrap_or_default().trim().to_string();
            let mut msg_type = "webchat".to_string();
            let photo_url = if msg_type_num == 3 || text == "[Hình ảnh]" {
                msg_type = "chat.photo".to_string();
                let url = backup_photo_url(&text, bin_net_opt.as_deref());
                if text.is_empty()
                    || url.as_deref() == Some(text.as_str())
                    || (url.is_some() && text.starts_with('{'))
                {
                    text = "[Hình ảnh]".to_string();
                }
                url
            } else {
                None
            };

            if text.is_empty() {
                if let Some(bn) = &bin_net_opt {
                    let s_latin = String::from_utf8_lossy(bn);
                    if let Some(pos) = s_latin.find("maps.app.goo.gl") {
                        msg_type = "chat.link".to_string();
                        let sub = &s_latin[pos..];
                        let end_url = sub.find(['"', '}', '\\', ' ']).unwrap_or(sub.len());
                        let url = format!("https://{}", &sub[..end_url]);
                        text = format!("Tôi đang trên đường tới. Bạn có thể xem tiến độ đi đường và thời gian đến của tôi trên Maps: {url}");
                    } else if msg_type_num == 10 {
                        msg_type = "chat.sticker".to_string();
                        text = "[Nhãn dán]".to_string();
                    } else if msg_type_num == 12 {
                        msg_type = "chat.link".to_string();
                        text = "[Liên kết]".to_string();
                    }
                }
            }

            if text.is_empty() {
                if msg_type_num == 10 {
                    text = "[Nhãn dán]".to_string();
                } else if msg_type_num == 12 {
                    text = "[Liên kết]".to_string();
                }
            }

            let sm = StoredMessage {
                msg_id,
                thread_id: thread_id.clone(),
                sender_id,
                sender_name,
                text,
                msg_type,
                ts,
                is_outgoing,
                raw_json: String::new(),
            };

            if store.upsert_message(&sm).unwrap_or(false) {
                total_imported += 1;
            }
            if let Some(url) = photo_url {
                imported_photo_sources += usize::from(store.fill_backup_photo_source(
                    &sm.thread_id, &sm.msg_id, &url,
                ).unwrap_or(false));
            } else if sm.msg_type == "chat.photo" {
                photos_without_source += 1;
            }
        }
    }

    crate::logger::log_sync(&format!(
        "backup: {imported_photo_sources} nguồn ảnh đã lưu, {photos_without_source} tin ảnh trong gói thiếu nguồn"
    ));
    let _ = std::fs::remove_dir_all(&temp_dir);

    let _ = store.hydrate_threads(&mut cached_threads, 50);
    crate::chat::save_threads_cache_for(&uin, &cached_threads);

    // Notify Zalo server and phone that snapshot is downloaded, dismissing mobile spinner
    let _ = crate::chat::clean_sync(s, &pub_key_b64).await;
    clear_sync_keys();

    Ok(total_imported)
}

// ---------------------------------------------------------------------------------------------
// Sync V2 — nhiều phiên song song, đúng mô hình `SessionManager` của Zalo PC 26.11.20
// (`shared-worker.js`): mỗi phiên (`syncId`) có cặp khóa ephemeral `ek` RIÊNG
// (`genSyncKeyPair()` trong constructor của session), dùng chung identity key `ik`
// của tài khoản. Metadata (batchType 2) của phiên nào chỉ giải mã được bằng `ek` của
// phiên đó, và gói tin nhắn (batchType 1) dùng `sessionRecord` lấy từ metadata của
// chính phiên đó.
// ---------------------------------------------------------------------------------------------

/// Loại dữ liệu một phiên Sync V2 xin từ điện thoại (`req.type` trong `cmd 590`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum V2Kind {
    /// `type: "conversation"` — danh sách hội thoại (bước đầu, điện thoại xác nhận ở bước này).
    Conversation,
    /// `type: "message"` — tin nhắn của tối đa 30 hội thoại.
    Message,
}

/// Trạng thái một phiên Sync V2, theo `sessionStep` + `Do.b` (MobileStatus) của Zalo PC.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum V2Phase {
    /// Đã gửi `cmd 590`, chưa có phản hồi từ điện thoại.
    Requested,
    /// Điện thoại đang hiện hộp xác nhận (`status 3`).
    WaitingConfirm,
    /// Điện thoại đã xác nhận / tự xác nhận (`status 4 | 5`) hoặc đã gửi gói đầu tiên.
    Confirmed,
    /// Đã nhận gói `isLast = 1` của phiên.
    Done,
    /// Điện thoại báo lỗi cho cả phiên.
    Failed,
    /// Người dùng bấm từ chối trên điện thoại.
    Rejected,
}

impl V2Phase {
    fn rank(self) -> u8 {
        match self {
            V2Phase::Requested => 0,
            V2Phase::WaitingConfirm => 1,
            V2Phase::Confirmed => 2,
            V2Phase::Done | V2Phase::Failed | V2Phase::Rejected => 3,
        }
    }

    /// Phiên đã kết thúc (xong, lỗi hoặc bị từ chối).
    pub fn is_final(self) -> bool {
        self.rank() == 3
    }
}

#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
pub struct SyncV2Keys {
    pub ik_pub: String,
    pub ik_priv: String,
    pub ek_pub: String,
    pub ek_priv: String,
}

#[derive(Debug, Clone)]
struct V2Identity {
    ik_pub: Vec<u8>,
    ik_priv: Vec<u8>,
}

struct V2Session {
    kind: V2Kind,
    ek_pub: Vec<u8>,
    ek_priv: Vec<u8>,
    session_record: Option<Vec<u8>>,
    phase: V2Phase,
    partitions: usize,
    last_activity: std::time::Instant,
    error: Option<i64>,
    imported: usize,
}

/// Identity key `ik` của tài khoản đang đăng nhập (đọc từ `sync_identity.json`).
static V2_IDENTITY: std::sync::Mutex<Option<V2Identity>> = std::sync::Mutex::new(None);

static V2_SESSIONS: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<String, V2Session>>,
> = std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::HashMap::new()));

fn v2_identity(host: &crate::zproto_host::ZprotoHost, uin: &str) -> Result<V2Identity> {
    if let Some(id) = V2_IDENTITY.lock().ok().and_then(|g| g.clone()) {
        return Ok(id);
    }
    let (ik_pub, ik_priv) = load_or_create_identity_key(host, uin)?;
    let id = V2Identity { ik_pub, ik_priv };
    if let Ok(mut g) = V2_IDENTITY.lock() {
        *g = Some(id.clone());
    }
    Ok(id)
}

/// Mở một phiên Sync V2 mới: sinh `syncId` 32 ký tự base62 (`generateRandomString(32)`) và
/// cặp khóa `ek` riêng cho phiên. Trả về `(sync_id, keys)` để dựng `cmd 590`.
///
/// # Errors
/// Lỗi khi không nạp được module đồng bộ của Zalo PC hoặc không sinh được khóa.
pub fn open_v2_session(uin: &str, kind: V2Kind, partitions: usize) -> Result<(String, SyncV2Keys)> {
    // QUAN TRỌNG (đúng Zalo PC `genSyncKeyPair`): ik là IDENTITY key cố định của tài khoản,
    // chỉ ek là ephemeral. Gen ik mới mỗi lần khiến điện thoại thấy thiết bị lạ.
    let host = crate::zproto_host::ZprotoHost::load()?;
    let id = v2_identity(&host, uin)?;
    let (ek_pub, ek_priv) = host.generate_keypair()?;
    let sync_id = crate::param_cipher::random_base62(32);
    use base64::Engine;
    let keys = SyncV2Keys {
        ik_pub: base64::engine::general_purpose::STANDARD.encode(&id.ik_pub),
        ik_priv: hex_encode(&id.ik_priv),
        ek_pub: base64::engine::general_purpose::STANDARD.encode(&ek_pub),
        ek_priv: hex_encode(&ek_priv),
    };
    if let Ok(mut m) = V2_SESSIONS.lock() {
        m.insert(
            sync_id.clone(),
            V2Session {
                kind,
                ek_pub,
                ek_priv,
                session_record: None,
                phase: V2Phase::Requested,
                partitions,
                last_activity: std::time::Instant::now(),
                error: None,
                imported: 0,
            },
        );
    }
    Ok((sync_id, keys))
}

/// True khi `sync_id` là một phiên ZepLao đang mở (chưa gửi `cmd 591`).
pub fn is_v2_session_open(sync_id: &str) -> bool {
    !sync_id.is_empty() && V2_SESSIONS.lock().map(|m| m.contains_key(sync_id)).unwrap_or(false)
}

/// True khi còn ít nhất một phiên Sync V2 đang mở.
pub fn any_v2_session_open() -> bool {
    V2_SESSIONS.lock().map(|m| !m.is_empty()).unwrap_or(false)
}

pub fn v2_session_kind(sync_id: &str) -> Option<V2Kind> {
    V2_SESSIONS.lock().ok()?.get(sync_id).map(|s| s.kind)
}

pub fn v2_session_phase(sync_id: &str) -> Option<V2Phase> {
    V2_SESSIONS.lock().ok()?.get(sync_id).map(|s| s.phase)
}

/// Số hội thoại phiên xin (để hiện tiến độ).
pub fn v2_session_partitions(sync_id: &str) -> usize {
    V2_SESSIONS
        .lock()
        .ok()
        .and_then(|m| m.get(sync_id).map(|s| s.partitions))
        .unwrap_or(0)
}

/// Mã lỗi điện thoại báo cho phiên (nếu có).
pub fn v2_session_error(sync_id: &str) -> Option<i64> {
    V2_SESSIONS.lock().ok()?.get(sync_id).and_then(|s| s.error)
}

/// Cập nhật trạng thái phiên. Không lùi trạng thái (vd. `Done` không quay về `Confirmed`).
pub fn set_v2_session_phase(sync_id: &str, phase: V2Phase) {
    if let Ok(mut m) = V2_SESSIONS.lock() {
        if let Some(sess) = m.get_mut(sync_id) {
            sess.last_activity = std::time::Instant::now();
            if !sess.phase.is_final() && phase.rank() >= sess.phase.rank() {
                sess.phase = phase;
            }
        }
    }
}

/// Đánh dấu phiên vừa có hoạt động (gói tin, trạng thái) để reset bộ đếm `batchTimeout`.
pub fn touch_v2_session(sync_id: &str) {
    if let Ok(mut m) = V2_SESSIONS.lock() {
        if let Some(sess) = m.get_mut(sync_id) {
            sess.last_activity = std::time::Instant::now();
        }
    }
}

/// Đánh dấu cả phiên lỗi với mã `err` từ điện thoại.
pub fn fail_v2_session(sync_id: &str, err: i64) {
    if let Ok(mut m) = V2_SESSIONS.lock() {
        if let Some(sess) = m.get_mut(sync_id) {
            sess.last_activity = std::time::Instant::now();
            sess.error = Some(err);
            if !sess.phase.is_final() {
                sess.phase = V2Phase::Failed;
            }
        }
    }
}

/// Giây kể từ hoạt động cuối của phiên.
pub fn v2_session_idle_secs(sync_id: &str) -> Option<u64> {
    V2_SESSIONS
        .lock()
        .ok()?
        .get(sync_id)
        .map(|s| s.last_activity.elapsed().as_secs())
}

fn add_v2_session_imported(sync_id: &str, n: usize) {
    if let Ok(mut m) = V2_SESSIONS.lock() {
        if let Some(sess) = m.get_mut(sync_id) {
            sess.imported += n;
        }
    }
}

/// Số tin đã nhập từ phiên `sync_id`.
pub fn v2_session_imported(sync_id: &str) -> usize {
    V2_SESSIONS
        .lock()
        .ok()
        .and_then(|m| m.get(sync_id).map(|s| s.imported))
        .unwrap_or(0)
}

/// Giải phóng phiên: gửi `cmd 591` với `reason` (đúng `release()` của Zalo PC) rồi xoá state.
pub fn close_v2_session(sync_id: &str, reason: u8) {
    if !is_v2_session_open(sync_id) {
        return;
    }
    crate::socket::send_sync_ack_delete(sync_id, reason);
    remove_sync_v2_session(sync_id);
}

/// Giải phóng mọi phiên đang mở với cùng `reason`.
pub fn close_all_v2_sessions(reason: u8) {
    let ids: Vec<String> = V2_SESSIONS
        .lock()
        .map(|m| m.keys().cloned().collect())
        .unwrap_or_default();
    for id in ids {
        close_v2_session(&id, reason);
    }
}

fn hex_encode(bytes: &[u8]) -> String {
    const H: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push(H[(b >> 4) as usize] as char);
        s.push(H[(b & 15) as usize] as char);
    }
    s
}

/// Đọc identity key từ `accounts/<uin>/sync_identity.json`, gen mới + lưu nếu chưa có.
fn load_or_create_identity_key(
    host: &crate::zproto_host::ZprotoHost,
    uin: &str,
) -> Result<(Vec<u8>, Vec<u8>)> {
    use base64::Engine;
    let path = crate::account_manager::sync_identity_path_for(uin);
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(raw) = std::fs::read_to_string(&path) {
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw) {
            let dec = |k: &str| {
                v.get(k)
                    .and_then(|x| x.as_str())
                    .and_then(|s| base64::engine::general_purpose::STANDARD.decode(s).ok())
            };
            if let (Some(pubk), Some(privk)) = (dec("public_key"), dec("private_key")) {
                if pubk.len() == 33 && privk.len() == 32 {
                    crate::logger::log_sync("ik: dùng identity key đã lưu");
                    return Ok((pubk, privk));
                }
            }
        }
    }
    let (pubk, privk) = host.generate_keypair()?;
    let doc = serde_json::json!({
        "public_key": base64::engine::general_purpose::STANDARD.encode(&pubk),
        "private_key": base64::engine::general_purpose::STANDARD.encode(&privk),
    });
    let text = serde_json::to_string_pretty(&doc).unwrap_or_default();
    let _ = crate::data_dir::write_private_atomic(&path, text.as_bytes());
    crate::logger::log_sync("ik: đã gen identity key mới + lưu");
    Ok((pubk, privk))
}

/// Kết quả giải mã metadata Sync V2: session id để đối chiếu với event batch.
#[derive(Debug, Default)]
pub struct SyncV2Meta {
    pub session_id: String,
    pub sender_identity: String,
}

async fn download_sync_v2_blob(s: &Session, url: &str) -> Result<Vec<u8>> {
    let uin = s.login.as_ref().map(|l| l.uin.clone()).unwrap_or_default();
    let sek = s.zpw_sek.clone().unwrap_or_default();
    let cookie_hdr = format!("zpw_sek={sek}; zpw_uin={uin}");
    let resp = s
        .http
        .get(url)
        .header("Cookie", cookie_hdr)
        .header("User-Agent", "ZaloPC-win32-26.11.20")
        .send()
        .await?;
    if !resp.status().is_success() {
        anyhow::bail!("tải gói đồng bộ thất bại: HTTP {}", resp.status());
    }
    Ok(resp.bytes().await?.to_vec())
}

/// Tải + giải mã metadata (batchType 2) của phiên `sync_id` bằng `ek` của chính phiên đó,
/// rồi lưu `sessionRecord` vào phiên để giải mã các gói tin nhắn.
///
/// # Errors
/// Lỗi khi phiên không còn mở, tải hoặc giải mã thất bại.
pub async fn import_sync_v2_meta(s: &Session, sync_id: &str, url: &str) -> Result<SyncV2Meta> {
    let (ek_priv, _ek_pub) = V2_SESSIONS
        .lock()
        .ok()
        .and_then(|m| m.get(sync_id).map(|sess| (sess.ek_priv.clone(), sess.ek_pub.clone())))
        .ok_or_else(|| anyhow::anyhow!("phiên {sync_id} không còn mở"))?;
    let bytes = download_sync_v2_blob(s, url).await?;
    let uin = s.login.as_ref().map(|l| l.uin.clone()).unwrap_or_default();
    let host = crate::zproto_host::ZprotoHost::load()?;
    let id = v2_identity(&host, &uin)?;
    let mut session_record: Option<Vec<u8>> = None;
    let mut last: Option<crate::zproto_host::DecryptedMeta> = None;
    for chunk in crate::zproto_host::split_frames(&bytes)? {
        let m = host.decrypt_metadata(&chunk, &id.ik_pub, &id.ik_priv, &ek_priv, session_record.as_deref())?;
        session_record = Some(m.session_record.clone());
        last = Some(m);
    }
    let m = last.ok_or_else(|| anyhow::anyhow!("metadata rỗng"))?;
    if let Ok(mut map) = V2_SESSIONS.lock() {
        if let Some(sess) = map.get_mut(sync_id) {
            sess.session_record = Some(m.session_record.clone());
            sess.last_activity = std::time::Instant::now();
        }
    }
    SYNC_V2_PENDING_LAST_AT_SECS.store(0, Ordering::SeqCst);
    Ok(SyncV2Meta {
        session_id: m.session_id,
        sender_identity: m.sender_identity,
    })
}

fn v2_session_record(sync_id: &str) -> Result<Vec<u8>> {
    V2_SESSIONS
        .lock()
        .ok()
        .and_then(|m| m.get(sync_id).and_then(|s| s.session_record.clone()))
        .ok_or_else(|| anyhow::anyhow!("phiên {sync_id} chưa có metadata"))
}

static SYNC_V2_IMPORTED_COUNT: AtomicUsize = AtomicUsize::new(0);
static SYNC_V2_INFLIGHT: AtomicUsize = AtomicUsize::new(0);
static PENDING_V2_BATCHES: std::sync::Mutex<Vec<(String, String, bool)>> =
    std::sync::Mutex::new(Vec::new());
static SYNC_V2_PENDING_LAST_AT_SECS: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

pub struct SyncV2InflightGuard;

impl SyncV2InflightGuard {
    pub fn enter() -> Self {
        SYNC_V2_INFLIGHT.fetch_add(1, Ordering::SeqCst);
        Self
    }
}

impl Drop for SyncV2InflightGuard {
    fn drop(&mut self) {
        let _ = SYNC_V2_INFLIGHT.fetch_update(Ordering::SeqCst, Ordering::SeqCst, |v| {
            Some(v.saturating_sub(1))
        });
    }
}

pub fn sync_v2_inflight_count() -> usize {
    SYNC_V2_INFLIGHT.load(Ordering::SeqCst)
}

pub fn reset_sync_v2_imported_count() {
    SYNC_V2_IMPORTED_COUNT.store(0, Ordering::Relaxed);
    SYNC_V2_INFLIGHT.store(0, Ordering::SeqCst);
    clear_pending_sync_v2_batches(None);
}

/// Queue an out-of-order Sync V2 message batch (`batchType=1`) waiting for `batchType=2` metadata.
pub fn enqueue_pending_sync_v2_batch(sync_id: &str, url: &str, is_last: bool) -> usize {
    let mut count = 0usize;
    if let Ok(mut q) = PENDING_V2_BATCHES.lock() {
        if q.len() >= 512 {
            let drop_n = q.len() - 511;
            q.drain(..drop_n);
        }
        if let Some(existing) = q.iter_mut().find(|(sid, u, _)| sid == sync_id && u == url) {
            if is_last {
                existing.2 = true;
            }
        } else {
            q.push((sync_id.to_string(), url.to_string(), is_last));
        }
        count = q.iter().filter(|(sid, _, _)| sid == sync_id).count();
    }
    if is_last {
        let now = u64::try_from(crate::login::unix_now()).unwrap_or(0);
        let _ = SYNC_V2_PENDING_LAST_AT_SECS.compare_exchange(
            0,
            now,
            Ordering::SeqCst,
            Ordering::SeqCst,
        );
    }
    count
}

/// Drain all queued out-of-order message batches for `sync_id` in insertion order.
pub fn drain_pending_sync_v2_batches(sync_id: &str) -> Vec<(String, bool)> {
    let mut drained = Vec::new();
    let mut has_remaining_last = false;
    if let Ok(mut q) = PENDING_V2_BATCHES.lock() {
        let mut kept = Vec::with_capacity(q.len());
        for (sid, url, is_last) in q.drain(..) {
            if sid == sync_id {
                drained.push((url, is_last));
            } else {
                if is_last {
                    has_remaining_last = true;
                }
                kept.push((sid, url, is_last));
            }
        }
        *q = kept;
    }
    if !has_remaining_last {
        SYNC_V2_PENDING_LAST_AT_SECS.store(0, Ordering::SeqCst);
    }
    drained
}

/// Count how many out-of-order message batches are currently queued for `sync_id`.
pub fn pending_sync_v2_batch_count(sync_id: &str) -> usize {
    PENDING_V2_BATCHES
        .lock()
        .map(|q| q.iter().filter(|(sid, _, _)| sid == sync_id).count())
        .unwrap_or(0)
}

/// Elapsed seconds since a queued `is_last` Sync V2 batch arrived without metadata, if any.
pub fn pending_sync_v2_last_elapsed_secs() -> Option<u64> {
    let ts = SYNC_V2_PENDING_LAST_AT_SECS.load(Ordering::SeqCst);
    if ts == 0 {
        None
    } else {
        let now = u64::try_from(crate::login::unix_now()).unwrap_or(0);
        Some(now.saturating_sub(ts))
    }
}

/// Remove pending Sync V2 batches for `sync_id` (or all sessions when `None`).
pub fn clear_pending_sync_v2_batches(sync_id: Option<&str>) {
    let mut has_remaining_last = false;
    if let Ok(mut q) = PENDING_V2_BATCHES.lock() {
        match sync_id {
            Some(sid) => {
                q.retain(|(k, _, _)| k != sid);
                has_remaining_last = q.iter().any(|(_, _, is_last)| *is_last);
            }
            None => q.clear(),
        }
    }
    if !has_remaining_last {
        SYNC_V2_PENDING_LAST_AT_SECS.store(0, Ordering::SeqCst);
    }
}

pub fn add_sync_v2_imported_count(n: usize) -> usize {
    SYNC_V2_IMPORTED_COUNT.fetch_add(n, Ordering::Relaxed) + n
}

pub fn sync_v2_imported_count() -> usize {
    SYNC_V2_IMPORTED_COUNT.load(Ordering::Relaxed)
}

static SYNC_V2_BATCH_LOCK: std::sync::LazyLock<tokio::sync::Mutex<()>> =
    std::sync::LazyLock::new(|| tokio::sync::Mutex::new(()));

static PROCESSED_SYNC_V2_URLS: std::sync::LazyLock<std::sync::Mutex<std::collections::HashSet<String>>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::HashSet::new()));

static PROCESSED_BACKUP_URLS: std::sync::LazyLock<std::sync::Mutex<std::collections::HashSet<String>>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::HashSet::new()));

static NOISED_TO_THREAD_ID: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<String, (String, bool)>>,
> = std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::HashMap::new()));

/// Xóa toàn bộ state/key đồng bộ điện thoại trong bộ nhớ khi chuyển/đăng xuất tài khoản.
pub fn reset_for_account_switch() {
    set_latest_mobile_temp_key("");
    set_last_mobile_sync_status(None);
    set_last_phone_sync_error(None);
    clear_sync_keys();
    if let Ok(mut g) = V2_IDENTITY.lock() {
        *g = None;
    }
    if let Ok(mut m) = V2_SESSIONS.lock() {
        m.clear();
    }
    clear_pending_sync_v2_batches(None);
    reset_sync_v2_imported_count();
    if let Ok(mut m) = NOISED_TO_THREAD_ID.lock() {
        m.clear();
    }
    if let Ok(mut cache) = HISTORY_SENDERS.lock() {
        *cache = Default::default();
    }
    if let Ok(mut s) = PROCESSED_SYNC_V2_URLS.lock() {
        s.clear();
    }
    if let Ok(mut s) = PROCESSED_BACKUP_URLS.lock() {
        s.clear();
    }
}

/// Kiểm tra + đánh dấu URL gói backup V1 đã tải/giải mã chưa (chống trùng giữa WS và `lp_control`).
pub fn mark_backup_url_seen(url: &str) -> bool {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return false;
    }
    if let Ok(mut set) = PROCESSED_BACKUP_URLS.lock() {
        if set.len() > 256 {
            set.clear();
        }
        return set.insert(trimmed.to_string());
    }
    true
}

pub fn sync_v2_batch_lock() -> &'static tokio::sync::Mutex<()> {
    &SYNC_V2_BATCH_LOCK
}

/// Ghi nhận ánh xạ `globalId` <-> `real_thread_id` của các partition đã xin.
pub fn record_sync_v2_partition_map(entries: &[(String, String, bool)]) {
    if let Ok(mut map) = NOISED_TO_THREAD_ID.lock() {
        for (noised_id, real_id, is_group) in entries {
            let nid = noised_id.trim();
            let rid = real_id.trim();
            if nid.is_empty() || rid.is_empty() {
                continue;
            }
            let prefix = if *is_group { "group/" } else { "oneone/" };
            map.insert(nid.to_string(), (rid.to_string(), *is_group));
            map.insert(format!("{prefix}{nid}"), (rid.to_string(), *is_group));
        }
    }
}

/// Ánh xạ `part.id` (`oneone/<noised_id>`, `group/<noised_id>`, hoặc `<noised_id>`)
/// về `(real_thread_id, is_group_hint)`.
pub fn map_sync_v2_partition_id(raw_part_id: &str) -> (String, Option<bool>) {
    let trimmed = raw_part_id.trim();
    let is_group_hint = if trimmed.starts_with("group/") {
        Some(true)
    } else if trimmed.starts_with("oneone/") {
        Some(false)
    } else {
        None
    };
    let bare = trimmed
        .strip_prefix("group/")
        .or_else(|| trimmed.strip_prefix("oneone/"))
        .unwrap_or(trimmed);
    if let Ok(map) = NOISED_TO_THREAD_ID.lock() {
        if let Some((real_id, is_grp)) = map.get(trimmed).or_else(|| map.get(bare)) {
            return (real_id.clone(), Some(*is_grp));
        }
    }
    (bare.to_string(), is_group_hint)
}

/// Recognize the opaque user ID stored in phone-history archives.
pub(crate) fn is_sync_global_user_id(id: &str) -> bool {
    id.len() == 32
        && id.bytes().all(|b| b.is_ascii_alphanumeric())
        && id.bytes().any(|b| b.is_ascii_alphabetic())
}

#[derive(Clone)]
pub struct HistorySender {
    pub(crate) uid: String,
    pub(crate) name: Option<String>,
}

type HistorySenders = std::collections::HashMap<String, HistorySender>;
static HISTORY_SENDERS: std::sync::LazyLock<std::sync::Mutex<(String, HistorySenders)>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(Default::default()));

fn parse_history_sender_ids(response: &serde_json::Value, requested: &[String]) -> HistorySenders {
    if crate::chat::pick_str(response, &["error_code"]).as_deref() != Some("0") {
        return Default::default();
    }
    let Some(data) = response.pointer("/data/data").or_else(|| response.get("data")) else {
        return Default::default();
    };
    requested.iter().filter_map(|id| {
        let uid = crate::chat::pick_str(data, &[id])
            .filter(|uid| uid != "0" && uid.bytes().all(|b| b.is_ascii_digit()))?;
        Some((id.clone(), HistorySender { uid, name: None }))
    }).collect()
}

/// Convert archive sender identifiers to account-local IDs and load their mini profiles.
pub(crate) async fn resolve_history_senders(
    s: &Session,
    ids: Vec<String>,
) -> HistorySenders {
    let Some(login) = &s.login else { return Default::default() };
    let account = &login.uin;
    let ids: std::collections::BTreeSet<_> = ids.into_iter()
        .filter(|id| is_sync_global_user_id(id))
        .collect();
    let mut resolved = HistorySenders::new();
    if let Ok(cache) = HISTORY_SENDERS.lock() {
        if cache.0 == *account {
            resolved.extend(ids.iter().filter_map(|id| {
                cache.1.get(id).cloned().map(|sender| (id.clone(), sender))
            }));
        }
    }
    let missing: Vec<_> = ids.into_iter().filter(|id| !resolved.contains_key(id)).collect();
    for chunk in missing.chunks(100) {
        let body = serde_json::json!({ "globalUids": serde_json::json!(chunk).to_string() });
        let Ok(params) = s.encoded_params(&body) else { continue };
        let url = format!("{}/api/gid/decrypt?{}&params={params}", s.domains.profile, s.common_params());
        if let Ok(response) = s.get(&url).await {
            let response = s.maybe_decrypt(response, s.session_key_bytes()).await;
            resolved.extend(parse_history_sender_ids(&response, chunk));
        }
    }
    let uids: Vec<_> = resolved.values()
        .filter(|sender| sender.name.is_none() && sender.uid != *account)
        .map(|sender| sender.uid.clone())
        .collect::<std::collections::BTreeSet<_>>().into_iter().collect();
    let mut profiles = serde_json::Map::new();
    for chunk in uids.chunks(50) {
        if let Ok(loaded) = crate::chat::get_mini_profiles(s, chunk).await {
            profiles.extend(loaded);
        }
    }
    for sender in resolved.values_mut().filter(|sender| sender.name.is_none()) {
        sender.name = if sender.uid == *account {
            Some(login.display_name.clone())
        } else {
            profiles.get(&sender.uid)
                .and_then(|p| crate::chat::pick_str(p, &["displayName", "zaloName", "name"]))
                .filter(|name| name != &sender.uid && !is_sync_global_user_id(name))
        };
    }
    if let Ok(mut cache) = HISTORY_SENDERS.lock() {
        if cache.0 != *account || cache.1.len() > 5000 {
            *cache = (account.clone(), Default::default());
        }
        cache.1.extend(resolved.clone());
    }
    resolved
}

/// Deduplicate a batch before it advances the session ratchet.
pub fn mark_sync_v2_batch_seen(sync_id: &str, batch_type: u8, url: &str) -> bool {
    let key = format!("{sync_id}:{batch_type}:{url}");
    if let Ok(mut set) = PROCESSED_SYNC_V2_URLS.lock() {
        if set.len() > 8192 {
            set.clear();
        }
        return set.insert(key);
    }
    true
}

/// True khi phiên `sync_id` đã giải mã xong metadata (có `sessionRecord`).
pub fn has_sync_v2_session(sync_id: &str) -> bool {
    V2_SESSIONS
        .lock()
        .map(|m| m.get(sync_id).is_some_and(|s| s.session_record.is_some()))
        .unwrap_or(false)
}

/// Xoá state của phiên (không gửi `cmd 591`; dùng [`close_v2_session`] để gửi).
pub fn remove_sync_v2_session(sync_id: &str) {
    if let Ok(mut m) = V2_SESSIONS.lock() {
        m.remove(sync_id);
    }
    clear_pending_sync_v2_batches(Some(sync_id));
}

#[derive(Debug, Default, Clone)]
pub struct ParsedProtoAttach {
    pub attach_type: Option<String>,
    pub ext_info: Option<String>,
    pub action: Option<String>,
    pub params: Option<String>,
    pub title: Option<String>,
    pub href: Option<String>,
    pub thumb: Option<String>,
    pub description: Option<String>,
    pub cat_id: Option<i32>,
    pub id: Option<i32>,
    pub child_number: Option<i32>,
    pub remains: Option<String>,
}

#[derive(Debug, Default, Clone)]
pub struct ParsedProtoQuote {
    pub owner_id: String,
    pub from_d: String,
    pub cli_msg_id: u64,
    pub global_msg_id: String,
    pub msg: String,
}

#[derive(Debug, Default)]
pub struct ParsedProtoMsg {
    pub sender_id: String,
    pub client_id: u64,
    pub msg_status: i32,
    pub msg_type: i32,
    pub timestamp: u64,
    pub global_id: String,
    pub content: String,
    pub attaches: Vec<ParsedProtoAttach>,
    pub quote: Option<ParsedProtoQuote>,
}

#[derive(Debug, Default)]
pub struct ParsedProtoPartition {
    pub id: String,
    pub messages: Vec<ParsedProtoMsg>,
}

fn parse_vli(buf: &[u8], mut offset: usize) -> Option<(u64, usize)> {
    let mut result: u64 = 0;
    let mut shift = 0;
    while offset < buf.len() {
        let b = buf[offset];
        offset += 1;
        result |= ((b & 0x7F) as u64) << shift;
        if (b & 0x80) == 0 {
            return Some((result, offset));
        }
        shift += 7;
        if shift >= 64 { return None; }
    }
    None
}

fn parse_proto_attach(buf: &[u8]) -> Option<ParsedProtoAttach> {
    let mut att = ParsedProtoAttach::default();
    let mut offset = 0;
    while offset < buf.len() {
        let (tag, next) = parse_vli(buf, offset)?;
        offset = next;
        let field_num = tag >> 3;
        let wire_type = tag & 0x07;
        match wire_type {
            0 => {
                let (val, next) = parse_vli(buf, offset)?;
                offset = next;
                match field_num {
                    9 => att.cat_id = Some(val as i32),
                    10 => att.id = Some(val as i32),
                    11 => att.child_number = Some(val as i32),
                    _ => {}
                }
            }
            2 => {
                let (len, next) = parse_vli(buf, offset)?;
                offset = next;
                let len = len as usize;
                if len > buf.len() - offset { return None; }
                let s = String::from_utf8_lossy(&buf[offset..offset + len]).into_owned();
                offset += len;
                match field_num {
                    1 => att.attach_type = Some(s),
                    2 => att.ext_info = Some(s),
                    3 => att.action = Some(s),
                    4 => att.params = Some(s),
                    5 => att.title = Some(s),
                    6 => att.href = Some(s),
                    7 => att.thumb = Some(s),
                    8 => att.description = Some(s),
                    12 => att.remains = Some(s),
                    _ => {}
                }
            }
            1 => offset += 8,
            5 => offset += 4,
            _ => return None,
        }
    }
    Some(att)
}

fn parse_proto_quote(buf: &[u8]) -> Option<ParsedProtoQuote> {
    let mut q = ParsedProtoQuote::default();
    let mut offset = 0;
    while offset < buf.len() {
        let (tag, next) = parse_vli(buf, offset)?;
        offset = next;
        let field_num = tag >> 3;
        let wire_type = tag & 0x07;
        match wire_type {
            0 => {
                let (val, next) = parse_vli(buf, offset)?;
                offset = next;
                if field_num == 5 {
                    q.cli_msg_id = val;
                }
            }
            2 => {
                let (len, next) = parse_vli(buf, offset)?;
                offset = next;
                let len = len as usize;
                if len > buf.len() - offset {
                    return None;
                }
                let s = String::from_utf8_lossy(&buf[offset..offset + len]).into_owned();
                offset += len;
                match field_num {
                    2 => q.owner_id = s,
                    4 => q.from_d = s,
                    6 => q.global_msg_id = s,
                    7 => q.msg = s,
                    _ => {}
                }
            }
            1 => offset += 8,
            5 => offset += 4,
            _ => return None,
        }
    }
    Some(q)
}

fn parse_proto_metadata(buf: &[u8]) -> Option<(Vec<ParsedProtoAttach>, Option<ParsedProtoQuote>)> {
    let mut attaches = Vec::new();
    let mut quote = None;
    let mut offset = 0;
    while offset < buf.len() {
        let (tag, next) = parse_vli(buf, offset)?;
        offset = next;
        let field_num = tag >> 3;
        let wire_type = tag & 0x07;
        match wire_type {
            0 => {
                let (_, next) = parse_vli(buf, offset)?;
                offset = next;
            }
            2 => {
                let (len, next) = parse_vli(buf, offset)?;
                offset = next;
                let len = len as usize;
                if len > buf.len() - offset { return None; }
                if field_num == 1 {
                    if let Some(att) = parse_proto_attach(&buf[offset..offset + len]) {
                        attaches.push(att);
                    }
                } else if field_num == 4 {
                    if let Some(q) = parse_proto_quote(&buf[offset..offset + len]) {
                        quote = Some(q);
                    }
                }
                offset += len;
            }
            1 => offset += 8,
            5 => offset += 4,
            _ => return None,
        }
    }
    Some((attaches, quote))
}

fn parse_message(buf: &[u8]) -> Option<ParsedProtoMsg> {
    let mut msg = ParsedProtoMsg::default();
    let mut offset = 0;
    while offset < buf.len() {
        let (tag, next) = parse_vli(buf, offset)?;
        offset = next;
        let field_num = tag >> 3;
        let wire_type = tag & 0x07;
        match wire_type {
            0 => {
                let (val, next) = parse_vli(buf, offset)?;
                offset = next;
                match field_num {
                    2 => msg.client_id = val,
                    3 => msg.msg_status = val as i32,
                    4 => msg.msg_type = val as i32,
                    5 => msg.timestamp = val,
                    _ => {}
                }
            }
            2 => {
                let (len, next) = parse_vli(buf, offset)?;
                offset = next;
                let len = len as usize;
                if offset + len > buf.len() { return None; }
                let bytes = &buf[offset..offset + len];
                offset += len;
                match field_num {
                    1 => msg.sender_id = String::from_utf8_lossy(bytes).into_owned(),
                    6 => msg.global_id = String::from_utf8_lossy(bytes).into_owned(),
                    7 => msg.content = String::from_utf8_lossy(bytes).into_owned(),
                    8 => {
                        if let Some((atts, q)) = parse_proto_metadata(bytes) {
                            msg.attaches.extend(atts);
                            if q.is_some() {
                                msg.quote = q;
                            }
                        }
                    }
                    _ => {}
                }
            }
            1 => offset += 8,
            5 => offset += 4,
            _ => return None,
        }
    }
    Some(msg)
}

fn parse_partition(buf: &[u8]) -> Option<ParsedProtoPartition> {
    let mut part = ParsedProtoPartition::default();
    let mut offset = 0;
    while offset < buf.len() {
        let (tag, next) = parse_vli(buf, offset)?;
        offset = next;
        let field_num = tag >> 3;
        let wire_type = tag & 0x07;
        match (field_num, wire_type) {
            (1, 2) => {
                let (len, next) = parse_vli(buf, offset)?;
                offset = next;
                let len = len as usize;
                if offset + len > buf.len() { return None; }
                part.id = String::from_utf8_lossy(&buf[offset..offset + len]).into_owned();
                offset += len;
            }
            (2, 2) => {
                let (len, next) = parse_vli(buf, offset)?;
                offset = next;
                let len = len as usize;
                if offset + len > buf.len() { return None; }
                if let Some(m) = parse_message(&buf[offset..offset + len]) {
                    part.messages.push(m);
                }
                offset += len;
            }
            (_, 0) => {
                let (_, next) = parse_vli(buf, offset)?;
                offset = next;
            }
            (_, 2) => {
                let (len, next) = parse_vli(buf, offset)?;
                offset = next + len as usize;
            }
            _ => return None,
        }
    }
    Some(part)
}

/// Giải nén payload Sync V2 tự nhận dạng: zstd (28 b5 2f fd) / gzip (1f 8b) /
/// zlib (78 xx) / raw. Không bao giờ fail — trả nguyên bytes khi không nhận ra.
pub fn decompress_sync_payload(buf: &[u8]) -> Vec<u8> {
    use std::io::Read;
    if buf.len() >= 4 && buf[0] == 0x28 && buf[1] == 0xb5 && buf[2] == 0x2f && buf[3] == 0xfd {
        if let Ok(d) = zstd::decode_all(std::io::Cursor::new(buf)) {
            return d;
        }
        return buf.to_vec();
    }
    if buf.len() >= 2 && buf[0] == 0x1f && buf[1] == 0x8b {
        let mut out = Vec::new();
        if flate2::read::GzDecoder::new(buf).read_to_end(&mut out).is_ok() {
            return out;
        }
        return buf.to_vec();
    }
    if buf.len() >= 2 && buf[0] == 0x78 {
        let mut out = Vec::new();
        if flate2::read::ZlibDecoder::new(buf).read_to_end(&mut out).is_ok() {
            return out;
        }
    }
    buf.to_vec()
}

pub fn parse_sync_chunk(buf: &[u8]) -> Option<Vec<ParsedProtoPartition>> {
    let mut parts = Vec::new();
    let mut offset = 0;
    while offset < buf.len() {
        let (tag, next) = parse_vli(buf, offset)?;
        offset = next;
        let field_num = tag >> 3;
        let wire_type = tag & 0x07;
        match (field_num, wire_type) {
            (2, 2) => {
                let (len, next) = parse_vli(buf, offset)?;
                offset = next;
                let len = len as usize;
                if offset + len > buf.len() { return None; }
                if let Some(p) = parse_partition(&buf[offset..offset + len]) {
                    parts.push(p);
                }
                offset += len;
            }
            (_, 0) => {
                let (_, next) = parse_vli(buf, offset)?;
                offset = next;
            }
            (_, 2) => {
                let (len, next) = parse_vli(buf, offset)?;
                offset = next + len as usize;
            }
            _ => return None,
        }
    }
    Some(parts)
}

/// Parse bare Sync V2 call duration strings like `"0:18"`, `"0:2"`, `"1:14"`, or `"1:02:03"`.
pub(crate) fn parse_colon_duration_secs(raw: &str) -> Option<u64> {
    let s = raw.trim();
    if s.is_empty() || !s.contains(':') {
        return None;
    }
    let parts: Vec<&str> = s.split(':').collect();
    if parts.len() != 2 && parts.len() != 3 {
        return None;
    }
    if !parts
        .iter()
        .all(|p| !p.is_empty() && p.len() <= 3 && p.bytes().all(|b| b.is_ascii_digit()))
    {
        return None;
    }
    if parts.len() == 2 {
        let mins: u64 = parts[0].parse().ok()?;
        let secs: u64 = parts[1].parse().ok()?;
        if secs >= 60 {
            return None;
        }
        Some(mins * 60 + secs)
    } else {
        let hrs: u64 = parts[0].parse().ok()?;
        let mins: u64 = parts[1].parse().ok()?;
        let secs: u64 = parts[2].parse().ok()?;
        if mins >= 60 || secs >= 60 {
            return None;
        }
        Some(hrs * 3600 + mins * 60 + secs)
    }
}

pub(crate) fn is_raw_call_duration_text(raw: &str) -> bool {
    parse_colon_duration_secs(raw).is_some()
}

fn parse_json_obj(raw: Option<&str>) -> Option<serde_json::Map<String, serde_json::Value>> {
    let s = raw?.trim();
    if s.is_empty() {
        return None;
    }
    match serde_json::from_str::<serde_json::Value>(s).ok()? {
        serde_json::Value::Object(map) => Some(map),
        _ => None,
    }
}

fn format_highlight_msg(obj: &serde_json::Map<String, serde_json::Value>) -> Option<String> {
    let msg_obj = obj.get("msg")?.as_object()?;
    let base = msg_obj
        .get("vi")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .or_else(|| msg_obj.get("en").and_then(|v| v.as_str()).filter(|s| !s.is_empty()))?;
    let mut out = base.to_string();
    if let Some(arr) = obj
        .get("highLightsV2")
        .or_else(|| obj.get("highLights"))
        .and_then(|v| v.as_array())
    {
        for (idx, item) in arr.iter().enumerate() {
            if let Some(dpn) = item
                .as_object()
                .and_then(|m| m.get("dpn"))
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
            {
                out = out.replace(&format!("%{}$s", idx + 1), dpn);
            }
        }
    }
    Some(out)
}

/// Format canonical call bubble text (`📞 Cuộc gọi thoại ...` / `📹 Cuộc gọi video ...`)
/// from Sync V2 `Attach` metadata (`action`, `params`, `description`, and `m.content` like `"0:18"` or `""`).
pub(crate) fn format_sync_v2_call_text(
    content: &str,
    action: Option<&str>,
    params_raw: Option<&str>,
    description: Option<&str>,
    is_outgoing: bool,
) -> (String, bool, Option<u64>) {
    let params = parse_json_obj(params_raw);
    let param_u64 = |keys: &[&str]| -> Option<u64> {
        let p = params.as_ref()?;
        for k in keys {
            if let Some(v) = p.get(*k) {
                if let Some(n) = v.as_u64() {
                    return Some(n);
                }
                if let Some(i) = v.as_i64() {
                    if i >= 0 {
                        return Some(i as u64);
                    }
                }
                if let Some(s) = v.as_str().and_then(|s| s.trim().parse::<u64>().ok()) {
                    return Some(s);
                }
            }
        }
        None
    };

    let is_video = matches!(
        param_u64(&["calltype", "callType", "call_type"]),
        Some(1 | 3 | 6)
    ) || description.is_some_and(|d| d.to_lowercase().contains("video"))
        || content.to_lowercase().contains("video");

    let is_caller = params
        .as_ref()
        .and_then(|p| p.get("isCaller"))
        .and_then(|v| match v {
            serde_json::Value::Bool(b) => Some(*b),
            serde_json::Value::Number(n) => n.as_i64().map(|i| i != 0),
            serde_json::Value::String(s) => match s.trim() {
                "1" | "true" => Some(true),
                "0" | "false" => Some(false),
                _ => None,
            },
            _ => None,
        })
        .unwrap_or_else(|| match action {
            Some("recommened.calling") | Some("recommended.calling") => true,
            Some("recommened.receivecall") | Some("recommended.receivecall") => false,
            _ => is_outgoing,
        });

    let colon_secs = parse_colon_duration_secs(content);
    let dur_secs = param_u64(&["duration", "dur"]).or(colon_secs);
    let action_missed = action.is_some_and(|a| a.contains("misscall"));
    let reason_code = param_u64(&["reason"]);

    let is_missed = action_missed
        || matches!(dur_secs, Some(0))
        || (dur_secs.is_none() && content.trim().is_empty());

    let icon = if is_video { "📹" } else { "📞" };
    let kind_lbl = if is_video {
        "Cuộc gọi video"
    } else {
        "Cuộc gọi thoại"
    };
    let dir_lbl = if is_caller { "đi" } else { "đến" };

    let text = if is_missed {
        let reason_str = match reason_code {
            Some(1) => "Người nhận đang bận",
            Some(2) => {
                if is_caller {
                    "Người nhận không nghe máy"
                } else {
                    "Bạn bị nhỡ"
                }
            }
            Some(3) => {
                if is_caller {
                    "Người nhận từ chối"
                } else {
                    "Bạn đã từ chối"
                }
            }
            Some(4 | 5) => {
                if is_caller {
                    "Bạn đã hủy"
                } else {
                    "Bạn bị nhỡ"
                }
            }
            _ => {
                if is_caller {
                    "Bạn đã hủy"
                } else {
                    "Bạn bị nhỡ"
                }
            }
        };
        format!("{icon} {kind_lbl} {dir_lbl} (0s) — {reason_str}")
    } else if let Some(secs) = dur_secs {
        format!("{icon} {kind_lbl} {dir_lbl} ({secs}s)")
    } else {
        format!("{icon} {kind_lbl} {dir_lbl}")
    };

    (text, is_video, dur_secs)
}

fn is_sync_v2_call_attach(att: &ParsedProtoAttach, content: &str) -> bool {
    if let Some(act) = att.action.as_deref().map(str::trim) {
        if matches!(
            act,
            "recommened.calltime"
                | "recommened.misscall"
                | "recommened.calling"
                | "recommened.receivecall"
                | "recommended.calltime"
                | "recommended.misscall"
                | "recommended.calling"
                | "recommended.receivecall"
        ) {
            return true;
        }
    }
    if att.title.as_deref().map(str::trim) == Some("sendBubbleMessage") {
        return true;
    }
    if att
        .description
        .as_deref()
        .is_some_and(|d| d.trim().starts_with("Cuộc gọi"))
        && (content.trim().is_empty() || parse_colon_duration_secs(content).is_some())
    {
        return true;
    }
    false
}

/// Convert a decoded Sync V2 protobuf `ParsedProtoMsg` into a `StoredMessage` using Zalo's
/// verified archive `xi` message-type table (`0=Text`, `2=Doodle`, `3|4|31=Photo`, `6=Voice`,
/// `10=Sticker`, `12=Contact/Call/Link`, `15=OA`, `18=Location`, `19|25=Video`, `20=ChatInfo`,
/// `21=ECard`, `22=File`, `23=Gif`, `24|53=Webcontent`, `26=Poll`, `33=Delete`, `36=Undo`).
pub(crate) fn proto_attach_to_json(att: &ParsedProtoAttach) -> serde_json::Value {
    let mut obj = serde_json::Map::new();
    if let Some(ref t) = att.attach_type {
        if !t.is_empty() {
            obj.insert("type".into(), serde_json::json!(t));
        }
    }
    if let Some(ref a) = att.action {
        if !a.is_empty() {
            obj.insert("action".into(), serde_json::json!(a));
        }
    }
    if let Some(ref t) = att.title {
        if !t.is_empty() {
            obj.insert("title".into(), serde_json::json!(t));
        }
    }
    if let Some(ref d) = att.description {
        if !d.is_empty() {
            obj.insert("description".into(), serde_json::json!(d));
        }
    }
    if let Some(ref th) = att.thumb {
        if !th.is_empty() {
            obj.insert("thumb".into(), serde_json::json!(th));
        }
    }
    if let Some(ref hr) = att.href {
        if !hr.is_empty() {
            obj.insert("href".into(), serde_json::json!(hr));
        }
    }
    if let Some(ref p) = att.params {
        if !p.is_empty() {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(p) {
                obj.insert("params".into(), v);
            } else {
                obj.insert("params".into(), serde_json::json!(p));
            }
        }
    }
    if let Some(ref ext) = att.ext_info {
        if !ext.is_empty() {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(ext) {
                if v.get("zinstant_msg").is_some() {
                    if let Some(zm) = v.get("zinstant_msg") {
                        obj.insert("zinstant_msg".into(), zm.clone());
                    }
                } else {
                    obj.insert("extInfo".into(), v);
                }
            }
        }
    }
    if let Some(ref rem) = att.remains {
        if !rem.is_empty() {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(rem) {
                if v.get("zinstant_msg").is_some() && !obj.contains_key("zinstant_msg") {
                    if let Some(zm) = v.get("zinstant_msg") {
                        obj.insert("zinstant_msg".into(), zm.clone());
                    }
                }
                obj.insert("remains".into(), v);
            } else {
                obj.insert("remains".into(), serde_json::json!(rem));
            }
        }
    }
    serde_json::Value::Object(obj)
}

fn extract_sync_v2_oa_card(
    msg_type: i32,
    msg_type_str: &str,
    raw_content: &str,
    attaches: &[ParsedProtoAttach],
) -> Option<crate::chat::OaRichCard> {
    if matches!(
        msg_type,
        2 | 3 | 4 | 6 | 10 | 18 | 19 | 20 | 22 | 23 | 25 | 26 | 31 | 33 | 36
    ) {
        return None;
    }
    let trimmed = raw_content.trim();
    if trimmed.starts_with('{') || trimmed.starts_with('[') {
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(trimmed) {
            if let Some(card) = crate::chat::extract_oa_rich_card(msg_type_str, Some(&v)) {
                return Some(card);
            }
        }
    }
    if attaches.is_empty() {
        return None;
    }
    if msg_type == 15 || attaches.len() > 1 {
        let arr = serde_json::Value::Array(attaches.iter().map(proto_attach_to_json).collect());
        if let Some(card) = crate::chat::extract_oa_rich_card(msg_type_str, Some(&arr)) {
            return Some(card);
        }
    }
    let single = proto_attach_to_json(&attaches[0]);
    crate::chat::extract_oa_rich_card(msg_type_str, Some(&single))
}

fn decode_sync_v2_proto_message(
    m: ParsedProtoMsg,
    thread_id: &str,
    uin: &str,
    my_name: &str,
    peer_thread_name: &str,
    sender: Option<&HistorySender>,
) -> crate::store::StoredMessage {
    let (mapped_sender, _) = map_sync_v2_partition_id(&m.sender_id);
    let resolved_uid = sender.map_or(mapped_sender.as_str(), |sender| &sender.uid);
    let is_outgoing = !uin.is_empty() && (resolved_uid == uin || m.sender_id == uin);
    let sender_name = if is_outgoing {
        my_name.to_string()
    } else {
        sender.and_then(|sender| sender.name.clone())
            .unwrap_or_else(|| peer_thread_name.to_string())
    };
    // Keep the archive ID available for repair if Zalo has not provided a name yet.
    let mapped_sender = if !is_outgoing && sender_name.is_empty() && sender.is_some() {
        m.sender_id.clone()
    } else {
        resolved_uid.to_string()
    };
    let real_sender_id = if is_outgoing {
        uin.to_string()
    } else if !mapped_sender.trim().is_empty() {
        mapped_sender
    } else {
        thread_id.to_string()
    };
    let msg_id = if !m.global_id.is_empty() && m.global_id != "0" {
        m.global_id
    } else {
        m.client_id.to_string()
    };

    let mut msg_type_str = match m.msg_type {
        0 | 1 => "chat.text",
        2 => "chat.doodle",
        3 | 4 | 31 => "chat.photo",
        6 => "chat.voice",
        10 => "chat.sticker",
        12 => "chat.recommended",
        15 => "chat.list.action",
        18 => "chat.location.new",
        19 => "chat.video.msg",
        20 => "chat.system",
        21 | 24 => "chat.webcontent",
        22 => "share.file",
        23 => "chat.gif",
        25 => "chat.video.live.msg",
        26 => "group.poll",
        33 => "chat.delete",
        36 => "chat.undo",
        53 => "chat.webcontent.v2",
        _ => "chat.text",
    };

    let mut text = m.content;
    let attaches = m.attaches;
    let raw_content_snapshot = text.clone();
    let mut raw_meta = serde_json::Map::new();
    let att_opt = attaches.first().cloned();
    let mut is_call_bubble = false;

    if let Some(ref att) = att_opt {
        if is_sync_v2_call_attach(att, &text) {
            is_call_bubble = true;
            let (call_txt, is_video, dur_opt) = format_sync_v2_call_text(
                &text,
                att.action.as_deref(),
                att.params.as_deref(),
                att.description.as_deref(),
                is_outgoing,
            );
            text = call_txt;
            msg_type_str = "chat.ecall";
            raw_meta.insert("call_bubble".into(), serde_json::json!(true));
            raw_meta.insert("is_video".into(), serde_json::json!(is_video));
            if let Some(dur) = dur_opt {
                raw_meta.insert("duration".into(), serde_json::json!(dur));
            }
        } else {
            let params_obj = parse_json_obj(att.params.as_deref());
            if let Some(href) = att.href.as_deref().filter(|h| !h.is_empty()) {
                raw_meta.insert("link_url".into(), serde_json::json!(href));
            }
            if let Some(title) = att
                .title
                .as_deref()
                .filter(|t| !t.is_empty() && *t != "sendBubbleMessage")
            {
                raw_meta.insert("link_title".into(), serde_json::json!(title));
            }
            if let Some(thumb) = att.thumb.as_deref().filter(|t| !t.is_empty()) {
                raw_meta.insert("link_thumb".into(), serde_json::json!(thumb));
            }
            if let Some(desc) = att.description.as_deref().filter(|d| !d.is_empty()) {
                raw_meta.insert("link_desc".into(), serde_json::json!(desc));
            }
            if let Some(sid) = att.id {
                raw_meta.insert("stickerId".into(), serde_json::json!(sid));
                if let Some(cid) = att.cat_id {
                    raw_meta.insert("cateId".into(), serde_json::json!(cid));
                }
                let st_type = att
                    .attach_type
                    .as_deref()
                    .and_then(|t| t.trim().parse::<u32>().ok())
                    .unwrap_or(7);
                raw_meta.insert("type".into(), serde_json::json!(st_type));
            }

            if att.action.as_deref() == Some("rtf") && text.trim().is_empty() {
                if let Some(t) = att.title.as_deref().filter(|s| !s.is_empty()) {
                    text = t.to_string();
                }
            }

            match m.msg_type {
                2 | 3 | 4 | 23 | 31 => {
                    raw_meta.insert("link_src".into(), serde_json::json!("Hình ảnh Zalo"));
                    if let Some(hd) = params_obj
                        .as_ref()
                        .and_then(|p| p.get("hd"))
                        .and_then(|v| v.as_str())
                        .filter(|s| !s.is_empty())
                    {
                        if let Some(original) = att.href.as_deref().filter(|u| {
                            *u != hd
                                && att.thumb.as_deref().is_some_and(|thumb| {
                                    !thumb.is_empty() && thumb != *u
                                })
                                && crate::chat::is_safe_external_image_url(u)
                        }) {
                            raw_meta.insert("photo_original_url".into(), serde_json::json!(original));
                        }
                        if !raw_meta.contains_key("link_thumb") {
                            if let Some(orig) = raw_meta.get("link_url").cloned() {
                                raw_meta.insert("link_thumb".into(), orig);
                            }
                        }
                        raw_meta.insert("link_url".into(), serde_json::json!(hd));
                    }
                    if text.trim().is_empty()
                        || (text.len() > 20 && !text.contains(' ') && !text.starts_with('['))
                    {
                        text = "[Hình ảnh]".into();
                    }
                }
                6 => {
                    raw_meta.insert("link_src".into(), serde_json::json!("Thoại Zalo"));
                    if !raw_meta.contains_key("link_url") {
                        if let Some(m4a) = params_obj
                            .as_ref()
                            .and_then(|p| p.get("m4a").or_else(|| p.get("voice")))
                            .and_then(|v| v.as_str())
                            .filter(|s| !s.is_empty())
                        {
                            raw_meta.insert("link_url".into(), serde_json::json!(m4a));
                        }
                    }
                    if let Some(dur) = params_obj.as_ref().and_then(|p| p.get("duration")) {
                        raw_meta.insert("duration".into(), dur.clone());
                    }
                    text = "[Tin nhắn thoại]".into();
                }
                10 => {
                    text = match (att.cat_id, att.id) {
                        (Some(cid), Some(sid)) => format!("[^{cid},{sid}^]"),
                        _ => "[Nhãn dán]".into(),
                    };
                }
                12 => {
                    let act = att.action.as_deref().unwrap_or("");
                    if act == "recommened.user" || act == "recommended.user" {
                        msg_type_str = "chat.contact";
                        let name = att
                            .title
                            .as_deref()
                            .filter(|s| !s.is_empty())
                            .or_else(|| att.description.as_deref().filter(|s| !s.is_empty()))
                            .unwrap_or(text.trim());
                        text = if name.is_empty() {
                            "[Danh thiếp]".into()
                        } else {
                            format!("[Danh thiếp] {name}")
                        };
                    } else if text.trim().is_empty() {
                        if let Some(u) = raw_meta
                            .get("link_url")
                            .and_then(|v| v.as_str())
                            .filter(|s| !s.is_empty())
                        {
                            text = u.to_string();
                        } else if let Some(t) = raw_meta
                            .get("link_title")
                            .and_then(|v| v.as_str())
                            .filter(|s| !s.is_empty())
                        {
                            text = t.to_string();
                        }
                    }
                }
                18 => {
                    let loc_desc = att
                        .title
                        .as_deref()
                        .filter(|s| !s.is_empty())
                        .or_else(|| att.description.as_deref().filter(|s| !s.is_empty()))
                        .unwrap_or(text.trim());
                    if !text.trim().starts_with("[Vị trí]") {
                        text = if loc_desc.is_empty() {
                            "[Vị trí]".into()
                        } else {
                            format!("[Vị trí] {loc_desc}")
                        };
                    }
                }
                19 | 25 => {
                    raw_meta.insert("link_src".into(), serde_json::json!("Video Zalo"));
                    raw_meta.insert("link_title".into(), serde_json::json!("Video"));
                    text = "[Video]".into();
                }
                20 => {
                    if text.trim().is_empty() {
                        text = params_obj
                            .as_ref()
                            .and_then(format_highlight_msg)
                            .or_else(|| {
                                att.title
                                    .as_deref()
                                    .filter(|s| !s.is_empty())
                                    .map(str::to_string)
                            })
                            .or_else(|| {
                                att.description
                                    .as_deref()
                                    .filter(|s| !s.is_empty())
                                    .map(str::to_string)
                            })
                            .unwrap_or_default();
                    }
                    // System notifications should not carry link_title as a clickable card.
                    raw_meta.remove("link_title");
                }
                21 | 24 | 53 => {
                    if text.trim().is_empty() {
                        let preview = params_obj
                            .as_ref()
                            .and_then(|p| {
                                p.get("previewTxt")
                                    .and_then(|v| v.as_str())
                                    .filter(|s| !s.is_empty())
                                    .map(str::to_string)
                                    .or_else(|| {
                                        p.get("customMsg")
                                            .and_then(|v| v.as_object())
                                            .and_then(format_highlight_msg)
                                    })
                            })
                            .or_else(|| {
                                att.title
                                    .as_deref()
                                    .filter(|s| !s.is_empty())
                                    .map(str::to_string)
                            })
                            .or_else(|| {
                                att.description
                                    .as_deref()
                                    .filter(|s| !s.is_empty())
                                    .map(str::to_string)
                            });
                        if let Some(p) = preview {
                            text = p;
                        }
                    }
                }
                22 => {
                    raw_meta.insert("link_src".into(), serde_json::json!("Tập tin Zalo"));
                    let title = raw_meta
                        .get("link_title")
                        .and_then(|v| v.as_str())
                        .filter(|s| !s.is_empty())
                        .unwrap_or(text.trim());
                    text = if title.is_empty() {
                        "[Tập tin]".into()
                    } else if title.starts_with("[Tập tin]") {
                        title.to_string()
                    } else {
                        format!("[Tập tin] {title}")
                    };
                }
                26 => {
                    let q = params_obj
                        .as_ref()
                        .and_then(|p| p.get("question"))
                        .and_then(|v| v.as_str())
                        .filter(|s| !s.is_empty())
                        .or_else(|| att.title.as_deref().filter(|s| !s.is_empty()))
                        .unwrap_or(text.trim());
                    text = if q.is_empty() {
                        "[Bình chọn]".into()
                    } else if q.starts_with("[Bình chọn]") || q.starts_with("[Khảo sát]") {
                        q.to_string()
                    } else {
                        format!("[Bình chọn] {q}")
                    };
                }
                36 => {
                    text = "[Tin nhắn đã thu hồi]".into();
                }
                _ => {}
            }
        }
    } else {
        match m.msg_type {
            3 | 4 | 31 | 2 | 23 if text.trim().is_empty() => text = "[Hình ảnh]".into(),
            6 => text = "[Tin nhắn thoại]".into(),
            10 if text.trim().is_empty() => text = "[Nhãn dán]".into(),
            19 | 25 => text = "[Video]".into(),
            22 if text.trim().is_empty() => text = "[Tập tin]".into(),
            36 => text = "[Tin nhắn đã thu hồi]".into(),
            _ => {}
        }
    }

    let media_url = raw_meta.get("link_url").and_then(|v| v.as_str());
    if !matches!(msg_type_str, "chat.ecall" | "chat.undo" | "chat.delete")
        && (msg_type_str == "chat.voice"
            || media_url.is_some_and(crate::endpoints::is_voice_cdn_url))
    {
        msg_type_str = "chat.voice";
        raw_meta.insert("link_src".into(), serde_json::json!("Thoại Zalo"));
        raw_meta.remove("link_title");
        raw_meta.remove("link_thumb");
        text = "[Tin nhắn thoại]".into();
    } else if msg_type_str != "chat.ecall"
        && media_url.is_some_and(|u| {
            let l = u.to_ascii_lowercase();
            l.contains("video-") || l.contains(".dlmd.me") || l.ends_with(".mp4")
        })
    {
        msg_type_str = "chat.video.msg";
        raw_meta.insert("link_src".into(), serde_json::json!("Video Zalo"));
        raw_meta.insert("link_title".into(), serde_json::json!("Video"));
        text = "[Video]".into();
    }

    if !is_call_bubble && msg_type_str != "chat.ecall" {
        if let Some(card) = extract_sync_v2_oa_card(
            m.msg_type,
            msg_type_str,
            &raw_content_snapshot,
            &attaches,
        ) {
            if let Ok(val) = serde_json::to_value(&card) {
                raw_meta.insert("oa_card".into(), val);
            }
            let t_trim = text.trim();
            if t_trim.is_empty() || t_trim.starts_with('[') || t_trim.starts_with('{') {
                if let Some(fallback_title) = card
                    .title
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .or_else(|| {
                        card.items
                            .first()
                            .map(|i| i.title.as_str())
                            .filter(|s| !s.is_empty())
                    })
                    .or_else(|| card.description.as_deref().filter(|s| !s.is_empty()))
                {
                    text = fallback_title.to_string();
                }
            }
        }
    }

    if let Some(q) = m.quote {
        let q_id = if !q.global_msg_id.is_empty() && q.global_msg_id != "0" {
            Some(q.global_msg_id)
        } else if q.cli_msg_id > 0 {
            Some(q.cli_msg_id.to_string())
        } else {
            None
        };
        if let Some(id) = q_id {
            raw_meta.insert("reply_to_id".into(), serde_json::json!(id));
        }
        if !q.from_d.is_empty() {
            raw_meta.insert("reply_to_sender".into(), serde_json::json!(q.from_d));
        }
        if let Some(clean_q) = crate::chat::normalize_quote_raw_msg(&q.msg) {
            raw_meta.insert("reply_to_text".into(), serde_json::json!(clean_q));
        }
    }

    let raw_json = if raw_meta.is_empty() {
        String::new()
    } else {
        serde_json::Value::Object(raw_meta).to_string()
    };

    crate::store::StoredMessage {
        msg_id,
        thread_id: thread_id.to_string(),
        sender_id: real_sender_id,
        sender_name,
        text,
        msg_type: msg_type_str.into(),
        ts: m.timestamp as i64,
        is_outgoing,
        raw_json,
    }
}

/// Resolve empty/missing `reply_to_text` on Sync V2 rows using target messages in the same partition or cached thread.
pub(crate) fn backfill_sync_v2_partition_quotes(
    decoded: &mut [(crate::store::StoredMessage, u64)],
    cached_thread: Option<&Thread>,
) {
    let mut id_to_text: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    if let Some(th) = cached_thread {
        for m in &th.messages {
            let preview = crate::chat::quote_preview_text(m);
            let trimmed = preview.trim();
            if trimmed.is_empty() {
                continue;
            }
            if !m.id.is_empty() && m.id != "0" {
                id_to_text.insert(m.id.clone(), preview.clone());
            }
            if !m.client_message_id.is_empty() && m.client_message_id != "0" {
                id_to_text.insert(m.client_message_id.clone(), preview.clone());
            }
        }
    }
    for (sm, cli_id) in decoded.iter() {
        let trimmed = sm.text.trim();
        if trimmed.is_empty() {
            continue;
        }
        if !sm.msg_id.is_empty() && sm.msg_id != "0" {
            id_to_text.insert(sm.msg_id.clone(), sm.text.clone());
        }
        if *cli_id > 0 {
            id_to_text.insert(cli_id.to_string(), sm.text.clone());
        }
    }
    for (sm, _) in decoded.iter_mut() {
        if !sm.raw_json.contains("reply_to_id") {
            continue;
        }
        let Ok(mut val) = serde_json::from_str::<serde_json::Value>(&sm.raw_json) else {
            continue;
        };
        let Some(obj) = val.as_object_mut() else {
            continue;
        };
        let existing_rtext = obj.get("reply_to_text").and_then(|v| v.as_str());
        if !crate::chat::is_missing_or_raw_quote_text(existing_rtext) {
            continue;
        }
        let Some(rid) = obj
            .get("reply_to_id")
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty() && !s.bytes().all(|b| b == b'0'))
        else {
            continue;
        };
        if let Some(resolved) = id_to_text.get(rid) {
            obj.insert("reply_to_text".into(), serde_json::json!(resolved));
            sm.raw_json = val.to_string();
        }
    }
}

/// Chu kỳ tối thiểu giữa hai lần ghi bộ nhớ đệm danh sách chat trong lúc nhận gói đồng bộ.
const SYNC_CACHE_REFRESH_MS: u64 = 4000;
static SYNC_CACHE_LAST_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// `true` khi nên ghi lại bộ nhớ đệm danh sách chat / báo giao diện (tối đa mỗi 4 giây).
pub(crate) fn sync_cache_refresh_due(force: bool) -> bool {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let last = SYNC_CACHE_LAST_MS.load(Ordering::Relaxed);
    if force || now.saturating_sub(last) >= SYNC_CACHE_REFRESH_MS {
        SYNC_CACHE_LAST_MS.store(now, Ordering::Relaxed);
        return true;
    }
    false
}

static SYNC_UI_LAST_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Nhịp báo giao diện nạp lại danh sách chat trong lúc đồng bộ (tối đa mỗi 5 giây).
pub(crate) fn sync_ui_refresh_due() -> bool {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let last = SYNC_UI_LAST_MS.load(Ordering::Relaxed);
    if now.saturating_sub(last) >= 5000 {
        SYNC_UI_LAST_MS.store(now, Ordering::Relaxed);
        return true;
    }
    false
}

pub async fn import_sync_v2_messages(
    s: &Session,
    sync_id: &str,
    url: &str,
    is_last: bool,
) -> Result<usize> {
    import_sync_v2_messages_inner(s, url, sync_id, is_last).await
}

pub(crate) async fn import_sync_v2_messages_inner(
    s: &Session,
    url: &str,
    sync_id: &str,
    is_last: bool,
) -> Result<usize> {
    let uin = s.login.as_ref().map(|l| l.uin.clone()).unwrap_or_default();
    let session_record = v2_session_record(sync_id)?;
    let bytes = download_sync_v2_blob(s, url).await?;
    // wasmtime host (không cần Node.js). Multi-chunk: decrypt + unpack từng
    // chunk, nối protobuf bytes lại (đúng luồng HistoryCodec mẫu).
    let host = crate::zproto_host::ZprotoHost::load()?;
    let frames = crate::zproto_host::split_frames(&bytes)?;
    if frames.is_empty() {
        anyhow::bail!("gói sync rỗng (không có frame nào)");
    }
    let mut parts: Vec<u8> = Vec::new();
    for chunk in frames {
        let res = host.decrypt_message(&chunk, &session_record)?;
        if res.plaintext.is_empty() {
            anyhow::bail!("giải mã sync trả về rỗng (payload lỗi)");
        }
        parts.extend_from_slice(&decompress_sync_payload(&res.plaintext));
    }
    let decrypted_bytes = parts;
    // Nếu batch trả raw còn nén thì Rust tự nhận dạng thêm
    // (zstd/zlib/gzip — Zalo dùng cả 3 theo HistoryCodec mẫu).
    let decompressed = decompress_sync_payload(&decrypted_bytes);

    let partitions = parse_sync_chunk(&decompressed).ok_or_else(|| {
        anyhow::anyhow!(
            "payload sync hỏng ({} bytes sau giải mã, parse thất bại)",
            decompressed.len()
        )
    })?;
    let group_sender_ids = partitions.iter()
        .filter(|part| map_sync_v2_partition_id(&part.id).1 == Some(true))
        .flat_map(|part| &part.messages)
        .map(|msg| msg.sender_id.as_str())
        .filter(|id| is_sync_global_user_id(id))
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter().map(str::to_owned).collect();
    let senders = resolve_history_senders(s, group_sender_ids).await;
    let db_path = crate::store::db_path_for_account(&uin);
    let mut store = crate::store::MessageStore::open(&db_path)?;
    let my_name = s.login.as_ref().map(|l| l.display_name.clone()).unwrap_or_else(|| "Tôi".into());
    let mut cached_threads = crate::chat::load_threads_cache_for(&uin);

    let mut imported = 0;
    for part in partitions {
        let part_msg_count = part.messages.len();
        let mut part_empty_raw = 0usize;
        let mut part_oa_cards = 0usize;
        let (mut thread_id, is_group_hint) = map_sync_v2_partition_id(&part.id);
        let thread_known = cached_threads.iter().any(|t| t.id == thread_id);
        if !thread_known && is_group_hint != Some(true) {
            if let Some(peer_uid) = part.messages.iter().find_map(|m| {
                let sid = m.sender_id.trim();
                (!sid.is_empty() && sid != uin && sid.bytes().all(|b| b.is_ascii_digit()))
                    .then(|| sid.to_string())
            }) {
                thread_id = peer_uid;
            }
        }
        if !thread_id.is_empty() && !cached_threads.iter().any(|t| t.id == thread_id) {
            let short: String = thread_id.chars().take(8).collect();
            cached_threads.push(Thread {
                id: thread_id.clone(),
                name: format!("Hội thoại {short}"),
                is_group: is_group_hint.unwrap_or(false),
                ..Default::default()
            });
        }
        let peer_thread_name = cached_threads
            .iter()
            .find(|t| t.id == thread_id && !t.is_group)
            .map(|t| t.name.clone())
            .unwrap_or_default();
        let mut decoded_batch: Vec<(crate::store::StoredMessage, u64)> =
            Vec::with_capacity(part.messages.len());
        for m in part.messages {
            let cli_id = m.client_id;
            let mt_num = m.msg_type;
            let att_len = m.attaches.len();
            let content_len = m.content.len();
            let att0_diag = m
                .attaches
                .first()
                .map(|a| {
                    format!(
                        "t={:?} act={:?} p={} e={} r={}",
                        a.attach_type,
                        a.action,
                        a.params.as_ref().map_or(0, String::len),
                        a.ext_info.as_ref().map_or(0, String::len),
                        a.remains.as_ref().map_or(0, String::len)
                    )
                })
                .unwrap_or_default();
            let sender = senders.get(&m.sender_id);
            let sm = decode_sync_v2_proto_message(
                m,
                &thread_id,
                &uin,
                &my_name,
                &peer_thread_name,
                sender,
            );
            if sm.raw_json.contains("oa_card") {
                part_oa_cards += 1;
            } else if sm.raw_json.is_empty() && (mt_num != 0 || att_len > 0) {
                // Ghi mẫu đầu tiên của mỗi partition, còn lại chỉ đếm (tránh log phình).
                if part_empty_raw == 0 {
                    crate::logger::log_sync(&format!(
                        "v2_empty_raw tid={} mid={} mt={} clen={} atts={} {}",
                        thread_id, sm.msg_id, mt_num, content_len, att_len, att0_diag
                    ));
                }
                part_empty_raw += 1;
            }
            decoded_batch.push((sm, cli_id));
        }
        let cached_ref = cached_threads.iter().find(|t| t.id == thread_id);
        backfill_sync_v2_partition_quotes(&mut decoded_batch, cached_ref);
        // Một transaction cho cả partition (nhanh hơn nhiều so với commit từng tin).
        let in_tx = store.conn.execute_batch("BEGIN").is_ok();
        for (sm, _) in decoded_batch {
            if store.upsert_message(&sm).unwrap_or(false) {
                imported += 1;
            }
        }
        if in_tx {
            if let Err(e) = store.conn.execute_batch("COMMIT") {
                let _ = store.conn.execute_batch("ROLLBACK");
                anyhow::bail!("không lưu được tin đồng bộ: {e}");
            }
        }
        crate::logger::log_sync(&format!(
            "v2_part part={} -> tid={} msgs={} oa_cards={} empty_raw={}",
            part.id, thread_id, part_msg_count, part_oa_cards, part_empty_raw
        ));
    }

    // Cập nhật bộ nhớ đệm danh sách chat (3 MB+ JSON) tối đa mỗi vài giây thay vì mỗi gói;
    // lần cuối của phiên luôn ghi. Bước lưu cuối của lần đồng bộ cũng ghi lại toàn bộ.
    if sync_cache_refresh_due(is_last) {
        let _ = store.hydrate_threads(&mut cached_threads, 50);
        crate::chat::save_threads_cache_for(&uin, &cached_threads);
    }

    // Không xoá phiên ngay tại `is_last == true` vì các gói upload song song có thể tới
    // trễ hơn gói `isLast=1` vài trăm ms; bộ điều phối gửi `cmd 591` khi phiên đã xong hẳn.
    let _ = is_last;
    add_v2_session_imported(sync_id, imported);

    // Keys/session giữ trong bộ nhớ tiến trình (CURRENT_V2_KEYS/_SESSION),
    // không còn file temp sync_v2_*.bin/json của helper JS.

    Ok(imported)
}

#[cfg(test)]
mod container_toc_tests {
    use super::*;

    #[test]
    fn archive_sender_is_resolved_on_fresh_import_and_in_existing_group() {
        use crate::store::MessageStore;

        let id = "ABCDEFGHIJKLMNOP0123456789ABCDEF";
        assert!(is_sync_global_user_id(id));
        let parsed = || ParsedProtoMsg {
            sender_id: id.into(),
            global_id: "101".into(),
            content: "Xin chào".into(),
            ..Default::default()
        };
        let response = serde_json::json!({"error_code": 0, "data": {"data": {
            (id): "1234", "unexpected": "5678"
        }}});
        let mut senders = parse_history_sender_ids(&response, &[id.into()]);
        let sender = senders.get_mut(id).unwrap();
        sender.name = Some("Nguyễn An".into());
        assert_eq!(senders.len(), 1);

        let fresh = decode_sync_v2_proto_message(parsed(), "42", "9", "Tôi", "", senders.get(id));
        assert_eq!(fresh.sender_id, "1234");
        assert_eq!(fresh.sender_name, "Nguyễn An");
        let old = decode_sync_v2_proto_message(parsed(), "42", "9", "Tôi", "", None);
        let mut store = MessageStore::open(":memory:").unwrap();
        store.upsert_message(&old).unwrap();
        assert_eq!(store.unresolved_history_senders("42").unwrap(), [id]);
        store.repair_history_senders("99", &senders).unwrap();
        assert_eq!(store.unresolved_history_senders("42").unwrap(), [id]);
        store.repair_history_senders("42", &senders).unwrap();

        let mut threads = vec![Thread { id: "42".into(), is_group: true, ..Thread::default() }];
        store.hydrate_threads(&mut threads, 10).unwrap();
        assert_eq!(threads[0].messages[0].sender, "Nguyễn An");
        assert_eq!(crate::chat::sidebar_sender_id(&threads[0].messages[0]).as_deref(), Some("1234"));
        assert!(store.unresolved_history_senders("42").unwrap().is_empty());
    }

    #[test]
    fn backup_photo_source_is_recognized_and_repairs_old_placeholder() {
        use crate::store::{MessageStore, StoredMessage};

        let url = "https://photo-stal-7.zdn.vn/example.jpg?token=abc";
        let mut proto = vec![0x32, url.len() as u8];
        proto.extend(url.as_bytes());
        assert_eq!(backup_photo_url("[Hình ảnh]", Some(&proto)).as_deref(), Some(url));
        assert_eq!(
            backup_photo_url(r#"{"href":"https:\/\/photo-stal-7.zdn.vn\/example.jpg?token=abc"}"#, None)
                .as_deref(),
            Some(url)
        );
        assert!(backup_photo_url("https://photo-stal-7.zdn.vn.example.org/example.jpg", None).is_none());
        assert!(backup_photo_url(
            "", Some(format!("{url} https://photo-stal-7.zdn.vn/another.jpg").as_bytes())
        ).is_none());
        assert!(backup_photo_url("[Hình ảnh]", None).is_none());

        let mut store = MessageStore::open(":memory:").unwrap();
        let old = StoredMessage {
            msg_id: "100".into(),
            thread_id: "10".into(),
            sender_id: "7".into(),
            sender_name: String::new(),
            text: "[Hình ảnh]".into(),
            msg_type: "webchat".into(),
            ts: 100,
            is_outgoing: false,
            raw_json: r#"{"is_starred":true}"#.into(),
        };
        assert!(store.upsert_message(&old).unwrap());
        assert!(store.fill_backup_photo_source("10", "100", url).unwrap());
        assert!(!store.fill_backup_photo_source("10", "100", "different").unwrap());
        let mut threads = vec![Thread { id: "10".into(), ..Thread::default() }];
        store.hydrate_threads(&mut threads, 10).unwrap();
        let message = &threads[0].messages[0];
        assert_eq!(message.link_url.as_deref(), Some(url));
        assert!(message.is_starred);
    }

    fn build(variant: u8, pad: usize, le: bool) -> Vec<u8> {
        let w = |v: u32| if le { v.to_le_bytes() } else { v.to_be_bytes() };
        let mut d = b"ZDB4.0".to_vec();
        d.push(variant);
        d.extend(std::iter::repeat(0xAB).take(pad));
        d.extend(w(2));
        for (n, sz) in [("123.db", 10u32), ("group_456.db", 20)] {
            d.extend(w(n.len() as u32));
            d.extend(n.as_bytes());
            d.extend(w(sz));
        }
        d.extend(XZ_MAGIC);
        d.extend([0u8; 32]);
        d
    }

    #[test]
    fn parses_variant0_layout() {
        let d = build(0, 7, false);
        let (toc, end) = parse_backup_container_toc(&d).unwrap();
        assert_eq!(toc.len(), 2);
        assert_eq!(&d[end..end + 6], &XZ_MAGIC);
    }

    #[test]
    fn parses_variant1_shifted_le_layout() {
        let d = build(1, 13, true);
        let (toc, end) = parse_backup_container_toc(&d).unwrap();
        assert_eq!(toc[1].0, "group_456.db");
        assert_eq!(toc[1].1, 20);
        assert_eq!(&d[end..end + 6], &XZ_MAGIC);
    }
}
