//! All GitHub Desktop modal dialogs, PR Checks popover, Context Menu overlay,
//! Top Banners (Merge/Rebase/Cherry-pick in progress, Push rejected), and Toast stack.

mod branch;
mod conflicts;
mod extras;
mod info;
mod overlays;
mod pr_checks;
mod repo;
mod settings;

use std::path::PathBuf;

use rune::{
    Color, Cursor, El, FileDialogOptions, Icon, ScrollSpec, TextEdit, Transition, col, el, icon,
    row, text, text_input,
};

use crate::icons;
use crate::state::{AppState, Dialog};
use crate::theme::{
    self, CONTROL_HEIGHT, FONT_MD, FONT_SM, FONT_UI, FONT_UI_MEDIUM, FONT_UI_SEMIBOLD, GitTheme,
    HOVER_IN, HOVER_OUT, RADIUS, RADIUS_SM, SPRING_POPOVER,
};

pub use overlays::{banner_view, context_menu_overlay, toast_overlay};

/// GitHub Desktop's dialog header height (.dialog-header: 50px, a hairline under it).
pub(super) const DIALOG_HEADER_HEIGHT: f32 = 50.0;
/// Rune's large radius for modal cards.
pub(super) const DIALOG_RADIUS: f32 = 10.0;

thread_local! {
    static DIALOG_IS_TOP_MODAL: std::cell::Cell<bool> = const { std::cell::Cell::new(true) };
}

pub(super) fn dismiss_dialog(s: &mut AppState) {
    if matches!(s.dialog, Dialog::Preferences { .. }) {
        s.modal_field_1.clear();
        s.modal_field_2.clear();
        s.modal_field_3.clear();
        s.modal_textarea.clear();
        s.remote_url_input.clear();
    }
    s.dialog = Dialog::None;
    s.merge_preview = None;
    s.pending_discard_selection = None;
    s.conflict_preview_path = None;
    s.conflict_preview_text.clear();
    s.conflict_preview_loading = false;
}

pub(super) fn dialog_scrim(t: &GitTheme, card: El) -> El {
    el().key("dialog-scrim")
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .padding(24.0)
        .center()
        .fill(t.overlay_scrim)
        .child(
            col()
                .w_full()
                .h_full()
                .max_h(720.0)
                .min_w(0.0)
                .min_h(0.0)
                .center()
                .child(card),
        )
}

/// A modal card: Rune's raised surface and overlay elevation, headed by GitHub Desktop's 50px
/// title bar (14px semibold title, a close button at the top right, a 1px hairline under it).
pub(super) fn dialog_card(t: &GitTheme, key: &str, title: &str, width: f32) -> El {
    let header = row()
        .key(format!("{key}-header"))
        .w_full()
        .h(DIALOG_HEADER_HEIGHT)
        .shrink_by(0.0)
        .pl(20.0)
        .pr(12.0)
        .gap(10.0)
        .center_y()
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border)
        .child(
            text(title.to_string())
                .font(FONT_MD)
                .color(t.text)
                .truncate()
                .grow(1.0)
                .min_w(0.0),
        )
        .child(
            row()
                .key(format!("{key}-close"))
                .role("button")
                .label("Close")
                .size(24.0, 24.0)
                .center()
                .radius(RADIUS_SM)
                .cursor(Cursor::Pointer)
                .hover_fill(t.hover_overlay)
                .hover_motion(HOVER_IN, HOVER_OUT)
                .press_scale(0.94)
                .on_press(dismiss_dialog)
                .child(icon(&icons::X, 16.0).color(t.text_secondary)),
        );
    let mut card = col()
        .key(key)
        .role("dialog")
        .label(title)
        .w(width)
        .max_w_full()
        .max_h_full()
        .min_w(0.0)
        .min_h(0.0)
        .fill(t.raised_bg)
        .radius(DIALOG_RADIUS)
        .transition(crate::theme::crisp_transition(
            Transition::scale(0.985).combined(Transition::opacity()),
        ))
        .transition_motion(SPRING_POPOVER, SPRING_POPOVER)
        .child(header);
    if DIALOG_IS_TOP_MODAL.get() {
        card = card
            .modal(true, dismiss_dialog)
            .on_escape(|s: &mut AppState, _| dismiss_dialog(s));
    }
    theme::overlay(t, card)
}

/// The line under a dialog's title bar that says what the dialog does.
pub(super) fn dialog_subtitle(t: &GitTheme, subtitle: &str) -> El {
    text(subtitle.to_string())
        .font(FONT_UI)
        .color(t.text_secondary)
        .wrap()
}

pub(super) fn dialog_body() -> El {
    col()
        .w_full()
        .min_h(0.0)
        .shrink()
        .padding(20.0)
        .gap(14.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
}

pub(super) fn dialog_footer(t: &GitTheme) -> El {
    row()
        .w_full()
        .h(56.0)
        .shrink_by(0.0)
        .px(20.0)
        .gap(8.0)
        .center_y()
        .justify_end()
        .border_sides([1.0, 0.0, 0.0, 0.0], t.border)
}

pub(super) fn cancel_button(t: &GitTheme) -> El {
    theme::secondary_button(t, "dialog-cancel", "Cancel", true, |s: &mut AppState, _| {
        dismiss_dialog(s)
    })
}

pub(super) fn close_button(t: &GitTheme) -> El {
    theme::secondary_button(t, "dialog-close", "Close", true, |s: &mut AppState, _| {
        dismiss_dialog(s)
    })
}

pub(super) fn form_field(t: &GitTheme, label: &str, control: El) -> El {
    col()
        .w_full()
        .gap(5.0)
        .child(text(label).font(FONT_UI_SEMIBOLD).color(t.text))
        .child(control)
}

/// Expand a leading `~` or `~/...` against the user's home directory on native targets.
pub(super) fn expand_tilde(raw: &str) -> PathBuf {
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(rest) = raw.strip_prefix('~')
        && (rest.is_empty() || rest.starts_with('/'))
        && let Some(home) = std::env::home_dir()
    {
        let suffix = rest.trim_start_matches('/');
        return if suffix.is_empty() {
            home
        } else {
            home.join(suffix)
        };
    }
    PathBuf::from(raw)
}

/// Return the first existing directory along `path`'s ancestors so native folder pickers don't
/// receive a nonexistent initial URL.
pub(super) fn existing_directory(path: &std::path::Path) -> Option<PathBuf> {
    if path.as_os_str().is_empty() {
        return None;
    }
    let expanded = path.to_str().map(expand_tilde);
    let path = expanded.as_deref().unwrap_or(path);
    path.ancestors()
        .find(|p| !p.as_os_str().is_empty() && p.is_dir())
        .map(PathBuf::from)
}

pub(super) fn choose_folder_button(
    t: &GitTheme,
    key: &str,
    start: PathBuf,
    access: fn(&mut AppState) -> &mut TextEdit,
) -> El {
    theme::secondary_button(
        t,
        format!("{key}-choose"),
        "Choose…",
        true,
        move |s: &mut AppState, tx: &mut rune::Tx| {
            let opened_dialog = s.dialog.clone();
            let typed = access(s).text.trim().to_string();
            let candidate = if typed.is_empty() {
                start.clone()
            } else {
                expand_tilde(&typed)
            };
            tx.open_folder(
                FileDialogOptions {
                    directory: existing_directory(&candidate),
                    ..Default::default()
                },
                move |s: &mut AppState, result, _| match result {
                    Ok(Some(path)) => {
                        if s.dialog != opened_dialog {
                            return;
                        }
                        access(s).replace_text(path.to_string_lossy().to_string());
                    }
                    Ok(None) => {}
                    Err(err) => {
                        tracing::warn!(%err, "failed to choose folder");
                        s.push_toast(format!("Couldn't open folder picker: {err}"), true);
                    }
                },
            );
        },
    )
}

/// A path field with GitHub Desktop's Choose… button beside it, which fills the field from the
/// native folder picker.
pub(super) fn path_field(
    t: &GitTheme,
    label: &str,
    key: &str,
    edit: &TextEdit,
    placeholder: impl Into<String>,
    start: PathBuf,
    access: fn(&mut AppState) -> &mut TextEdit,
) -> El {
    form_field(
        t,
        label,
        row()
            .w_full()
            .gap(8.0)
            .center_y()
            .child(
                theme::input_box(t, key, edit, placeholder, access)
                    .grow(1.0)
                    .min_w(0.0),
            )
            .child(choose_folder_button(t, key, start, access)),
    )
}

pub(super) fn hint_text(t: &GitTheme, body: impl Into<String>) -> El {
    let body: String = body.into();
    text(body).font(FONT_SM).color(t.text_muted).wrap()
}

pub(super) fn h_divider_keyed(t: &GitTheme, key: &str) -> El {
    el().key(key).w_full().h(1.0).my(4.0).fill(t.border)
}

pub(super) fn search_box(
    t: &GitTheme,
    key: &str,
    edit: &TextEdit,
    placeholder: &str,
    access: fn(&mut AppState) -> &mut TextEdit,
) -> El {
    let k = theme::kit(t.dark);
    let field = row()
        .w_full()
        .h(CONTROL_HEIGHT)
        .px(8.0)
        .gap(6.0)
        .center_y()
        .radius(RADIUS)
        .fill(t.raised_bg)
        .focus_within_ring(1.0, -1.0, t.focus)
        .child(icon(&icons::SEARCH, 12.0).color(t.text_muted))
        .child(
            row()
                .grow(1.0)
                .min_w(0.0)
                .h_full()
                .center_y()
                .clip_rounded(0.0)
                .child(
                    text_input(edit, FONT_UI)
                        .key(key)
                        .label(placeholder.to_string())
                        .grow(1.0)
                        .min_w(0.0)
                        .single_line()
                        .no_focus_ring()
                        .color(t.text)
                        .placeholder(placeholder, t.text_muted)
                        .caret(t.text, t.accent.alpha(0.35))
                        .on_edit(access),
                ),
        );
    k.elevate(field, k.elevation.input())
}

pub(super) fn dialog_tab(t: &GitTheme, key: &str, label: &str, active: bool) -> El {
    col()
        .key(key)
        .h(32.0)
        .px(10.0)
        .items_center()
        .cursor(Cursor::Pointer)
        .hover_fill(t.box_hover_bg)
        .hover_motion(HOVER_IN, HOVER_OUT)
        .child(
            row().grow(1.0).center().child(
                text(label)
                    .font(if active {
                        FONT_UI_SEMIBOLD
                    } else {
                        FONT_UI_MEDIUM
                    })
                    .color(if active { t.text } else { t.text_secondary }),
            ),
        )
        .child(
            el().w_full()
                .h(2.0)
                .fill(if active { t.accent } else { Color::TRANSPARENT }),
        )
}

pub(super) fn nav_item(
    t: &GitTheme,
    key: &str,
    label: &str,
    glyph: &'static Icon,
    active: bool,
    on_press: impl Fn(&mut AppState) + 'static,
) -> El {
    row()
        .key(key)
        .w_full()
        .h(30.0)
        .px(8.0)
        .gap(8.0)
        .center_y()
        .radius(RADIUS)
        .fill(if active {
            t.box_selected_bg
        } else {
            Color::TRANSPARENT
        })
        .hover_fill(if active {
            t.box_selected_bg
        } else {
            t.hover_overlay
        })
        .hover_motion(HOVER_IN, HOVER_OUT)
        .cursor(Cursor::Pointer)
        .on_press(move |s: &mut AppState| on_press(s))
        .child(icon(glyph, 16.0).color(if active { t.text } else { t.text_secondary }))
        .child(
            text(label)
                .font(if active { FONT_UI_SEMIBOLD } else { FONT_UI })
                .color(if active { t.text } else { t.text_secondary })
                .truncate(),
        )
}

pub(super) fn radio_dot(t: &GitTheme, selected: bool) -> El {
    let mut dot = el()
        .size(14.0, 14.0)
        .radius(7.0)
        .center()
        .fill(if selected { t.accent } else { t.raised_bg })
        .border(
            1.0,
            if selected {
                t.accent
            } else {
                t.border_contrast
            },
        );
    if selected {
        dot = dot.child(el().size(6.0, 6.0).radius(3.0).fill(t.text_on_accent));
    }
    dot
}

pub(super) fn radio_row(
    t: &GitTheme,
    key: &str,
    label: String,
    hint: Option<String>,
    selected: bool,
    on_press: impl Fn(&mut AppState) + 'static,
) -> El {
    let mut body = col().grow(1.0).min_w(0.0).gap(2.0).child(
        text(label)
            .font(if selected { FONT_UI_SEMIBOLD } else { FONT_UI })
            .color(t.text)
            .truncate(),
    );
    if let Some(hint) = hint {
        body = body.child(text(hint).font(FONT_SM).color(t.text_secondary).wrap());
    }
    row()
        .key(key)
        .w_full()
        .padding(6.0)
        .gap(8.0)
        .items_start()
        .radius(RADIUS_SM)
        .hover_fill(t.box_hover_bg)
        .hover_motion(HOVER_IN, HOVER_OUT)
        .cursor(Cursor::Pointer)
        .on_press(move |s: &mut AppState| on_press(s))
        .child(radio_dot(t, selected))
        .child(body)
}

pub(super) fn checkbox_row(
    t: &GitTheme,
    key: &str,
    label: impl Into<String>,
    checked: bool,
    on_toggle: impl Fn(&mut AppState) + Clone + 'static,
) -> El {
    let label: String = label.into();
    let row_toggle = on_toggle.clone();
    row()
        .key(key)
        .w_full()
        .gap(8.0)
        .center_y()
        .cursor(Cursor::Pointer)
        .on_press(move |s: &mut AppState| row_toggle(s))
        .child(
            theme::checkbox(
                t,
                format!("{key}-box"),
                checked,
                false,
                move |s: &mut AppState, _| on_toggle(s),
            )
            .shrink_by(0.0)
            .label(label.clone()),
        )
        .child(
            text(label)
                .font(FONT_UI)
                .color(t.text)
                .wrap()
                .grow(1.0)
                .min_w(0.0),
        )
}

pub(super) fn template_list(
    t: &GitTheme,
    key: &str,
    templates: &'static [&'static str],
    selected: usize,
    on_select: impl Fn(&mut AppState, usize) + Clone + 'static,
) -> El {
    let mut list = col()
        .w_full()
        .h(104.0)
        .padding(2.0)
        .gap(1.0)
        .radius(RADIUS_SM)
        .border(1.0, t.border_contrast.alpha(0.55))
        .fill(t.bg)
        .scroll(ScrollSpec {
            stick_bottom: false,
        });
    for (idx, name) in templates.iter().enumerate() {
        let on = idx == selected;
        let action = on_select.clone();
        list = list.child(
            row()
                .key(format!("{key}-{idx}"))
                .w_full()
                .h(20.0)
                .px(6.0)
                .center_y()
                .radius(2.0)
                .fill(if on {
                    t.box_selected_bg
                } else {
                    Color::TRANSPARENT
                })
                .hover_fill(if on {
                    t.box_selected_bg
                } else {
                    t.box_hover_bg
                })
                .cursor(Cursor::Pointer)
                .on_press(move |s: &mut AppState| action(s, idx))
                .child(
                    text(*name)
                        .font(if on { FONT_UI_SEMIBOLD } else { FONT_UI })
                        .color(t.text)
                        .truncate(),
                ),
        );
    }
    list
}

pub(super) fn commit_label(s: &AppState, sha: &str) -> String {
    s.commits
        .iter()
        .find(|c| c.sha == sha)
        .map(|c| format!("{} {}", c.short_sha, c.summary))
        .unwrap_or_else(|| sha.chars().take(7).collect())
}

/// The active modal, dimmed behind a full-window scrim.
pub fn dialog_overlay(s: &AppState, t: &GitTheme) -> Option<El> {
    DIALOG_IS_TOP_MODAL.set(s.context_menu.as_ref().is_none_or(|m| m.items.is_empty()));
    let card = match &s.dialog {
        Dialog::None => return None,
        Dialog::CloneRepository { tab, selected_url } => {
            repo::clone_repository(s, t, *tab, selected_url.as_deref())
        }
        Dialog::CreateRepository {
            init_readme,
            gitignore_idx,
            license_idx,
        } => repo::create_repository(s, t, *init_readme, *gitignore_idx, *license_idx),
        Dialog::AddLocalRepository => repo::add_local_repository(s, t),
        Dialog::PublishRepository {
            private,
            account_idx,
        } => repo::publish_repository(s, t, *private, *account_idx),
        Dialog::CreateBranch {
            from_commit,
            use_default_branch,
        } => branch::create_branch(s, t, from_commit.as_deref(), *use_default_branch),
        Dialog::RenameBranch { old_name } => branch::rename_branch(s, t, old_name),
        Dialog::DeleteBranch {
            branch_name,
            delete_remote,
            force,
        } => branch::delete_branch(s, t, branch_name, *delete_remote, *force),
        Dialog::MergeOrRebase {
            mode,
            selected_branch,
        } => branch::merge_or_rebase(s, t, *mode, selected_branch.as_deref()),
        Dialog::MergeConflicts => conflicts::merge_conflicts(s, t),
        Dialog::SwitchBranchDirty {
            target_branch,
            is_remote,
            leave_on_current,
        } => branch::switch_branch_dirty(s, t, target_branch, *is_remote, *leave_on_current),
        Dialog::SquashCommits {
            target_sha,
            source_shas,
        } => branch::squash_commits(s, t, target_sha, source_shas),
        Dialog::CherryPick {
            shas,
            target_branch,
        } => branch::cherry_pick(s, t, shas, target_branch.as_deref()),
        Dialog::CreateWorktree {
            repo_id,
            create_new_branch,
        } => branch::create_worktree(s, t, repo_id.as_ref(), *create_new_branch),
        Dialog::RenameWorktree { old_path, old_name } => {
            branch::rename_worktree(s, t, old_path, old_name)
        }
        Dialog::DeleteWorktree { path, name, force } => {
            branch::delete_worktree(s, t, path, name, *force)
        }
        Dialog::CreateTag {
            target_sha,
            push_to_remote,
        } => branch::create_tag(s, t, target_sha, *push_to_remote),
        Dialog::DiscardChanges { paths, discard_all } => {
            branch::discard_changes(s, t, paths, *discard_all)
        }
        Dialog::DiscardSelectedLines { .. }
        | Dialog::CreatePullRequest { .. }
        | Dialog::RewordCommit { .. }
        | Dialog::DropCommitConfirm { .. }
        | Dialog::Reflog
        | Dialog::FileHistory { .. }
        | Dialog::CommandLog => {
            return extras::render_extra(s, t).map(|card| dialog_scrim(t, card));
        }
        Dialog::ConfirmRemoveRepo { repo_id, name } => repo::confirm_remove_repo(t, repo_id, name),
        Dialog::ConfirmDiscardStash { index, branch } => {
            branch::confirm_discard_stash(s, t, *index, branch)
        }
        Dialog::ForcePushConfirm { branch } => branch::force_push_confirm(s, t, branch),
        Dialog::ResetConfirm {
            sha,
            short_sha,
            summary,
            mode,
        } => branch::reset_confirm(s, t, sha, short_sha, summary, *mode),
        Dialog::RepoAlias { repo_id } => repo::repo_alias(s, t, repo_id),
        Dialog::RepositorySettings {
            tab,
            draft_fork_behavior,
        } => settings::repository_settings(s, t, *tab, *draft_fork_behavior),
        Dialog::Preferences { tab } => settings::preferences(s, t, *tab),
        Dialog::PrChecks { pr_number } => pr_checks::pr_checks(s, t, *pr_number),
        Dialog::CommandPalette { selected_index } => {
            return Some(crate::command_palette::view(s, t, *selected_index));
        }
        Dialog::KeyboardShortcuts => info::keyboard_shortcuts(t),
        Dialog::About => info::about(t),
    };
    Some(dialog_scrim(t, card))
}
