//! Global request/response logger and dev inspection scanner.
//!
//! In Dev mode (`--dev`), logs raw decrypted payloads, endpoint metrics, and provides
//! a diagnostic scanner. In Production mode, logs and dev panels are hidden and sanitized.

use std::sync::{Arc, Mutex, LazyLock};

#[derive(Debug, Clone)]
pub struct LogEntry {
    pub id: usize,
    pub timestamp: String,
    pub method: String,
    pub url: String,
    pub status: Option<u16>,
    pub latency_ms: u128,
    pub payload_preview: String,
    pub decrypted_preview: Option<String>,
    pub is_error: bool,
    pub error_msg: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ScanFinding {
    pub level: FindingLevel,
    pub title: String,
    pub detail: String,
    pub suggestion: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FindingLevel {
    Info,
    Warning,
    Critical,
}

pub struct LoggerState {
    pub dev_mode: bool,
    pub entries: Vec<LogEntry>,
    pub max_entries: usize,
    counter: usize,
}

impl Default for LoggerState {
    fn default() -> Self {
        Self {
            dev_mode: false,
            entries: Vec::new(),
            max_entries: 500,
            counter: 0,
        }
    }
}

pub static LOGGER: LazyLock<Arc<Mutex<LoggerState>>> = LazyLock::new(|| {
    Arc::new(Mutex::new(LoggerState::default()))
});

/// Initialize logging configuration.
pub fn init(dev_mode: bool) {
    if let Ok(mut state) = LOGGER.lock() {
        state.dev_mode = dev_mode;
    }
}

pub fn is_dev_mode() -> bool {
    LOGGER.lock().map(|s| s.dev_mode).unwrap_or(false)
}

pub fn log_request(
    method: &str,
    url: &str,
    status: Option<u16>,
    latency_ms: u128,
    payload_preview: &str,
    decrypted_preview: Option<&str>,
    error_msg: Option<&str>,
) {
    if !is_dev_mode() {
        return;
    }
    let now = crate::login::unix_now();
    let time_str = format!(
        "{:02}:{:02}:{:02}",
        (now / 3600) % 24,
        (now / 60) % 60,
        now % 60
    );

    let is_error = status.map(|s| s >= 400).unwrap_or(false) || error_msg.is_some();

    if let Ok(mut state) = LOGGER.lock() {
        state.counter += 1;
        let entry = LogEntry {
            id: state.counter,
            timestamp: time_str,
            method: method.to_string(),
            url: url.to_string(),
            status,
            latency_ms,
            payload_preview: payload_preview.to_string(),
            decrypted_preview: decrypted_preview.map(str::to_string),
            is_error,
            error_msg: error_msg.map(str::to_string),
        };

        state.entries.push(entry);
        if state.entries.len() > state.max_entries {
            state.entries.remove(0);
        }
    }
}

pub fn log_error(context: &str, err: &str) {
    if !is_dev_mode() {
        return;
    }
    let now = crate::login::unix_now();
    let time_str = format!(
        "{:02}:{:02}:{:02}",
        (now / 3600) % 24,
        (now / 60) % 60,
        now % 60
    );

    if let Ok(mut state) = LOGGER.lock() {
        state.counter += 1;
        let entry = LogEntry {
            id: state.counter,
            timestamp: time_str,
            method: "ERR".to_string(),
            url: context.to_string(),
            status: None,
            latency_ms: 0,
            payload_preview: String::new(),
            decrypted_preview: None,
            is_error: true,
            error_msg: Some(err.to_string()),
        };

        state.entries.push(entry);
        if state.entries.len() > state.max_entries {
            state.entries.remove(0);
        }
    }
}

/// Kích thước tối đa của `sync_debug.log` trước khi chuyển sang `sync_debug.old.log`.
const SYNC_LOG_MAX: u64 = 4_000_000;
/// Kích thước tối đa của `sync_errors.log` (chỉ dòng lỗi + tổng kết, giữ được nhiều ngày).
const SYNC_ERR_LOG_MAX: u64 = 1_000_000;

static SYNC_LOG_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Dòng log quan trọng (lỗi, kế hoạch, tổng kết phiên) cũng được chép sang `sync_errors.log`
/// để không bị mất khi `sync_debug.log` xoay vòng giữa lúc đồng bộ dài.
fn is_important_sync_line(msg: &str) -> bool {
    const KEYS: [&str; 16] = [
        "FAIL", "lỗi", "Lỗi", "error", "err=", "bị từ chối", "không chạy", "dừng chờ",
        "V2 kết thúc", "V2 phiên", "V2 kế hoạch", "Sync plan", "Sync worker", "no_missing_ms",
        "sync_state", "đánh thức",
    ];
    !msg.starts_with("v2_part") && !msg.starts_with("v2_empty_raw") && KEYS.iter().any(|k| msg.contains(k))
}

fn rotate_if_big(path: &std::path::Path, max: u64) {
    if path.metadata().map(|m| m.len()).unwrap_or(0) > max {
        let old = path.with_extension("old.log");
        let _ = std::fs::remove_file(&old);
        if std::fs::rename(path, &old).is_err() {
            let _ = std::fs::remove_file(path);
        }
    }
}

fn append_line(path: &std::path::Path, max: u64, line: &str) -> bool {
    use std::io::Write;
    rotate_if_big(path, max);
    match std::fs::OpenOptions::new().create(true).append(true).open(path) {
        Ok(mut f) => f.write_all(line.as_bytes()).is_ok(),
        Err(_) => false,
    }
}

/// Ghi log sync ra file `sync_debug.log` (luôn ghi, kể cả production) để
/// chẩn đoán đồng bộ điện thoại. Xoay sang `sync_debug.old.log` khi > 4 MB; dòng quan trọng
/// được chép thêm vào `sync_errors.log`.
pub fn log_sync(msg: &str) {
    log_sync_inner(msg, false);
}

/// Như [`log_sync`] nhưng luôn chép sang `sync_errors.log`.
pub fn log_sync_error(msg: &str) {
    log_sync_inner(msg, true);
}

fn log_sync_inner(msg: &str, important: bool) {
    // Giờ địa phương để đối chiếu với lúc người dùng bấm (trước đây ghi UTC).
    let local = chrono::Local::now();
    let body: String = msg.chars().take(1500).collect();
    let line = format!("[{}] {}\n", local.format("%m-%d %H:%M:%S"), body);
    let _guard = SYNC_LOG_LOCK.lock();
    let candidates: [std::path::PathBuf; 2] = [
        std::path::PathBuf::from("sync_debug.log"),
        std::env::temp_dir().join("ctdozlite_sync_debug.log"),
    ];
    for path in &candidates {
        if append_line(path, SYNC_LOG_MAX, &line) {
            if important || is_important_sync_line(&body) {
                let err_path = path.with_file_name(if path.starts_with(std::env::temp_dir()) {
                    "ctdozlite_sync_errors.log"
                } else {
                    "sync_errors.log"
                });
                let _ = append_line(&err_path, SYNC_ERR_LOG_MAX, &line);
            }
            return;
        }
    }
}

pub fn get_entries() -> Vec<LogEntry> {
    LOGGER.lock().map(|s| s.entries.clone()).unwrap_or_default()
}

pub fn clear_entries() {
    if let Ok(mut state) = LOGGER.lock() {
        state.entries.clear();
    }
}

/// Diagnostic scanner: runs automated heuristics across captured logs and identifies
/// authentication, cryptographic, or network protocol anomalies.
pub fn scan_logs() -> Vec<ScanFinding> {
    let entries = get_entries();
    let mut findings = Vec::new();

    if entries.is_empty() {
        findings.push(ScanFinding {
            level: FindingLevel::Info,
            title: "Chưa có lưu lượng mạng".into(),
            detail: "Hệ thống chưa ghi nhận request/response nào để quét.".into(),
            suggestion: "Thực hiện thao tác đăng nhập hoặc tải lại danh sách bạn bè.".into(),
        });
        return findings;
    }

    let mut err_count = 0;
    let mut has_login = false;
    let mut has_friend_list = false;
    let mut has_crypto_err = false;

    for e in &entries {
        if e.is_error {
            err_count += 1;
        }
        if e.url.contains("login") || e.url.contains("authen") {
            has_login = true;
        }
        if e.url.contains("getfriends") || e.url.contains("preloadconvers") {
            has_friend_list = true;
        }

        if let Some(err) = &e.error_msg {
            if err.contains("18022") || err.contains("Signature") {
                has_crypto_err = true;
                findings.push(ScanFinding {
                    level: FindingLevel::Critical,
                    title: "Lỗi chữ ký (18022 Invalid Signature)".into(),
                    detail: format!("Request tới {} bị từ chối chữ ký.", e.url),
                    suggestion: "Kiểm tra tập trường ký trong signkey và thứ tự tham số.".into(),
                });
            } else if err.contains("18060") || err.contains("encryption protocol") {
                has_crypto_err = true;
                findings.push(ScanFinding {
                    level: FindingLevel::Critical,
                    title: "Lỗi giao thức mã hóa (18060)".into(),
                    detail: format!("Server từ chối tham số chưa mã hoá tại {}.", e.url),
                    suggestion: "Bắt buộc sử dụng ParamCipher v2 cho endpoint này.".into(),
                });
            } else if err.contains("600") || err.contains("zpw_sek") {
                findings.push(ScanFinding {
                    level: FindingLevel::Warning,
                    title: "Thiếu cookie phiên (600 zpw_sek not found)".into(),
                    detail: format!("Endpoint {} yêu cầu cookie phiên xác thực.", e.url),
                    suggestion: "Đảm bảo quét QR hoặc đăng nhập mật khẩu đã hoàn tất trước khi gọi.".into(),
                });
            }
        }
    }

    if err_count == 0 && !has_crypto_err {
        findings.push(ScanFinding {
            level: FindingLevel::Info,
            title: "Trạng thái giao thức hoạt động tốt".into(),
            detail: format!("Đã quét {} requests, toàn bộ phản hồi mã thành công (200 OK / error_code 0).", entries.len()),
            suggestion: "Không phát hiện lỗi mã hoá hay rò rỉ giao thức.".into(),
        });
    }

    if has_login && !has_friend_list {
        findings.push(ScanFinding {
            level: FindingLevel::Warning,
            title: "Đã đăng nhập nhưng chưa đồng bộ tin nhắn".into(),
            detail: "Đã có gói xác thực nhưng chưa thấy request getfriends/preloadconvers.".into(),
            suggestion: "Bấm nút làm mới (Refresh) để tải hội thoại.".into(),
        });
    }

    findings
}
