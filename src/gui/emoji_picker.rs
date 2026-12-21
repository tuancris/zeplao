use super::*;

const SYMBOLS: &str = "
😀 😃 😄 😁 😆 😅 😂 🤣 😊 😇 🙂 🙃 😉 😌 😍 🥰 😘 😗 😙 😚
😋 😛 😝 😜 🤪 🤨 🧐 🤓 😎 🥳 🤩 😏 😒 😞 😔 😟 😕 🙁 ☹️ 😣
😖 😫 😩 🥺 😢 😭 😤 😠 😡 🤬 🤯 😳 🥵 🥶 😱 😨 😰 😥 😓 🤗
🤔 🤭 🤫 🤥 😶 😐 😑 😬 🙄 😯 😦 😧 😮 😲 🥱 😴 🤤 😪 😵 🤐
🥴 🤢 🤮 🤧 😷 🤒 🤕 🤑 🤠 😈 👿 🤡 👻 💀 👽 🤖 😺 😸 😹 😻
😼 😽 🙀 😿 😾 🙈 🙉 🙊 👀 👋 🤚 ✋ 🖐️ 👌 ✌️ 🤞 🤟 🤘 🤙 👍
👎 👊 ✊ 🤛 🤜 👏 🙌 👐 🤲 🤝 🙏 💪 👈 👉 👆 👇 ☝️ ✍️ 🤦 🤷
❤️ 🧡 💛 💚 💙 💜 🖤 🤍 🤎 💔 ❣️ 💕 💞 💓 💗 💖 💘 💝 💋 💌
💯 💢 💥 💫 💦 💨 🔥 ✨ ⭐ 🌟 ⚡ ☀️ 🌙 🌈 ☔ ❄️ 🎉 🎊 🎁 🎂
🌹 🌷 🌸 🌻 💐 🍀 🌱 🌵 🐶 🐱 🐭 🐹 🐰 🦊 🐻 🐼 🐯 🐷 🐸 🐵
🐔 🐧 🐥 🦄 🐝 🦋 🐢 🐟 🐬 🍎 🍊 🍋 🍉 🍇 🍓 🍒 🍑 🥑 🍔 🍕
🍜 🍚 🍣 🍦 🍰 ☕ 🍵 🍺 🍻 🥂 🍷 ⚽ 🏀 🏆 🎯 🎮 🎵 🎤 🎧 📷
🚗 ✈️ 🚀 🏠 💡 💰 📌 ⏰ ✅ ❌ ⚠️ ❓ ❗";

pub(super) fn grid(ui: &mut egui::Ui) -> Option<&'static str> {
    let mut picked = None;
    let symbols: Vec<_> = SYMBOLS.split_whitespace().collect();
    let cols = ((ui.available_width() - 16.0) / 40.0).floor().max(1.0) as usize;
    ui.spacing_mut().item_spacing = egui::vec2(2.0, 2.0);
    egui::ScrollArea::vertical()
        .id_salt("composer_emoji")
        .auto_shrink([false, false])
        .show_rows(ui, 38.0, symbols.len().div_ceil(cols), |ui, rows| {
            for row in rows {
                ui.horizontal(|ui| {
                    for &symbol in symbols.iter().skip(row * cols).take(cols) {
                        let response = ui
                            .add_sized(
                                [38.0, 38.0],
                                egui::Button::new(RichText::new(symbol).size(24.0)).frame(false),
                            )
                            .on_hover_cursor(CursorIcon::PointingHand);
                        if response.clicked() {
                            picked = Some(symbol);
                        }
                    }
                });
            }
        });
    picked
}

pub(super) fn insert(ctx: &egui::Context, id: Id, text: &mut String, symbol: &str) {
    let mut state = egui::TextEdit::load_state(ctx, id).unwrap_or_default();
    let end = text.chars().count();
    let range = state
        .cursor
        .char_range()
        .map(|r| r.primary.index.min(r.secondary.index)..r.primary.index.max(r.secondary.index))
        .unwrap_or(end..end);
    let byte = |n| text.char_indices().nth(n).map_or(text.len(), |(i, _)| i);
    text.replace_range(byte(range.start)..byte(range.end), symbol);
    let cursor = egui::text::CCursor::new(range.start.min(end) + symbol.chars().count());
    state
        .cursor
        .set_char_range(Some(egui::text::CCursorRange::one(cursor)));
    state.store(ctx, id);
    ctx.memory_mut(|m| m.request_focus(id));
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn click_face_in_narrow_and_wide_picker() {
        for width in [310.0, 980.0] {
            let ctx = egui::Context::default();
            let pos = egui::pos2(147.0, 27.0);
            let mut result = None;
            for pressed in [None, Some(true), Some(false)] {
                let mut input = egui::RawInput::default();
                input.screen_rect = Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(width, 210.0),
                ));
                input.events.push(egui::Event::PointerMoved(pos));
                if let Some(pressed) = pressed {
                    input.events.push(egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: Default::default(),
                    });
                }
                let _ = ctx.run(input, |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        result = grid(ui).or(result);
                    });
                });
            }
            assert_eq!(result, Some("😁"));
        }
    }
    #[test]
    fn emoji_selection_and_repeat() {
        let ctx = egui::Context::default();
        let id = Id::new("composer");
        let mut text = "@Đạt abc nhé".to_owned();
        let mut state = egui::TextEdit::load_state(&ctx, id).unwrap_or_default();
        state
            .cursor
            .set_char_range(Some(egui::text::CCursorRange::two(
                egui::text::CCursor::new(8),
                egui::text::CCursor::new(5),
            )));
        state.store(&ctx, id);
        insert(&ctx, id, &mut text, "❤️");
        insert(&ctx, id, &mut text, "😁");
        assert_eq!(text, "@Đạt ❤️😁 nhé");
        assert!(ctx.memory(|m| m.has_focus(id)));
        let mut empty = String::new();
        insert(&ctx, id.with("new"), &mut empty, "😂");
        assert_eq!(empty, "😂");
    }
}
