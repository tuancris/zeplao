use serde_json::json;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use zalo_rust::chat::{
    extract_oa_rich_card, is_allowed_zinstant_url, parse_zinstant_html, ChatMessage, OaRichCard,
};
use zalo_rust::message_model::{MessageKind, WireMessageRef};
use zalo_rust::store::{MessageStore, StoredMessage};

fn temp_db_path(tag: &str) -> std::path::PathBuf {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "ctdz-zinst-{tag}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir.join("history.db")
}

#[test]
fn bundle_data_post_extracts_banner_title_desc_and_url_without_network() {
    let params = json!({
        "item": {
            "zinstantdata_id": "templateId=15573",
            "data_url": "https://fixture.zadn.vn/static/fixture/demo",
            "bundle_data": json!({
                "post": {
                    "thumbnail": "https://fixture.zadn.vn/cover.jpg",
                    "title": "📢 Bản tin minh họa",
                    "description": "✨ Nội dung minh họa.",
                    "url": "https://example.invalid/post/demo"
                },
                "items": []
            }).to_string()
        },
        "customMsg": {
            "msg": { "vi": "📢 Bản tin minh họa" }
        }
    });
    let raw = json!({ "params": params.to_string() });
    let card = extract_oa_rich_card("chat.webcontent", Some(&raw)).unwrap();
    assert_eq!(
        card.banner_thumb.as_deref(),
        Some("https://fixture.zadn.vn/cover.jpg")
    );
    assert_eq!(
        card.title.as_deref(),
        Some("📢 Bản tin minh họa")
    );
    assert_eq!(
        card.description.as_deref(),
        Some("✨ Nội dung minh họa.")
    );
    assert_eq!(
        card.url.as_deref(),
        Some("https://example.invalid/post/demo")
    );
    assert!(!card.needs_zinstant_hydrate());
}

#[test]
fn zinstant_pc_url_detection_and_host_allowlist() {
    let data_url = "https://fixture.zadn.vn/static/fixture/demo?data=html";
    let params = json!({
        "item": {
            "data_type": 2,
            "data_url": "https://fixture.zadn.vn/static/fixture/demo"
        },
        "pcItem": {
            "data_type": 4,
            "data_url": data_url
        },
        "customMsg": {
            "msg": { "vi": "✨ Nâng cao an toàn với Zalo" }
        }
    });
    let raw = json!({ "params": params.to_string() });
    let card = extract_oa_rich_card("chat.webcontent", Some(&raw)).unwrap();
    assert_eq!(card.zinstant_html_url.as_deref(), Some(data_url));
    assert!(card.needs_zinstant_hydrate());

    assert!(is_allowed_zinstant_url(data_url));
    assert!(is_allowed_zinstant_url("https://zadn.vn/test?data=html"));
    assert!(!is_allowed_zinstant_url("http://zinst-stc.zadn.vn/test"));
    assert!(!is_allowed_zinstant_url("https://evil.example/test"));
    assert!(!is_allowed_zinstant_url(
        "https://user@zinst-stc.zadn.vn/test"
    ));
}

#[test]
fn parse_zinstant_html_extracts_single_and_multi_button_templates() {
    let html_single = r#"<!DOCTYPE html>
<html><head>
<style>
._z_banner { width: 100%; content: url(https://fixture.zadn.vn/upload/media/fixture/banner.webp); }
</style>
<zinstant-attr-theme>[{"_z_content":{"data-click-data":"https://example.invalid/video/demo"},"_z_btn1":{"data-click-data":"https://example.invalid/video/demo"}}]</zinstant-attr-theme>
</head><body>
<div id="content" class="bg-primary _z_content">
  <div id="banner"><img id="img_banner" class="banner _z_banner"></div>
  <p id="title">✨ Nâng cao an toàn cùng Zalo</p>
  <div id="messages">
    <p class="message">Zalo luôn nỗ lực bảo vệ bạn:</p>
    <p class="message">• <b>Khi nhắn tin với người lạ</b>: Chú ý cảnh báo.</p>
    <p class="message">• <b>Khi nhận mã xác thực</b>: Giữ bí mật cho riêng mình.</p>
  </div>
  <div id="buttons">
    <div id="button_1" class="bg-blue _z_btn1"><p class="title">Xem video</p></div>
  </div>
  <div id="ReactionContainer"></div>
</div></body></html>"#;

    let base = OaRichCard {
        card_type: "webcontent".to_string(),
        description: Some("✨ Nâng cao an toàn với Zalo".to_string()),
        zinstant_html_url: Some("https://fixture.zadn.vn/a?data=html".to_string()),
        ..Default::default()
    };
    let parsed = parse_zinstant_html(html_single, &base).unwrap();
    assert_eq!(
        parsed.banner_thumb.as_deref(),
        Some("https://fixture.zadn.vn/upload/media/fixture/banner.webp")
    );
    assert_eq!(
        parsed.title.as_deref(),
        Some("✨ Nâng cao an toàn cùng Zalo")
    );
    let desc = parsed.description.as_deref().unwrap();
    assert!(desc.contains("• Khi nhắn tin với người lạ: Chú ý cảnh báo."));
    assert!(desc.contains("• Khi nhận mã xác thực: Giữ bí mật cho riêng mình."));
    assert_eq!(parsed.buttons.len(), 1);
    assert_eq!(parsed.buttons[0].label, "Xem video");
    assert_eq!(
        parsed.buttons[0].url.as_deref(),
        Some("https://example.invalid/video/demo")
    );
    assert!(!parsed.needs_zinstant_hydrate());

    let html_multi = r#"<!DOCTYPE html>
<html><head>
<link rel="preload" href="https://fixture.zadn.vn/zds/v1.0.9/zds_ic_sticker_solid_24.png" type="image/png">
<link rel="preload" href="https://fixture.zadn.vn/upload/media/fixture/banner.jpg" type="image/jpeg">
<zinstant-attr-theme>[{"_z_content":{"data-click-data":"{&quot;url&quot;:&quot;https://example.invalid/stickers/demo&quot;}"},"_z_b1":{"data-click-data":"https://example.invalid/stickers/demo"},"_z_b2":{"data-click-data":"https://example.invalid/links/demo"}}]</zinstant-attr-theme>
</head><body>
<div id="content" class="bg-primary _z_content">
  <div id="banner"><img id="img_banner" class="banner"></div>
  <div id="messages">
    <p class="message">Chào mừng Ngày Văn hóa Việt Nam:</p>
    <p class="message">• <b>Bộ sticker</b>: Âm thanh ba miền.</p>
  </div>
  <div id="buttons">
    <div id="button_1" class="button _z_b1"><p>Tải bộ sticker</p></div>
    <div id="button_2" class="button _z_b2"><p>Khám phá video</p></div>
  </div>
</div></body></html>"#;

    let parsed_multi = parse_zinstant_html(html_multi, &base).unwrap();
    assert_eq!(
        parsed_multi.banner_thumb.as_deref(),
        Some("https://fixture.zadn.vn/upload/media/fixture/banner.jpg")
    );
    assert_eq!(
        parsed_multi.url.as_deref(),
        Some("https://example.invalid/stickers/demo")
    );
    assert_eq!(parsed_multi.buttons.len(), 2);
    assert_eq!(parsed_multi.buttons[0].label, "Tải bộ sticker");
    assert_eq!(parsed_multi.buttons[1].label, "Khám phá video");
    assert_eq!(
        parsed_multi.buttons[1].url.as_deref(),
        Some("https://example.invalid/links/demo")
    );
}

#[test]
fn effective_oa_card_upgrades_bare_cached_message_and_persists_in_store() {
    let data_url = "https://fixture.zadn.vn/static/fixture/demo?data=html";
    let params = json!({
        "pcItem": { "data_type": 4, "data_url": data_url },
        "customMsg": { "msg": { "vi": "✨ Nâng cao an toàn với Zalo" } }
    });
    let mut fields = BTreeMap::new();
    fields.insert("content".to_string(), json!({ "params": params.to_string() }));
    let msg = ChatMessage {
        kind: MessageKind::WebContent,
        wire_ref: WireMessageRef {
            original_type: Some(json!("chat.webcontent")),
            fields,
            ..Default::default()
        },
        id: "msg_zinst_1".to_string(),
        sender: "Zalo".to_string(),
        text: "✨ Nâng cao an toàn với Zalo".to_string(),
        oa_card: Some(OaRichCard {
            card_type: "webcontent".to_string(),
            description: Some("✨ Nâng cao an toàn với Zalo".to_string()),
            ..Default::default()
        }),
        ..Default::default()
    };
    let upgraded = msg.effective_oa_card().unwrap();
    assert_eq!(upgraded.zinstant_html_url.as_deref(), Some(data_url));
    assert!(upgraded.needs_zinstant_hydrate());

    let db_path = temp_db_path("store");
    let mut store = MessageStore::open(db_path.to_str().unwrap()).unwrap();
    store
        .upsert_message(&StoredMessage {
            msg_id: "msg_zinst_1".to_string(),
            thread_id: "995144610173421775".to_string(),
            sender_id: "Zalo".to_string(),
            sender_name: "Zalo".to_string(),
            text: "✨ Nâng cao an toàn với Zalo".to_string(),
            msg_type: "chat.webcontent".to_string(),
            ts: 1795943350988,
            is_outgoing: false,
            raw_json: json!({ "oa_card": upgraded }).to_string(),
        })
        .unwrap();

    let mut hydrated = upgraded.clone();
    hydrated.banner_thumb = Some("https://fixture.zadn.vn/upload/banner.webp".to_string());
    hydrated.title = Some("✨ Nâng cao an toàn cùng Zalo".to_string());
    assert!(store.update_message_oa_card("msg_zinst_1", &hydrated).unwrap());

    let loaded = store.messages_for("995144610173421775", 10).unwrap();
    assert_eq!(loaded.len(), 1);
    let raw_val: serde_json::Value = serde_json::from_str(&loaded[0].raw_json).unwrap();
    let roundtrip: OaRichCard = serde_json::from_value(raw_val["oa_card"].clone()).unwrap();
    assert_eq!(
        roundtrip.banner_thumb.as_deref(),
        Some("https://fixture.zadn.vn/upload/banner.webp")
    );
    assert_eq!(
        roundtrip.title.as_deref(),
        Some("✨ Nâng cao an toàn cùng Zalo")
    );
    let _ = std::fs::remove_dir_all(db_path.parent().unwrap());
}
