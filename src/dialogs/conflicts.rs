//! Merge, rebase, cherry-pick, and revert conflict resolution dialog.

use crate::git::*;
use rune::{Color, Cursor, El, ScrollSpec, col, icon, row, text};

use super::{
    close_button, dialog_body, dialog_card, dialog_footer, dialog_subtitle, dismiss_dialog,
    hint_text,
};
use crate::icons;
use crate::state::{AppState, BgCommand, ContextMenuAction};
use crate::theme::{
    self, FONT_MONO_SM, FONT_SM, FONT_SM_NUM, FONT_SM_SEMIBOLD, FONT_UI, GitTheme, HOVER_IN,
    HOVER_OUT, RADIUS_SM,
};

fn operation_conflicts(s: &AppState) -> Vec<ConflictFile> {
    let from_op = match &s.status.operation {
        RepoOperationState::Merging { conflicts, .. }
        | RepoOperationState::Rebasing { conflicts, .. }
        | RepoOperationState::CherryPicking { conflicts, .. }
        | RepoOperationState::Reverting { conflicts, .. } => conflicts.as_slice(),
        RepoOperationState::None | RepoOperationState::Bisecting => &[],
    };
    if !from_op.is_empty() {
        return from_op.to_vec();
    }
    s.status
        .files
        .iter()
        .filter(|f| f.status == FileStatusKind::Conflicted)
        .map(|f| ConflictFile {
            path: f.path.clone(),
            conflict_markers: f.conflict_markers,
            our_status: String::new(),
            their_status: String::new(),
        })
        .collect()
}

pub(super) fn merge_conflicts(s: &AppState, t: &GitTheme) -> El {
    let conflicts = operation_conflicts(s);
    let has_local = s.selected_repo().is_some_and(|r| !r.missing);
    let can_mutate = has_local && s.progress.is_none();
    let op = s.status.operation.clone();
    let has_op = !matches!(op, RepoOperationState::None);
    let all_resolved = conflicts.is_empty();
    let has_zero_marker = conflicts.iter().any(|f| f.conflict_markers == 0);
    let subtitle = if all_resolved {
        if has_op {
            "All conflicts are resolved — ready to continue.".to_string()
        } else {
            "All conflicts are resolved.".to_string()
        }
    } else {
        format!(
            "Resolve {} conflicted file{} before continuing.",
            conflicts.len(),
            if conflicts.len() == 1 { "" } else { "s" }
        )
    };

    let mut list = col()
        .w_full()
        .max_h(260.0)
        .padding(4.0)
        .gap(2.0)
        .radius(RADIUS_SM)
        .border(1.0, t.border)
        .fill(t.box_bg)
        .scroll(ScrollSpec {
            stick_bottom: false,
        });
    if conflicts.is_empty() {
        list = list.child(
            row()
                .padding(10.0)
                .gap(8.0)
                .center_y()
                .child(icon(&icons::CHECK, 14.0).color(t.success))
                .child(
                    text("No conflicts remaining.")
                        .font(FONT_UI)
                        .color(t.text_secondary),
                ),
        );
    }
    let can_open_editor = has_local && s.selected_editor().is_some();
    for conflict in &conflicts {
        let path = conflict.path.clone();
        let is_previewed = s.conflict_preview_path.as_deref() == Some(path.as_str());
        let preview_path = path.clone();
        let editor_path = path.clone();
        let ours_path = path.clone();
        let theirs_path = path.clone();
        let both_path = path.clone();
        let resolved_path = path.clone();
        list = list.child(
            col()
                .key(format!("conflict-{path}"))
                .w_full()
                .padding(8.0)
                .gap(6.0)
                .radius(RADIUS_SM)
                .fill(if is_previewed {
                    t.box_selected_bg
                } else {
                    Color::TRANSPARENT
                })
                .child(
                    row()
                        .w_full()
                        .gap(8.0)
                        .center_y()
                        .child(icon(&icons::ALERT, 14.0).color(t.status_conflicted))
                        .child(
                            text(path.clone())
                                .font(FONT_UI)
                                .color(t.text)
                                .grow(1.0)
                                .min_w(0.0)
                                .truncate()
                                .cursor(Cursor::Pointer)
                                .hover_fill(t.box_hover_bg)
                                .hover_motion(HOVER_IN, HOVER_OUT)
                                .on_press(move |s: &mut AppState| {
                                    if s.selected_repo().is_some_and(|r| !r.missing)
                                        && let Some(repo_path) = s.active_repo_path()
                                    {
                                        s.conflict_preview_path = Some(preview_path.clone());
                                        s.conflict_preview_text.clear();
                                        s.conflict_preview_loading = s
                                            .try_send_bg(BgCommand::LoadConflictPreview {
                                                repo_path,
                                                path: preview_path.clone(),
                                            })
                                            .is_some();
                                    }
                                }),
                        )
                        .child(if conflict.conflict_markers == 0 {
                            row()
                                .gap(4.0)
                                .center_y()
                                .child(icon(&icons::ALERT, 12.0).color(t.warning))
                                .child(text("Unresolved").font(FONT_SM_SEMIBOLD).color(t.warning))
                        } else {
                            text(format!(
                                "{} marker{}",
                                conflict.conflict_markers,
                                if conflict.conflict_markers == 1 {
                                    ""
                                } else {
                                    "s"
                                }
                            ))
                            .font(FONT_SM_NUM)
                            .color(t.text_muted)
                        }),
                )
                .child(
                    row()
                        .w_full()
                        .gap(4.0)
                        .justify_end()
                        .child(theme::secondary_button(
                            t,
                            format!("conflict-open-{path}"),
                            "Open in Editor",
                            can_open_editor,
                            move |s: &mut AppState, _| {
                                if s.selected_repo().is_some_and(|r| !r.missing)
                                    && let Some(repo_path) = s.active_repo_path()
                                {
                                    s.open_path_in_editor(&repo_path.join(&editor_path));
                                }
                            },
                        ))
                        .child(theme::secondary_button(
                            t,
                            format!("conflict-ours-{path}"),
                            "Use Ours",
                            can_mutate,
                            move |s: &mut AppState, _| {
                                s.execute_context_action(ContextMenuAction::ResolveConflictWith {
                                    path: ours_path.clone(),
                                    mode: ConflictResolution::Ours,
                                });
                            },
                        ))
                        .child(theme::secondary_button(
                            t,
                            format!("conflict-theirs-{path}"),
                            "Use Theirs",
                            can_mutate,
                            move |s: &mut AppState, _| {
                                s.execute_context_action(ContextMenuAction::ResolveConflictWith {
                                    path: theirs_path.clone(),
                                    mode: ConflictResolution::Theirs,
                                });
                            },
                        ))
                        .child(theme::secondary_button(
                            t,
                            format!("conflict-both-{path}"),
                            "Use Both",
                            can_mutate && conflict.conflict_markers > 0,
                            move |s: &mut AppState, _| {
                                s.execute_context_action(ContextMenuAction::ResolveConflictWith {
                                    path: both_path.clone(),
                                    mode: ConflictResolution::Both,
                                });
                            },
                        ))
                        .child(theme::secondary_button(
                            t,
                            format!("conflict-mark-{path}"),
                            "Mark Resolved",
                            can_mutate,
                            move |s: &mut AppState, _| {
                                s.execute_context_action(ContextMenuAction::ResolveConflictWith {
                                    path: resolved_path.clone(),
                                    mode: ConflictResolution::MarkResolved,
                                });
                            },
                        )),
                ),
        );
    }

    let mut body = dialog_body()
        .child(dialog_subtitle(t, subtitle.as_str()))
        .child(list);

    if let Some(preview_path) = s.conflict_preview_path.as_deref()
        && conflicts.iter().any(|c| c.path == preview_path)
    {
        let preview_body = if s.conflict_preview_loading {
            text("Loading preview…").font(FONT_SM).color(t.text_muted)
        } else if s.conflict_preview_text.is_empty() {
            text("(empty file)").font(FONT_SM).color(t.text_muted)
        } else {
            text(s.conflict_preview_text.clone())
                .font(FONT_MONO_SM)
                .color(t.text)
                .selectable(true)
        };
        body = body.child(
            col()
                .key("conflict-preview-box")
                .w_full()
                .gap(4.0)
                .child(
                    text(format!("Preview: {preview_path}"))
                        .font(FONT_SM_SEMIBOLD)
                        .color(t.text_secondary)
                        .truncate(),
                )
                .child(
                    col()
                        .w_full()
                        .max_h(180.0)
                        .padding(8.0)
                        .radius(RADIUS_SM)
                        .fill(t.diff_bg)
                        .border(1.0, t.border)
                        .scroll(ScrollSpec {
                            stick_bottom: false,
                        })
                        .child(preview_body),
                ),
        );
    }

    if has_zero_marker {
        body = body.child(hint_text(
            t,
            "Binary or delete/modify conflicts show 0 markers and still exist until resolved \
             with Use Ours, Use Theirs, Mark Resolved, or your editor.",
        ));
    }

    let footer = if has_op {
        let continue_op = op.clone();
        let abort_op = op;
        dialog_footer(t)
            .child(theme::secondary_button(
                t,
                "conflicts-abort",
                "Abort",
                can_mutate,
                move |s: &mut AppState, _| {
                    if s.selected_repo().is_some_and(|r| !r.missing)
                        && s.progress.is_none()
                        && let Some(repo_path) = s.active_repo_path()
                        && s.try_send_bg(BgCommand::AbortOp {
                            repo_path,
                            op: abort_op.clone(),
                        })
                        .is_some()
                    {
                        s.conflict_preview_path = None;
                        s.conflict_preview_text.clear();
                        s.conflict_preview_loading = false;
                        dismiss_dialog(s);
                    }
                },
            ))
            .child(theme::primary_button(
                t,
                "conflicts-continue",
                "Continue",
                all_resolved && can_mutate,
                move |s: &mut AppState, _| {
                    if s.selected_repo().is_some_and(|r| !r.missing)
                        && s.progress.is_none()
                        && operation_conflicts(s).is_empty()
                        && let Some(repo_path) = s.active_repo_path()
                        && s.try_send_bg(BgCommand::ContinueOp {
                            repo_path,
                            op: continue_op.clone(),
                        })
                        .is_some()
                    {
                        s.conflict_preview_path = None;
                        s.conflict_preview_text.clear();
                        s.conflict_preview_loading = false;
                        dismiss_dialog(s);
                    }
                },
            ))
    } else if conflicts.is_empty() {
        dialog_footer(t).child(theme::primary_button(
            t,
            "conflicts-done",
            "Done",
            true,
            |s: &mut AppState, _| dismiss_dialog(s),
        ))
    } else {
        dialog_footer(t).child(close_button(t))
    };

    dialog_card(t, "dialog-conflicts", "Resolve conflicts", 600.0)
        .child(body)
        .child(footer)
}
