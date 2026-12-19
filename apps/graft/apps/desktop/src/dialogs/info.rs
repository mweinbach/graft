//! Informational dialogs: keyboard shortcuts and About Graft.

use rune::{Align, El, ScrollSpec, col, icon, row, text};

use super::{close_button, dialog_body, dialog_card, dialog_footer};
use crate::icons;
use crate::theme::{self, FONT_LG, FONT_SM_NUM, FONT_UI, GitTheme};

const SHORTCUTS: &[(&str, &str)] = &[
    ("Command palette", "⌘K"),
    ("Changes tab", "⌘1"),
    ("History tab", "⌘2"),
    ("Repositories", "⌘T"),
    ("Branches", "⌘B"),
    ("Worktrees", "⌘⇧W"),
    ("New branch", "⌘⇧N"),
    ("New repository", "⌘N"),
    ("Clone repository", "⌘⇧O"),
    ("Add local repository", "⌘O"),
    ("Create pull request", "⌘R"),
    ("Fetch origin", "⌘⇧F"),
    ("Refresh repository", "⌘⇧R"),
    ("Pull origin", "⌘⇧P"),
    ("Push origin", "⌘P"),
    ("Filter changes", "⌘F"),
    ("Find in diff", "/"),
    ("Toggle split diff", "⌘\\"),
    ("Toggle all branches", "⌘⇧B"),
    ("Next / Previous hunk", "] / ["),
    ("Next / Previous item", "↓ / ↑"),
    ("Merge branch", "⌘⇧M"),
    ("Stash all changes", "⌘⇧S"),
    ("Reflog / Recovery", "⌘L"),
    ("Git command log", "⌘⇧L"),
    ("Open in editor", "⌘⇧A"),
    ("View on GitHub", "⌘⇧G"),
    ("Preferences", "⌘,"),
    ("Keyboard shortcuts", "⌘/"),
    ("Undo last commit", "⌘Z"),
    ("Commit changes", "⌘Enter"),
    ("Generate commit message", "⌘⇧I"),
    ("Open in shell", "⌃\u{60}"),
    ("Close dialog", "Esc"),
];

/// Shortcut glyphs for this platform: Command on macOS, Ctrl+ on Windows and Linux.
fn shortcut_keys(keys: &str) -> String {
    if theme::mac_keys() {
        keys.to_string()
    } else {
        keys.replace('⌘', "Ctrl+")
            .replace('⇧', "Shift+")
            .replace('⌃', "Ctrl+")
    }
}

pub(super) fn keyboard_shortcuts(t: &GitTheme) -> El {
    let split = SHORTCUTS.len().div_ceil(2);
    let column = |items: &[(&str, &str)], side: &str| -> El {
        let mut list = col().grow(1.0).min_w(0.0);
        for (label, keys) in items {
            list = list.child(
                row()
                    .key(format!("shortcut-{side}-{label}"))
                    .w_full()
                    .h(26.0)
                    .gap(12.0)
                    .center_y()
                    .child(
                        text(*label)
                            .font(FONT_UI)
                            .color(t.text)
                            .grow(1.0)
                            .min_w(0.0)
                            .truncate(),
                    )
                    .child(theme::kbd(t, shortcut_keys(keys)).shrink_by(0.0)),
            );
        }
        list
    };
    dialog_card(t, "dialog-shortcuts", "Keyboard shortcuts", 560.0)
        .child(
            dialog_body().child(
                row()
                    .w_full()
                    .gap(32.0)
                    .items_start()
                    .child(column(&SHORTCUTS[..split], "left"))
                    .child(column(&SHORTCUTS[split..], "right")),
            ),
        )
        .child(dialog_footer(t).child(close_button(t)))
}

pub(super) fn about(t: &GitTheme) -> El {
    dialog_card(t, "dialog-about", "About Graft", 480.0)
        .child(
            col()
                .w_full()
                .min_h(0.0)
                .shrink()
                .padding(28.0)
                .gap(8.0)
                .items_center()
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .child(
                    row()
                        .size(64.0, 64.0)
                        .center()
                        .radius(16.0)
                        .fill(t.box_alt_bg)
                        .border(1.0, t.border_muted)
                        .mb(8.0)
                        .child(
                            icon(&icons::GIT_BRANCH, 30.0)
                                .color(rune_theme_opencode::brand(t.dark)),
                        ),
                )
                .child(text("Graft").font(FONT_LG).color(t.text))
                .child(
                    text(format!("Version {}", env!("CARGO_PKG_VERSION")))
                        .font(FONT_SM_NUM)
                        .color(t.text_muted),
                )
                .child(
                    text("Native, GPU-rendered Git client built in Rust with Rune.")
                        .w_full()
                        .font(FONT_UI)
                        .color(t.text_secondary)
                        .wrap()
                        .align(Align::Center),
                ),
        )
        .child(dialog_footer(t).child(close_button(t)))
}
