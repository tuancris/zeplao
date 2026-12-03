//! Offline coverage for voice attachments received live and restored from an older backup.

use serde_json::json;
use zalo_rust::chat::{merge_group_history, Thread};
use zalo_rust::message_model::MessageKind;
use zalo_rust::store::{MessageStore, StoredMessage};

#[test]
fn legacy_video_rows_with_voice_urls_hydrate_as_two_distinct_recordings() {
    let mut store = MessageStore::open(":memory:").unwrap();
    let thread = Thread {
        id: "thread-1".into(),
        is_group: true,
        ..Default::default()
    };
    for (index, url) in [
        "https://voice-aac-dl.zdn.vn/example/first.aac?format=video-original",
        "https://voice-aac-dl.zdn.vn/example/second.aac",
    ]
    .into_iter()
    .enumerate()
    {
        store
            .upsert_message(&StoredMessage {
                msg_id: format!("message-{index}"),
                thread_id: thread.id.clone(),
                sender_id: "sender-1".into(),
                sender_name: "Sender".into(),
                text: "[Video]".into(),
                msg_type: "chat.video.msg".into(),
                ts: 1_700_000_000_000 + index as i64 * 1_000,
                is_outgoing: false,
                raw_json: json!({
                    "link_url": url,
                    "link_title": "Video",
                    "link_src": "Video Zalo",
                    "duration": 1610
                })
                .to_string(),
            })
            .unwrap();
    }
    let mut threads = vec![thread];
    store.hydrate_threads(&mut threads, 10).unwrap();
    let messages = &threads[0].messages;
    assert_eq!(messages.len(), 2);
    for message in messages {
        assert_eq!(message.kind, MessageKind::Voice);
        assert_eq!(message.text, "[Tin nhắn thoại]");
        assert!(message.link_url.is_some());
        assert!(message.link_title.is_none());
        let stored = StoredMessage::from(message);
        assert_eq!(stored.msg_type, "chat.voice");
        let metadata: serde_json::Value = serde_json::from_str(&stored.raw_json).unwrap();
        assert_eq!(metadata["voice_timing"]["duration_ms"], 1610);
    }
}

#[test]
fn incoming_voice_uses_media_url_from_params() {
    let mut thread = Thread {
        id: "thread-1".into(),
        is_group: true,
        ..Default::default()
    };
    let url = "https://voice-aac-dl.zdn.vn/example/recording.aac";
    merge_group_history(
        &mut thread,
        &json!({
            "error_code": 0,
            "data": {
                "messages": [{
                    "msgId": "message-1",
                    "uidFrom": "sender-1",
                    "idTo": "thread-1",
                    "msgType": "chat.voice",
                    "ts": 1_700_000_000_000_i64,
                    "content": { "params": { "m4a": url, "duration": 1610 } }
                }]
            }
        }),
    );
    let message = &thread.messages[0];
    assert_eq!(message.kind, MessageKind::Voice);
    assert_eq!(message.link_url.as_deref(), Some(url));
    assert_eq!(message.history_source.as_ref().unwrap()["duration"], 1610);
}

#[test]
fn decodes_raw_aac_voice_without_an_external_player() {
    use rodio::Source;

    // Generated locally from a 440 Hz tone, 16 kHz mono, AAC-LC in an ADTS stream.
    let bytes = include_bytes!("fixtures/voice-tone.aac");
    let decoder = rodio::Decoder::new(std::io::Cursor::new(bytes.as_slice())).unwrap();
    assert_eq!(decoder.sample_rate(), 16_000);
    assert_eq!(decoder.channels(), 1);
    assert!(decoder.skip(1024).take(2048).any(|sample| sample != 0));
}
