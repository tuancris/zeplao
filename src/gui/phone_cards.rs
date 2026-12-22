use super::*;
use crate::chat::{FriendshipStatus as Status, PhoneLookupResult};
use crate::message_model::MessageKind;
use std::time::{Duration, Instant};

// Only Vietnamese mobile numbers. Avoid looking up IDs, URLs and parts of longer numbers.
fn numbers(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for token in text.split(|c: char| c.is_whitespace() && c != ' ' || ",;:()[]|".contains(c)) {
        if !token.bytes().any(|c| c.is_ascii_digit()) {
            continue;
        }
        for (i, c) in token.char_indices() {
            if !matches!(c, '0' | '+' | '8')
                || token[..i].ends_with(|p: char| p.is_alphanumeric() || "+/=".contains(p))
            {
                continue;
            }
            let prefix = token[..i]
                .split_whitespace()
                .next_back()
                .unwrap_or_default();
            if !token[..i].ends_with(' ')
                && (prefix.contains('/') || prefix.contains('@') || prefix.contains('?'))
            {
                continue;
            }
            let tail = &token[i..];
            let Some(rest) = tail
                .strip_prefix("+84")
                .or_else(|| tail.strip_prefix("84"))
                .or_else(|| tail.strip_prefix('0'))
            else {
                continue;
            };
            let mut digits = String::from("0");
            for (j, d) in rest.char_indices() {
                if " .-".contains(d) {
                    continue;
                }
                if !d.is_ascii_digit() {
                    break;
                }
                digits.push(d);
                if digits.len() == 10 {
                    if matches!(digits.as_bytes()[1], b'3' | b'5' | b'7' | b'8' | b'9')
                        && !rest[j + 1..].starts_with(char::is_alphanumeric)
                        && !out.contains(&digits)
                    {
                        out.push(digits);
                    }
                    break;
                }
            }
        }
    }
    out
}

fn embedded(m: &ChatMessage) -> Option<String> {
    let raw = m.link_desc.as_deref()?.trim();
    if !raw.starts_with('{') {
        return None;
    }
    let desc: serde_json::Value = serde_json::from_str(raw).ok()?;
    let url = m
        .link_url
        .as_deref()
        .unwrap_or_default()
        .trim_end_matches('/');
    let avatar_card = m.kind == MessageKind::Link
        && url
            .strip_prefix("https://")
            .and_then(|s| s.split('/').next())
            .is_some_and(|host| host.ends_with(".avatar.talk.zdn.vn"))
        && desc["qrCodeUrl"]
            .as_str()
            .is_some_and(|s| s.starts_with("https://qr-talk.zdn.vn/"));
    if m.kind != MessageKind::Contact
        && !avatar_card
        && !matches!(url, "https://zaloapp.com" | "http://zaloapp.com")
    {
        return None;
    }
    numbers(desc.get("phone")?.as_str()?).into_iter().next()
}

pub(super) fn paired(text: &ChatMessage, card: &ChatMessage) -> bool {
    text.kind == MessageKind::Text
        && text.link_url.is_none()
        && text.oa_card.is_none()
        && card.link_desc.is_some()
        && card.reply_to_id.is_none()
        && text.sender == card.sender
        && text.is_outgoing == card.is_outgoing
        && text.ts > 0
        && card.ts > 0
        && super::messages::normalize_ts_ms(text.ts)
            .abs_diff(super::messages::normalize_ts_ms(card.ts))
            <= 2000
        && embedded(card).is_some_and(|phone| numbers(&text.text).contains(&phone))
}

#[derive(Default)]
pub(super) struct Cache {
    entries: HashMap<String, (Instant, Option<PhoneLookupResult>)>,
    last: Option<Instant>,
}
impl Cache {
    pub(super) fn finish(&mut self, phone: String, result: Option<PhoneLookupResult>) {
        self.entries.insert(phone, (Instant::now(), result));
    }
    fn lookup(&mut self, ui: &egui::Ui, uin: &str, phone: &str) -> Option<&PhoneLookupResult> {
        if !self.entries.get(phone).is_some_and(|(at, p)| {
            at.elapsed() < Duration::from_secs(if p.is_some() { 1800 } else { 300 })
        }) && !uin.is_empty()
            && ui
                .clip_rect()
                .expand(80.)
                .contains(ui.next_widget_position())
        {
            let delay = Duration::from_millis(1200);
            if let Some(wait) = self.last.and_then(|t| delay.checked_sub(t.elapsed())) {
                ui.ctx().request_repaint_after(wait);
            } else if WORKER_TX.get().is_some_and(|tx| {
                tx.send(WorkerCmd::CardPhone {
                    uin: uin.into(),
                    phone: phone.into(),
                })
                .is_ok()
            }) {
                self.last = Some(Instant::now());
                if self.entries.len() >= 512 {
                    if let Some(key) = self
                        .entries
                        .iter()
                        .min_by_key(|(_, v)| v.0)
                        .map(|(k, _)| k.clone())
                    {
                        self.entries.remove(&key);
                    }
                }
                self.finish(phone.into(), None);
            }
        }
        self.entries.get(phone)?.1.as_ref()
    }
    pub(super) fn cards(
        &mut self,
        ui: &egui::Ui,
        m: &ChatMessage,
        next: Option<&ChatMessage>,
        uin: &str,
        statuses: &HashMap<String, Status>,
        friends: Option<&HashSet<String>>,
        blocked: &HashMap<String, crate::chat::BlockedContact>,
    ) -> Vec<Card> {
        if m.text == crate::chat::VANISH_EXPIRED_TEXT
            || m.text.starts_with("[Tin nhắn đã thu hồi]")
            || m.text.starts_with("[Đã thu hồi]")
        {
            return vec![];
        }
        let native = embedded(m);
        let phones = if let Some(p) = native.as_ref() {
            vec![p.clone()]
        } else if m.kind == MessageKind::Text && m.link_url.is_none() && m.oa_card.is_none() {
            numbers(&m.text)
        } else {
            return vec![];
        };
        let attached = next.and_then(|n| embedded(n).map(|p| (n, p)));
        phones
            .into_iter()
            .filter_map(|phone| {
                let profile = self.lookup(ui, uin, &phone);
                let (id, name, avatar, status) = if let Some(p) = profile {
                    let id = &p.user_id;
                    let status = statuses
                        .get(id)
                        .copied()
                        .filter(|s| *s != Status::Unknown)
                        .unwrap_or_else(|| {
                            if friends.is_some_and(|f| f.contains(id)) {
                                Status::Friend
                            } else {
                                p.friendship
                            }
                        });
                    (id.clone(), p.display_name.clone(), p.avatar.clone(), status)
                } else if native.is_some() || attached.as_ref().is_some_and(|(_, p)| p == &phone) {
                    let m = if native.is_some() {
                        m
                    } else {
                        attached.as_ref()?.0
                    };
                    (
                        String::new(),
                        m.link_title.clone().unwrap_or_else(|| "Liên hệ".into()),
                        m.link_thumb.clone().unwrap_or_default(),
                        Status::Unknown,
                    )
                } else {
                    return None;
                };
                let active = !id.is_empty() && id != uin && !blocked.contains_key(&id);
                Some(Card {
                    native: native.is_some(),
                    phone,
                    id,
                    name,
                    avatar,
                    status,
                    active,
                })
            })
            .collect()
    }
}
pub(super) struct Card {
    pub(super) native: bool,
    phone: String,
    id: String,
    name: String,
    avatar: String,
    status: Status,
    active: bool,
}
impl Card {
    pub(super) fn draw(
        &self,
        ui: &mut egui::Ui,
        width: f32,
        textures: &HashMap<String, TextureHandle>,
        loading: &mut HashSet<String>,
    ) -> Option<BubbleAction> {
        let mut action = None;
        let w = width.min(288.);
        ui.add_space(4.);
        let (rect, _) = ui.allocate_exact_size(egui::vec2(w, 78.), egui::Sense::hover());
        let painter = ui.painter().with_clip_rect(rect.intersect(ui.clip_rect()));
        painter.rect_filled(rect, 10., Color32::from_rgb(12, 100, 216));
        let x = if w >= 170. {
            paint_user_avatar(
                &painter,
                rect.left_center() + egui::vec2(30., 0.),
                19.,
                &self.name,
                false,
                Some(&self.avatar),
                textures,
                loading,
            );
            58.
        } else {
            6.
        };
        let p = &self.phone;
        let label = format!("{} {} {}", &p[..3], &p[3..6], &p[6..]);
        for (s, y, size) in [(&self.name, 16., 15.), (&label, 41., 13.)] {
            let galley =
                painter.layout_no_wrap(s.clone(), FontId::proportional(size), Color32::WHITE);
            painter.galley(rect.min + egui::vec2(x, y), galley, Color32::WHITE);
        }
        if self.active {
            let friend = self.status == Status::Friend;
            let stacked = w < 190.;
            let bw = if stacked || friend { w } else { (w - 6.) / 2. };
            let mut buttons = |ui: &mut egui::Ui| {
                if !friend {
                    let label = match self.status {
                        Status::OutgoingPending => "Đã gửi",
                        Status::IncomingPending => "Đồng ý",
                        _ => "Kết bạn",
                    };
                    ui.add_enabled_ui(self.status != Status::OutgoingPending, |ui| {
                        if ui.add_sized([bw, 30.], egui::Button::new(label)).clicked() {
                            action = Some(BubbleAction::CardFriend(
                                self.id.clone(),
                                self.name.clone(),
                                self.status == Status::IncomingPending,
                            ));
                        }
                    });
                }
                if ui
                    .add_sized([bw, 30.], egui::Button::new("Nhắn tin"))
                    .clicked()
                {
                    action = Some(BubbleAction::CardChat(
                        self.id.clone(),
                        self.name.clone(),
                        self.avatar.clone(),
                    ));
                }
            };
            if stacked {
                buttons(ui)
            } else {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.;
                    buttons(ui);
                });
            }
        }
        if ui
            .add_sized(
                [w, 30.],
                egui::Button::new(if w < 165. {
                    "Sao chép số"
                } else {
                    "Sao chép số điện thoại"
                }),
            )
            .clicked()
        {
            ui.ctx().copy_text(self.phone.clone());
        }
        action
    }
}

#[test]
fn phone_card_numbers() {
    assert_eq!(
        numbers("Lh 0391234567 hoặc +84 391 234 567, 0912.345.678"),
        ["0391234567", "0912345678"]
    );
    assert!(
        numbers("20:45 10391234567 03912345671 https://a.vn/0391234567 id0391234567").is_empty()
    );
}

#[test]
fn phone_card_pair_and_actions() {
    let ctx = egui::Context::default();
    let text = ChatMessage {
        kind: MessageKind::Text,
        text: "Lh 0391234567".into(),
        ts: 1797911383439,

        ..Default::default()
    };
    let link = ChatMessage {
        kind: MessageKind::Link,
        ts: 1797911383519,
        link_url: Some("https://s120.avatar.talk.zdn.vn/7/avatar.jpg".into()),
        link_title: Some("Minh An".into()),
        link_desc: Some(
            r#"{"phone":"0391234567","qrCodeUrl":"https://qr-talk.zdn.vn/example"}"#.into(),
        ),
        ..Default::default()
    };
    assert!(paired(&text, &link));
    let mut other = link.clone();
    other.sender = "other".into();
    assert!(!paired(&text, &other));
    other = link.clone();
    other.ts += 5000;
    assert!(!paired(&text, &other));
    other.link_url = Some("https://example.com".into());
    assert!(embedded(&other).is_none());
    other.link_url = Some("https://zaloapp.com".into());
    assert!(embedded(&other).is_some());
    let mut cache = Cache::default();
    let _ = ctx.run(Default::default(), |ctx| {
        egui::CentralPanel::default().show(ctx, |ui| {
            let statuses = HashMap::new();
            let blocked = HashMap::new();
            let cards = cache.cards(ui, &link, None, "", &statuses, None, &blocked);
            assert_eq!(cards.len(), 1);
            assert!(cards[0].native && !cards[0].active);
            assert_eq!(cards[0].name, "Minh An");
            assert!(cache
                .cards(ui, &text, None, "", &statuses, None, &blocked)
                .is_empty());
            let fallback = cache.cards(ui, &text, Some(&link), "", &statuses, None, &blocked);
            assert_eq!(fallback.len(), 1);
            assert!(!fallback[0].native && fallback[0].name == "Minh An");
            cache.finish(
                "0391234567".into(),
                Some(PhoneLookupResult {
                    user_id: "42".into(),
                    display_name: "Test".into(),
                    avatar: String::new(),
                    phone: String::new(),
                    zalo_name: String::new(),
                    status: String::new(),
                    friendship: Status::Stranger,
                }),
            );
            let merged = cache.cards(ui, &text, Some(&link), "", &statuses, None, &blocked);
            assert_eq!(merged.len(), 1);
            assert!(!merged[0].native && merged[0].active);
            let cards = cache.cards(ui, &text, None, "", &statuses, None, &blocked);
            assert!(cards[0].active && !cards[0].native && cards[0].status == Status::Stranger);
            let friends = HashSet::from(["42".to_owned()]);
            assert_eq!(
                cache.cards(ui, &link, None, "", &statuses, Some(&friends), &blocked)[0].status,
                Status::Friend
            );
            assert!(!cache.cards(ui, &link, None, "42", &statuses, None, &blocked)[0].active);
            for w in [140., 288.] {
                cards[0].draw(ui, w, &HashMap::new(), &mut HashSet::new());
            }
        });
    });
}

#[test]
fn phone_card_clicks() {
    let mut card = Card {
        native: true,
        phone: "0391234567".into(),
        id: "42".into(),
        name: "Test".into(),
        avatar: String::new(),
        status: Status::Stranger,
        active: true,
    };
    for (x, y, mode) in [
        (50., 107., 0),
        (220., 107., 1),
        (130., 140., 2),
        (50., 107., 3),
        (50., 107., 4),
        (50., 107., 5),
    ] {
        card.status = match mode {
            3 => Status::Friend,
            4 => Status::OutgoingPending,
            5 => Status::IncomingPending,
            _ => Status::Stranger,
        };
        let ctx = egui::Context::default();
        let pos = egui::pos2(x, y);
        let mut action = None;
        let mut copied = String::new();
        for pressed in [None, Some(true), Some(false)] {
            let mut input = egui::RawInput::default();
            input.events.push(egui::Event::PointerMoved(pos));
            if let Some(pressed) = pressed {
                input.events.push(egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: Default::default(),
                });
            }
            let out = ctx.run(input, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    action = card.draw(ui, 288., &HashMap::new(), &mut HashSet::new());
                });
            });
            copied = out.platform_output.copied_text;
        }
        match mode {
            0 | 5 => assert!(
                action
                    == Some(BubbleAction::CardFriend(
                        "42".into(),
                        "Test".into(),
                        mode == 5
                    ))
            ),
            1 | 3 => assert!(
                action
                    == Some(BubbleAction::CardChat(
                        "42".into(),
                        "Test".into(),
                        String::new()
                    ))
            ),
            2 => assert_eq!(copied, card.phone),
            _ => assert!(action.is_none()),
        }
    }
}
