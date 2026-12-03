//! Trạng thái đồng bộ tin nhắn từ điện thoại của từng tài khoản — bản rút gọn của
//! `MissingMessageRangeManager` trong Zalo PC 26.11.20.
//!
//! Zalo PC chỉ hỏi điện thoại khi có "khoảng tin bị thiếu":
//! - lần đầu đăng nhập (chưa đồng bộ toàn bộ lần nào) → `FULL`;
//! - khoảng thời gian máy tính không nhận được tin (tắt app, mất mạng, ngủ máy);
//! - các hội thoại thuộc phiên đồng bộ trước bị lỗi.
//!
//! Không còn khoảng nào thì bỏ qua (`request_aborted_pc`, `abort_reason: "no_missing_ms"`),
//! không làm phiền điện thoại. File: `accounts/<uin>_sync_state.json`.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Lùi mốc bắt đầu của mỗi khoảng thiếu một chút để không hụt tin sát mép.
pub const RANGE_MARGIN_MS: i64 = 5 * 60 * 1000;
/// Mất kết nối lâu hơn ngần này mới tính là một khoảng thiếu.
pub const GAP_MIN_MS: i64 = 3 * 60 * 1000;
/// Chu kỳ ghi mốc "vẫn đang nhận tin".
pub const ALIVE_TICK_SECS: u64 = 60;

/// Một khoảng thời gian máy tính không nhận được tin realtime.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Gap {
    pub from: i64,
    pub to: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SyncState {
    /// Thời điểm (ms) hoàn tất lần đồng bộ toàn bộ gần nhất; 0 = chưa từng.
    #[serde(default)]
    pub full_sync_done_ts: i64,
    /// Thời điểm (ms) lần đồng bộ điện thoại gần nhất kết thúc mà không còn phần thiếu.
    #[serde(default)]
    pub last_sync_success_ts: i64,
    /// Mốc (ms) gần nhất app còn kết nối WebSocket với tài khoản này.
    #[serde(default)]
    pub last_alive_ts: i64,
    /// Các khoảng chưa nhận tin realtime, chờ xin bù từ điện thoại.
    #[serde(default)]
    pub gaps: Vec<Gap>,
    /// Hội thoại cần xin lại (phiên trước lỗi): `thread_id → from (ms)`.
    #[serde(default)]
    pub failed_threads: BTreeMap<String, i64>,
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn path_for(uin: &str) -> Option<std::path::PathBuf> {
    if !crate::account_manager::is_safe_uin(uin) {
        return None;
    }
    Some(std::path::PathBuf::from("accounts").join(format!("{uin}_sync_state.json")))
}

static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

impl SyncState {
    #[must_use]
    pub fn load(uin: &str) -> Self {
        path_for(uin)
            .and_then(|p| std::fs::read(p).ok())
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, uin: &str) {
        let Some(path) = path_for(uin) else { return };
        let Ok(json) = serde_json::to_vec_pretty(self) else { return };
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let tmp = path.with_extension("json.tmp");
        if std::fs::write(&tmp, json).is_ok() {
            let _ = std::fs::rename(&tmp, &path);
        }
    }

    /// `true` khi chưa từng đồng bộ toàn bộ thành công (cần `FULL`).
    #[must_use]
    pub fn needs_full(&self) -> bool {
        self.full_sync_done_ts <= 0
    }

    /// Mốc đầu của khoảng thiếu sớm nhất mà hội thoại có tin cuối `last_ts_ms` rơi vào
    /// (tin cuối sau mốc đầu khoảng → có thể đã có tin trong khoảng đó).
    #[must_use]
    pub fn gap_from_for(&self, last_ts_ms: i64) -> Option<i64> {
        self.gaps
            .iter()
            .filter(|g| last_ts_ms <= 0 || last_ts_ms >= g.from - RANGE_MARGIN_MS)
            .map(|g| (g.from - RANGE_MARGIN_MS).max(0))
            .min()
    }

    /// Ghi nhận khoảng mất kết nối nếu mốc "còn sống" trước đó đã quá cũ.
    fn record_gap_if_needed(&mut self, now: i64) -> Option<Gap> {
        if self.last_alive_ts > 0 && now - self.last_alive_ts > GAP_MIN_MS {
            let gap = Gap { from: self.last_alive_ts, to: now };
            self.gaps.push(gap);
            merge_gaps(&mut self.gaps);
            return Some(gap);
        }
        None
    }
}

fn merge_gaps(gaps: &mut Vec<Gap>) {
    gaps.sort_by_key(|g| g.from);
    let mut out: Vec<Gap> = Vec::with_capacity(gaps.len());
    for g in gaps.drain(..) {
        match out.last_mut() {
            Some(last) if g.from <= last.to + GAP_MIN_MS => last.to = last.to.max(g.to),
            _ => out.push(g),
        }
    }
    *gaps = out;
}

/// Gọi định kỳ khi tài khoản đang kết nối WebSocket. Nếu lần trước đã lâu (tắt app, mất
/// mạng, máy ngủ) thì ghi khoảng đó vào danh sách thiếu.
pub fn note_alive(uin: &str) {
    if uin.is_empty() {
        return;
    }
    let _g = LOCK.lock();
    let now = now_ms();
    let mut st = SyncState::load(uin);
    if let Some(gap) = st.record_gap_if_needed(now) {
        crate::logger::log_sync(&format!(
            "sync_state: khoảng chưa nhận tin {}s (từ {} tới {})",
            (gap.to - gap.from) / 1000,
            gap.from,
            gap.to
        ));
    }
    st.last_alive_ts = now;
    st.save(uin);
}

/// Đọc trạng thái (có khóa, an toàn khi gọi song song với [`note_alive`]).
#[must_use]
pub fn load(uin: &str) -> SyncState {
    let _g = LOCK.lock();
    SyncState::load(uin)
}

/// Cập nhật trạng thái trong khóa.
pub fn update(uin: &str, f: impl FnOnce(&mut SyncState)) {
    let _g = LOCK.lock();
    let mut st = SyncState::load(uin);
    f(&mut st);
    st.save(uin);
}

/// Kết quả một lần đồng bộ để ghi lại trạng thái.
#[derive(Debug, Default)]
pub struct SyncOutcome {
    /// Lần này là đồng bộ toàn bộ.
    pub full: bool,
    /// Các khoảng thiếu đã đưa vào lần này (được xoá khi xử lý xong).
    pub gaps_used: Vec<Gap>,
    /// Hội thoại đã nhận đủ (xoá khỏi danh sách lỗi).
    pub ok_threads: Vec<String>,
    /// Hội thoại chưa nhận đủ → `from` để xin lại lần sau.
    pub failed_threads: Vec<(String, i64)>,
}

/// Ghi kết quả một lần đồng bộ điện thoại đã chạy hết (không bị huỷ/không lỗi gửi).
pub fn record_outcome(uin: &str, outcome: &SyncOutcome) {
    let now = now_ms();
    update(uin, |st| {
        if outcome.full {
            st.full_sync_done_ts = now;
            // Đồng bộ toàn bộ bao trùm mọi khoảng thiếu trước đó.
            st.gaps.clear();
            st.failed_threads.clear();
        } else {
            st.gaps.retain(|g| !outcome.gaps_used.contains(g));
        }
        for tid in &outcome.ok_threads {
            st.failed_threads.remove(tid);
        }
        for (tid, from) in &outcome.failed_threads {
            let e = st.failed_threads.entry(tid.clone()).or_insert(*from);
            *e = (*e).min(*from);
        }
        if st.failed_threads.is_empty() {
            st.last_sync_success_ts = now;
        }
        st.last_alive_ts = st.last_alive_ts.max(now);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gap_recorded_only_after_long_silence() {
        let mut st = SyncState { last_alive_ts: 1_000_000, ..Default::default() };
        assert!(st.record_gap_if_needed(1_000_000 + 60_000).is_none());
        let gap = st.record_gap_if_needed(1_000_000 + 10 * 60_000).unwrap();
        assert_eq!(gap.from, 1_000_000);
        assert_eq!(st.gaps.len(), 1);
    }

    #[test]
    fn gaps_merge_when_overlapping() {
        let mut gaps = vec![Gap { from: 100, to: 200 }, Gap { from: 150, to: 400 }, Gap { from: 10_000_000, to: 10_000_500 }];
        merge_gaps(&mut gaps);
        assert_eq!(gaps, vec![Gap { from: 100, to: 400 }, Gap { from: 10_000_000, to: 10_000_500 }]);
    }

    #[test]
    fn thread_inactive_since_gap_is_skipped() {
        let st = SyncState {
            full_sync_done_ts: 1,
            gaps: vec![Gap { from: 50_000_000, to: 60_000_000 }],
            ..Default::default()
        };
        // Tin cuối trước khoảng thiếu → không cần hỏi lại.
        assert_eq!(st.gap_from_for(10_000_000), None);
        // Tin cuối trong/sau khoảng thiếu → xin từ đầu khoảng (lùi lề).
        assert_eq!(st.gap_from_for(55_000_000), Some(50_000_000 - RANGE_MARGIN_MS));
    }
}
