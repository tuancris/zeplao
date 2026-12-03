//! Regression tests for the OpenCode-style TUI command palette, slash commands, and mouse hit-testing.
//!
//! Pure offline unit checks; no network, no real session, and no mock chat/user data.

use ratatui::layout::Rect;
use zalo_rust::tui::{
    filter_palette_commands, is_unresolved_global_id_ghost, rect_contains, sidebar_brand_height,
    sidebar_row_to_index, TuiApp, PALETTE_COMMANDS, SIDEBAR_ASCII_LOGO,
};

#[test]
fn filter_palette_commands_returns_all_entries_when_query_empty() {
    let all = filter_palette_commands("");
    assert_eq!(all.len(), PALETTE_COMMANDS.len());
}

#[test]
fn filter_palette_commands_matches_sync_by_keyword_and_vietnamese_label() {
    let by_en = filter_palette_commands("sync");
    assert!(by_en.iter().any(|c| c.id == "sync"));

    let by_vi = filter_palette_commands("đồng bộ");
    assert!(by_vi.iter().any(|c| c.id == "sync"));
}

#[test]
fn filter_palette_commands_matches_sidebar_and_returns_empty_on_miss() {
    let sidebar = filter_palette_commands("sidebar");
    assert!(sidebar.iter().any(|c| c.id == "sidebar"));

    let none = filter_palette_commands("nonexistent_command_xyz");
    assert!(none.is_empty());
}

#[test]
fn slash_commands_include_core_opencode_actions() {
    let names: Vec<&str> = TuiApp::SLASH_COMMANDS.iter().map(|(n, _, _)| *n).collect();
    for expected in ["sync", "refresh", "search", "sidebar", "sticker", "attach", "help"] {
        assert!(
            names.contains(&expected),
            "missing slash command /{expected}"
        );
    }
}

#[test]
fn mouse_hit_test_maps_two_line_sidebar_rows_with_scroll_offset() {
    let list_rect = Rect::new(0, 4, 34, 20);
    assert!(rect_contains(list_rect, 5, 4));
    assert!(!rect_contains(list_rect, 34, 4));
    assert_eq!(sidebar_row_to_index(list_rect, 0, 4, 10), Some(0));
    assert_eq!(sidebar_row_to_index(list_rect, 0, 5, 10), Some(0));
    assert_eq!(sidebar_row_to_index(list_rect, 0, 6, 10), Some(1));
    assert_eq!(sidebar_row_to_index(list_rect, 3, 6, 10), Some(4));
    assert_eq!(sidebar_row_to_index(list_rect, 9, 6, 10), None);
}

#[test]
fn sidebar_ascii_brand_collapses_cleanly_on_resize() {
    assert!(SIDEBAR_ASCII_LOGO.iter().all(|line| line.is_ascii()));
    assert_eq!(sidebar_brand_height(40, 24), 5);
    assert_eq!(sidebar_brand_height(28, 24), 2);
    assert_eq!(sidebar_brand_height(12, 24), 0);
    assert_eq!(sidebar_brand_height(40, 9), 0);
}

#[test]
fn unresolved_global_id_ghost_filter_hides_empty_placeholder_threads() {
    assert!(is_unresolved_global_id_ghost(
        "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA0",
        "Người dùng AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA0",
        0
    ));
    assert!(!is_unresolved_global_id_ghost(
        "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA0",
        "Người dùng AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA0",
        3
    ));
    assert!(!is_unresolved_global_id_ghost(
        "1000000000000000001",
        "Người dùng 1000000000000000001",
        0
    ));
}
