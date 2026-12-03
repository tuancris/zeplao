//! Regression tests for native PC WebSocket queue cursors and Sync V2 payload/dedup rules.
//!
//! Uses only synthetic identifiers and offline payloads (no network, no real user data).

use serde_json::json;
use zalo_rust::chat::{extract_mobile_sync_controls, MobileSyncControlEvent, MobileSyncV1Status};
use zalo_rust::history_sync::{
    clear_pending_sync_v2_batches, drain_pending_sync_v2_batches, enqueue_pending_sync_v2_batch,
    pending_sync_v2_batch_count, pending_sync_v2_last_elapsed_secs,
    remove_sync_v2_session,
};
use zalo_rust::socket::{
    decode_frame, extract_queue_cursor, pull_frame_with_cursor, sync_message_request_frame,
    CMD_CTRL_PULL_CTRL, CMD_SYNC_REQUEST,
};
use zalo_rust::store::{persist_threads, MessageStore, StoredMessage};
use zalo_rust::zproto_host::ZprotoHost;

#[test]
fn v2_sync_request_uses_the_pc_command_response_id() {
    let payload = json!({"syncId": "synthetic-sync"});
    let (version, cmd, sub_cmd, body) = decode_frame(&sync_message_request_frame(&payload)).unwrap();
    assert_eq!((version, cmd, sub_cmd), (1, CMD_SYNC_REQUEST, 0));
    assert_eq!(body, json!({"reqId": "cmd_590", "data": payload}));
}

#[test]
fn zproto_host_rejects_different_invalid_bytes_after_loading_a_module() {
    let wasm = [
        b"\0asm\x01\0\0\0\x01\x04\x01\x60\0\0".as_slice(),
        b"\x03\x03\x02\0\0\x05\x03\x01\0\x01",
        b"\x07\x36\x03\x06memory\x02\0",
        b"\x13__wbindgen_export_2\0\0\x13__wbindgen_export_1\0\x01",
        b"\x0a\x07\x02\x02\0\x0b\x02\0\x0b",
    ]
    .concat();
    assert!(ZprotoHost::load_from_bytes(&wasm).is_ok());
    assert!(ZprotoHost::load_from_bytes(b"invalid wasm").is_err());
    assert!(ZprotoHost::load_from_bytes(&wasm).is_ok());
}

#[test]
fn photo_original_survives_history_hydration_and_persistence() {
    let mut store = MessageStore::open(":memory:").unwrap();
    let thread_id = "1000000000000000001";
    let original = "https://example.invalid/original.jpg";
    store.upsert_message(&StoredMessage {
        msg_id: "1000000000000000002".into(),
        thread_id: thread_id.into(),
        sender_id: thread_id.into(),
        sender_name: "User A".into(),
        text: "[Hình ảnh]".into(),
        msg_type: "chat.photo".into(),
        ts: 1700000000000,
        is_outgoing: false,
        raw_json: json!({
            "link_thumb": "https://example.invalid/thumb.jpg",
            "link_url": "https://example.invalid/full.jpg",
            "photo_original_url": original
        }).to_string(),
    }).unwrap();
    let mut threads = vec![zalo_rust::chat::Thread {
        id: thread_id.into(),
        ..Default::default()
    }];
    store.hydrate_threads(&mut threads, 10).unwrap();
    assert_eq!(threads[0].messages[0].photo_original_url.as_deref(), Some(original));

    let mut copy = MessageStore::open(":memory:").unwrap();
    persist_threads(&mut copy, &threads).unwrap();
    let messages = copy.messages_for(thread_id, 10).unwrap();
    let raw: serde_json::Value = serde_json::from_str(&messages[0].raw_json).unwrap();
    assert_eq!(raw["photo_original_url"], original);
}

#[test]
fn v1_transfer_error_distinguishes_phone_status_from_failure() {
    let payload = json!({
        "controls": [
            { "act_type": "syncmsgmb", "act": "transfer_error",
              "data": { "pc_name": "Test PC", "public_key": "test-key", "status": 1 } },
            { "act_type": "transfer_msg", "act": "transfer_error",
              "data": { "pc_name": "Test PC", "public_key": "test-key", "status": "2", "error_code": 0 } },
            { "act_type": "syncmsgmb", "act": "transfer_error",
              "data": { "pc_name": "Test PC", "public_key": "test-key", "error_code": "400" } },
            { "act_type": "syncmsgmb", "act": "transfer_error",
              "data": { "pc_name": "Test PC", "error_code": 400 } },
            { "act_type": "syncmsgmb", "act": "transfer_error",
              "data": { "pc_name": "Test PC", "public_key": "test-key", "error_code": 0 } }
        ]
    });

    let event = |status| MobileSyncControlEvent::SyncV1Status {
        pc_name: "Test PC".to_owned(),
        public_key: "test-key".to_owned(),
        status,
    };
    assert_eq!(
        extract_mobile_sync_controls(&payload),
        [
            event(MobileSyncV1Status::Active),
            event(MobileSyncV1Status::Idle),
            event(MobileSyncV1Status::Failed(400)),
        ]
    );
}

#[test]
fn extract_queue_cursor_reads_highest_control_action_id_when_last_action_id_absent() {
    let payload = json!({
        "data": {
            "controls": [
                { "actionId": "1000000000101", "content": { "act": "transfer_status" } },
                { "actionId": "1000000000250", "content": { "act": "upload_batch" } },
                { "actionId": "1000000000199", "content": { "act": "upload_batch" } }
            ]
        }
    });
    let cursor = extract_queue_cursor(CMD_CTRL_PULL_CTRL, 1, &payload);
    assert_eq!(cursor, Some(json!("1000000000250")));
}

#[test]
fn extract_queue_cursor_prefers_explicit_last_action_id_over_controls() {
    let payload = json!({
        "data": {
            "lastActionId": "1000000000999",
            "controls": [
                { "actionId": "1000000000250" }
            ]
        }
    });
    let cursor = extract_queue_cursor(CMD_CTRL_PULL_CTRL, 1, &payload);
    assert_eq!(cursor, Some(json!("1000000000999")));
}

#[test]
fn pull_frame_with_cursor_sets_first_false_when_resuming_after_reconnect() {
    let initial = pull_frame_with_cursor(CMD_CTRL_PULL_CTRL, 1, "req_0", None);
    let initial_body: serde_json::Value = serde_json::from_slice(&initial[4..]).unwrap();
    assert_eq!(initial_body["first"], json!(true));
    assert_eq!(initial_body["lastId"], json!(1));

    let cursor = json!("1000000000250");
    let resumed = pull_frame_with_cursor(CMD_CTRL_PULL_CTRL, 1, "req_1", Some(&cursor));
    let resumed_body: serde_json::Value = serde_json::from_slice(&resumed[4..]).unwrap();
    assert_eq!(resumed_body["first"], json!(false));
    assert_eq!(resumed_body["lastId"], json!("1000000000250"));
}

#[test]
fn pending_sync_v2_batches_queue_dedup_and_drain_in_order() {
    let sid = "synthetic_pending_order_0001";
    clear_pending_sync_v2_batches(Some(sid));
    assert_eq!(
        enqueue_pending_sync_v2_batch(sid, "https://example.invalid/batch/1", false),
        1
    );
    assert_eq!(
        enqueue_pending_sync_v2_batch(sid, "https://example.invalid/batch/2", false),
        2
    );
    assert_eq!(
        enqueue_pending_sync_v2_batch(sid, "https://example.invalid/batch/2", true),
        2
    );
    assert_eq!(pending_sync_v2_batch_count(sid), 2);
    assert!(pending_sync_v2_last_elapsed_secs().is_some());

    let drained = drain_pending_sync_v2_batches(sid);
    assert_eq!(
        drained,
        vec![
            ("https://example.invalid/batch/1".to_string(), false),
            ("https://example.invalid/batch/2".to_string(), true),
        ]
    );
    assert_eq!(pending_sync_v2_batch_count(sid), 0);
    assert!(pending_sync_v2_last_elapsed_secs().is_none());
}

#[test]
fn remove_sync_v2_session_clears_pending_batches_only_for_that_session() {
    let sid_a = "synthetic_pending_clear_a";
    let sid_b = "synthetic_pending_clear_b";
    clear_pending_sync_v2_batches(Some(sid_a));
    clear_pending_sync_v2_batches(Some(sid_b));

    assert_eq!(
        enqueue_pending_sync_v2_batch(sid_a, "https://example.invalid/a/1", false),
        1
    );
    assert_eq!(
        enqueue_pending_sync_v2_batch(sid_b, "https://example.invalid/b/1", false),
        1
    );

    remove_sync_v2_session(sid_a);
    assert_eq!(pending_sync_v2_batch_count(sid_a), 0);
    assert_eq!(pending_sync_v2_batch_count(sid_b), 1);

    let drained_b = drain_pending_sync_v2_batches(sid_b);
    assert_eq!(
        drained_b,
        vec![("https://example.invalid/b/1".to_string(), false)]
    );
    assert_eq!(pending_sync_v2_batch_count(sid_b), 0);
}

#[test]
fn v2_confirmation_preserves_session_id_for_worker_routing() {
    let payload = serde_json::json!({
        "content": {
            "act_type": "transfer_sync2",
            "act": "transfer_status",
            "data": { "syncId": "example-session", "status": 4 }
        }
    });
    assert_eq!(
        extract_mobile_sync_controls(&payload),
        vec![MobileSyncControlEvent::UserConfirmed {
            sync_id: Some("example-session".to_owned()),
        }]
    );
}

/// Payload `cmd 590` phải khớp từng trường với `requestSync()` của Zalo PC 26.11.20
/// (đọc từ log `shared-worker` của một lần đồng bộ thành công).
#[test]
fn v2_request_payload_matches_zalo_pc_requestsync() {
    use zalo_rust::chat::{build_sync_v2_request, SyncV2Query, SYNC_V2_MAX_TS, SYNC_V2_NO_LIMIT};
    use zalo_rust::history_sync::{SyncV2Keys, V2Kind};

    let keys = SyncV2Keys {
        ik_pub: "IK".into(),
        ik_priv: String::new(),
        ek_pub: "EK".into(),
        ek_priv: String::new(),
    };
    let conv = build_sync_v2_request(
        "PC-NAME",
        "S".repeat(32).as_str(),
        &keys,
        "TEMPKEY",
        V2Kind::Conversation,
        0,
        &[SyncV2Query { partition: String::new(), from: 0, to: SYNC_V2_MAX_TS, limit: SYNC_V2_NO_LIMIT }],
        0,
    );
    assert_eq!(
        conv,
        json!({
            "syncId": "S".repeat(32),
            "syncType": 0,
            "ek": "EK",
            "ik": "IK",
            "toDevice": 0,
            "tempKey": "TEMPKEY",
            "deviceName": "PC-NAME",
            "req": {
                "type": "conversation",
                "priority": 0,
                "queries": [{"partition": "", "from": 0, "to": 9_007_199_254_740_991_i64, "limit": 2_147_483_647}],
                "batchSize": 2000
            },
            "ver": 1,
            "ussidx": 0
        })
    );

    let msgs: Vec<SyncV2Query> = (0..30)
        .map(|i| SyncV2Query {
            partition: format!("oneone/P{i}"),
            from: 0,
            to: 1_796_282_307_999,
            limit: SYNC_V2_NO_LIMIT,
        })
        .collect();
    let all = build_sync_v2_request("PC", "x", &keys, "", V2Kind::Message, 2, &msgs, 5);
    assert_eq!(all["req"]["type"], json!("message"));
    assert_eq!(all["req"]["priority"], json!(2));
    assert_eq!(all["req"]["queries"].as_array().unwrap().len(), 30);
    assert_eq!(all["req"]["queries"][0]["limit"], json!(2_147_483_647));
    assert_eq!(all["req"]["queries"][0]["to"], json!(1_796_282_307_999_i64));
    assert_eq!(all["tempKey"], json!(""));
    assert_eq!(all["ussidx"], json!(5));
    // Zalo PC giữ mỗi yêu cầu nhỏ (30 hội thoại); gói 498 hội thoại từng bị máy chủ bỏ qua.
    assert!(all.to_string().len() < 4_000);
}

#[test]
fn v2_status_active_is_routed_to_its_session() {
    let payload = json!({
        "content": {
            "act_type": "transfer_sync2",
            "act": "transfer_status",
            "data": {"syncId": "synthetic-active", "fromDevice": 0, "status": 1}
        }
    });
    assert_eq!(
        extract_mobile_sync_controls(&payload),
        vec![MobileSyncControlEvent::SyncV2MobileActive { sync_id: "synthetic-active".into() }]
    );
}
