//! Branch, commit, worktree, tag, stash, discard, force-push, and reset dialogs.

use std::path::{Path, PathBuf};

use crate::git::*;
use rune::{Color, Cursor, El, ScrollSpec, col, el, icon, row, text};

use super::{
    cancel_button, checkbox_row, commit_label, dialog_body, dialog_card, dialog_footer,
    dialog_subtitle, dismiss_dialog, form_field, hint_text, path_field, radio_row, search_box,
};
use crate::icons;
use crate::state::{AppState, BgCommand, Dialog, MergeDialogMode};
use crate::theme::{
    self, FONT_MONO_SM, FONT_SM, FONT_SM_NUM, FONT_SM_SEMIBOLD, FONT_UI, FONT_UI_MEDIUM,
    FONT_UI_SEMIBOLD, GitTheme, HOVER_IN, HOVER_OUT, RADIUS, RADIUS_SM,
};

fn can_mutate_repo(s: &AppState) -> bool {
    s.selected_repo().is_some_and(|r| !r.missing) && s.progress.is_none()
}

fn default_remote_name(s: &AppState) -> Option<String> {
    if !s.remotes.is_empty() {
        return s
            .remotes
            .iter()
            .find(|r| r.name == "origin")
            .or_else(|| s.remotes.first())
            .map(|r| r.name.clone());
    }
    s.selected_repo()
        .is_some_and(|r| r.remote_url.is_some())
        .then(|| "origin".to_string())
}

fn upstream_remote_name(s: &AppState, branch: &str) -> Option<String> {
    let upstream = s
        .branches
        .iter()
        .find(|b| b.kind == BranchKind::Local && b.name == branch)
        .and_then(|b| b.upstream.as_deref())
        .or_else(|| {
            (s.current_branch_name() == branch)
                .then_some(s.status.upstream.as_deref())
                .flatten()
        })?;
    if let Some(remote) = s
        .remotes
        .iter()
        .filter(|r| {
            !r.name.is_empty()
                && upstream
                    .strip_prefix(r.name.as_str())
                    .is_some_and(|rest| rest.starts_with('/'))
        })
        .max_by_key(|r| r.name.len())
    {
        return Some(remote.name.clone());
    }
    if s.branches
        .iter()
        .any(|b| b.kind == BranchKind::Remote && b.name == upstream)
    {
        return upstream
            .split_once('/')
            .map(|(remote, _)| remote)
            .filter(|remote| !remote.is_empty())
            .map(str::to_string);
    }
    None
}

pub(super) fn create_branch(
    s: &AppState,
    t: &GitTheme,
    from_commit: Option<&str>,
    use_default_branch: bool,
) -> El {
    let default_branch = s
        .selected_repo()
        .map(|r| r.default_branch.clone())
        .unwrap_or_else(|| s.store.prefs.default_branch_name.clone());
    let current = s.current_branch_name().to_string();
    let raw = s.modal_field_1.text.trim();
    let preview = branch_ops::sanitize_branch_name(&s.modal_field_1.text);
    let validation_error = if raw.is_empty() {
        None
    } else if preview.is_empty() {
        Some("Branch name cannot be empty.".to_string())
    } else if let Err(err) = git_exec::validate_ref_name(&preview) {
        Some(err.to_string())
    } else if s
        .branches
        .iter()
        .any(|b| b.kind == BranchKind::Local && b.name == preview)
    {
        Some(format!("A branch named '{preview}' already exists."))
    } else {
        None
    };

    let start_point = from_commit.map(str::to_string).or_else(|| {
        let branch = if use_default_branch {
            &default_branch
        } else {
            &current
        };
        let exists = s
            .branches
            .iter()
            .any(|b| b.kind == BranchKind::Local && &b.name == branch);
        (!s.status.is_unborn && exists && (use_default_branch || !s.status.is_detached))
            .then(|| branch.clone())
    });
    let submit_start_point = start_point.clone();
    let enabled = can_mutate_repo(s) && !preview.is_empty() && validation_error.is_none();

    let mut body = dialog_body().child(form_field(
        t,
        "Name",
        theme::submit_input(
            t,
            "create-branch-name",
            &s.modal_field_1,
            "branch-name",
            |s: &mut AppState| &mut s.modal_field_1,
            move |s: &mut AppState| {
                if !can_mutate_repo(s) {
                    return;
                }
                let name = branch_ops::sanitize_branch_name(&s.modal_field_1.text);
                if name.is_empty()
                    || git_exec::validate_ref_name(&name).is_err()
                    || s.branches
                        .iter()
                        .any(|b| b.kind == BranchKind::Local && b.name == name)
                {
                    return;
                }
                let Some(repo_path) = s.active_repo_path() else {
                    return;
                };
                s.send_bg(BgCommand::CreateBranch {
                    repo_path,
                    name,
                    start_point: submit_start_point.clone(),
                });
                s.dialog = Dialog::None;
            },
        ),
    ));
    if !raw.is_empty() {
        if let Some(err) = &validation_error {
            body = body.child(text(err.clone()).font(FONT_SM).color(t.danger).wrap());
        } else {
            body = body.child(
                text(preview.clone())
                    .font(FONT_MONO_SM)
                    .color(t.text_secondary),
            );
        }
    }
    body = body.child(text("Branch from").font(FONT_UI_SEMIBOLD).color(t.text));
    if let Some(sha) = from_commit {
        body = body.child(
            row()
                .w_full()
                .padding(8.0)
                .gap(8.0)
                .center_y()
                .radius(RADIUS_SM)
                .fill(t.box_alt_bg)
                .child(icon(&icons::GIT_COMMIT, 14.0).color(t.text_secondary))
                .child(
                    text(commit_label(s, sha))
                        .font(FONT_UI)
                        .color(t.text)
                        .truncate(),
                ),
        );
    } else {
        body = body
            .child(radio_row(
                t,
                "create-branch-default",
                format!("{default_branch} (default)"),
                None,
                use_default_branch,
                |s: &mut AppState| {
                    s.dialog = Dialog::CreateBranch {
                        from_commit: None,
                        use_default_branch: true,
                    };
                },
            ))
            .child(radio_row(
                t,
                "create-branch-current",
                format!("{current} (current)"),
                None,
                !use_default_branch,
                |s: &mut AppState| {
                    s.dialog = Dialog::CreateBranch {
                        from_commit: None,
                        use_default_branch: false,
                    };
                },
            ));
    }

    dialog_card(t, "dialog-create-branch", "Create a branch", 500.0)
        .child(body)
        .child(
            dialog_footer(t)
                .child(cancel_button(t))
                .child(theme::primary_button(
                    t,
                    "create-branch-confirm",
                    "Create Branch",
                    enabled,
                    move |s: &mut AppState, _| {
                        if !can_mutate_repo(s) {
                            return;
                        }
                        let name = branch_ops::sanitize_branch_name(&s.modal_field_1.text);
                        if name.is_empty()
                            || git_exec::validate_ref_name(&name).is_err()
                            || s.branches
                                .iter()
                                .any(|b| b.kind == BranchKind::Local && b.name == name)
                        {
                            return;
                        }
                        let Some(repo_path) = s.active_repo_path() else {
                            return;
                        };
                        s.send_bg(BgCommand::CreateBranch {
                            repo_path,
                            name,
                            start_point: start_point.clone(),
                        });
                        s.dialog = Dialog::None;
                    },
                )),
        )
}

pub(super) fn rename_branch(s: &AppState, t: &GitTheme, old_name: &str) -> El {
    let raw = s.modal_field_1.text.trim();
    let preview = branch_ops::sanitize_branch_name(&s.modal_field_1.text);
    let validation_error = if raw.is_empty() || preview == old_name {
        None
    } else if preview.is_empty() {
        Some("Branch name cannot be empty.".to_string())
    } else if let Err(err) = git_exec::validate_ref_name(&preview) {
        Some(err.to_string())
    } else if s
        .branches
        .iter()
        .any(|b| b.kind == BranchKind::Local && b.name == preview)
    {
        Some(format!("A branch named '{preview}' already exists."))
    } else {
        None
    };
    let can_rename = can_mutate_repo(s)
        && !preview.is_empty()
        && preview != old_name
        && validation_error.is_none();
    let old = old_name.to_string();
    let submit_old = old.clone();
    let mut body = dialog_body()
        .child(dialog_subtitle(
            t,
            "Rename this branch in your local repository.",
        ))
        .child(form_field(
            t,
            "Name",
            theme::submit_input(
                t,
                "rename-branch-name",
                &s.modal_field_1,
                old_name,
                |s: &mut AppState| &mut s.modal_field_1,
                move |s: &mut AppState| {
                    if !can_mutate_repo(s) {
                        return;
                    }
                    let new_name = branch_ops::sanitize_branch_name(&s.modal_field_1.text);
                    if new_name.is_empty()
                        || new_name == submit_old
                        || git_exec::validate_ref_name(&new_name).is_err()
                        || s.branches
                            .iter()
                            .any(|b| b.kind == BranchKind::Local && b.name == new_name)
                    {
                        return;
                    }
                    if let Some(repo_path) = s.active_repo_path() {
                        s.send_bg(BgCommand::RenameBranch {
                            repo_path,
                            old_name: submit_old.clone(),
                            new_name,
                        });
                    }
                    s.dialog = Dialog::None;
                },
            ),
        ));
    if !raw.is_empty() && preview != old_name {
        if let Some(err) = &validation_error {
            body = body.child(text(err.clone()).font(FONT_SM).color(t.danger).wrap());
        } else {
            body = body.child(
                text(preview.clone())
                    .font(FONT_MONO_SM)
                    .color(t.text_secondary),
            );
        }
    }

    dialog_card(t, "dialog-rename-branch", "Rename branch", 500.0)
        .child(body)
        .child(
            dialog_footer(t)
                .child(cancel_button(t))
                .child(theme::primary_button(
                    t,
                    "rename-branch-confirm",
                    "Rename Branch",
                    can_rename,
                    move |s: &mut AppState, _| {
                        if !can_mutate_repo(s) {
                            return;
                        }
                        let new_name = branch_ops::sanitize_branch_name(&s.modal_field_1.text);
                        if new_name.is_empty()
                            || new_name == old
                            || git_exec::validate_ref_name(&new_name).is_err()
                            || s.branches
                                .iter()
                                .any(|b| b.kind == BranchKind::Local && b.name == new_name)
                        {
                            return;
                        }
                        if let Some(repo_path) = s.active_repo_path() {
                            s.send_bg(BgCommand::RenameBranch {
                                repo_path,
                                old_name: old.clone(),
                                new_name,
                            });
                        }
                        s.dialog = Dialog::None;
                    },
                )),
        )
}

pub(super) fn delete_branch(
    s: &AppState,
    t: &GitTheme,
    branch_name: &str,
    delete_remote: bool,
    force: bool,
) -> El {
    let subtitle = format!("The branch {branch_name} will be deleted.");
    let remote_name = upstream_remote_name(s, branch_name);
    let can_delete_remote = remote_name.is_some();
    let effective_delete_remote = delete_remote && can_delete_remote;
    let force_toggle = move |s: &mut AppState| {
        if let Dialog::DeleteBranch {
            branch_name,
            delete_remote,
            force,
        } = s.dialog.clone()
        {
            s.dialog = Dialog::DeleteBranch {
                branch_name,
                delete_remote,
                force: !force,
            };
        }
    };
    let mut body = dialog_body().child(dialog_subtitle(t, subtitle.as_str()));
    if let Some(remote) = &remote_name {
        let remote_toggle = move |s: &mut AppState| {
            if let Dialog::DeleteBranch {
                branch_name,
                delete_remote,
                force,
            } = s.dialog.clone()
            {
                s.dialog = Dialog::DeleteBranch {
                    branch_name,
                    delete_remote: !delete_remote,
                    force,
                };
            }
        };
        body = body.child(checkbox_row(
            t,
            "delete-branch-remote",
            format!("Delete this branch from {remote} as well"),
            effective_delete_remote,
            remote_toggle,
        ));
    }
    body = body.child(checkbox_row(
        t,
        "delete-branch-force",
        "Force delete (even if unmerged commits would be lost)",
        force,
        force_toggle,
    ));
    if force {
        body = body.child(
            text("Unmerged commits on this branch may become unreachable.")
                .font(FONT_SM)
                .color(t.danger)
                .wrap(),
        );
    }
    let branch = branch_name.to_string();

    dialog_card(t, "dialog-delete-branch", "Delete branch", 500.0)
        .child(body)
        .child(
            dialog_footer(t)
                .child(cancel_button(t))
                .child(theme::danger_button(
                    t,
                    "delete-branch-confirm",
                    "Delete Branch",
                    can_mutate_repo(s),
                    move |s: &mut AppState, _| {
                        if !can_mutate_repo(s) {
                            return;
                        }
                        if let Some(repo_path) = s.active_repo_path() {
                            s.send_bg(BgCommand::DeleteBranch {
                                repo_path,
                                name: branch.clone(),
                                force,
                                delete_remote: effective_delete_remote,
                            });
                        }
                        s.dialog = Dialog::None;
                    },
                )),
        )
}

pub(super) fn merge_or_rebase(
    s: &AppState,
    t: &GitTheme,
    mode: MergeDialogMode,
    selected_branch: Option<&str>,
) -> El {
    let current = s.current_branch_name().to_string();
    let subtitle = match mode {
        MergeDialogMode::Merge => format!("Merge a branch into {current}."),
        MergeDialogMode::SquashAndMerge => {
            format!("Squash a branch's commits into a single commit on {current}.")
        }
        MergeDialogMode::Rebase => format!("Rebase {current} onto another branch."),
    };
    let title = match mode {
        MergeDialogMode::Merge => format!("Merge into {current}"),
        MergeDialogMode::SquashAndMerge => format!("Squash and merge into {current}"),
        MergeDialogMode::Rebase => format!("Rebase {current}"),
    };
    let mode_tab = |target: MergeDialogMode, label: &str| -> El {
        let active = mode == target;
        let selected = selected_branch.map(str::to_string);
        let key = match target {
            MergeDialogMode::Merge => "merge-mode-merge",
            MergeDialogMode::SquashAndMerge => "merge-mode-squash",
            MergeDialogMode::Rebase => "merge-mode-rebase",
        };
        row()
            .key(key)
            .h(26.0)
            .px(10.0)
            .center()
            .radius(RADIUS_SM)
            .fill(if active {
                t.box_selected_bg
            } else {
                Color::TRANSPARENT
            })
            .hover_fill(if active {
                t.box_selected_bg
            } else {
                t.box_hover_bg
            })
            .hover_motion(HOVER_IN, HOVER_OUT)
            .cursor(Cursor::Pointer)
            .on_press(move |s: &mut AppState| {
                s.merge_preview = None;
                s.dialog = Dialog::MergeOrRebase {
                    mode: target,
                    selected_branch: selected.clone(),
                };
                if can_mutate_repo(s)
                    && !s.status.is_unborn
                    && let (Some(branch), Some(repo_path)) =
                        (selected.clone(), s.active_repo_path())
                {
                    match target {
                        MergeDialogMode::Rebase => s.send_bg(BgCommand::PreviewRebase {
                            repo_path,
                            base_branch: branch,
                        }),
                        MergeDialogMode::Merge | MergeDialogMode::SquashAndMerge => {
                            s.send_bg(BgCommand::PreviewMerge {
                                repo_path,
                                source_branch: branch,
                            })
                        }
                    }
                }
            })
            .child(
                text(label)
                    .font(if active {
                        FONT_UI_SEMIBOLD
                    } else {
                        FONT_UI_MEDIUM
                    })
                    .color(t.text),
            )
    };

    let filter = s.merge_filter.text.trim().to_lowercase();
    let mut list = col()
        .w_full()
        .h(200.0)
        .padding(4.0)
        .gap(1.0)
        .radius(RADIUS_SM)
        .border(1.0, t.border)
        .fill(t.box_bg)
        .scroll(ScrollSpec {
            stick_bottom: false,
        });
    let mut branches: Vec<&Branch> = s
        .branches
        .iter()
        .filter(|b| b.name != current && b.name != "HEAD" && !b.name.ends_with("/HEAD"))
        .filter(|b| filter.is_empty() || b.name.to_lowercase().contains(&filter))
        .collect();
    branches.sort_by_key(|b| b.kind == BranchKind::Remote);
    if branches.is_empty() {
        let empty = if filter.is_empty() {
            "No other branches."
        } else {
            "No branches match your filter."
        };
        list = list.child(text(empty).font(FONT_UI).color(t.text_muted).padding(8.0));
    }
    for branch in branches {
        let name = branch.name.clone();
        let label = name.clone();
        let is_remote = branch.kind == BranchKind::Remote;
        let on = selected_branch == Some(name.as_str());
        let mut item = row()
            .key(format!(
                "merge-branch-{}-{name}",
                if is_remote { "remote" } else { "local" }
            ))
            .w_full()
            .h(30.0)
            .px(8.0)
            .gap(8.0)
            .center_y()
            .radius(RADIUS_SM)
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
            .hover_motion(HOVER_IN, HOVER_OUT)
            .cursor(Cursor::Pointer)
            .on_press(move |s: &mut AppState| {
                s.merge_preview = None;
                s.dialog = Dialog::MergeOrRebase {
                    mode,
                    selected_branch: Some(name.clone()),
                };
                if can_mutate_repo(s)
                    && !s.status.is_unborn
                    && let Some(repo_path) = s.active_repo_path()
                {
                    match mode {
                        MergeDialogMode::Rebase => s.send_bg(BgCommand::PreviewRebase {
                            repo_path,
                            base_branch: name.clone(),
                        }),
                        MergeDialogMode::Merge | MergeDialogMode::SquashAndMerge => {
                            s.send_bg(BgCommand::PreviewMerge {
                                repo_path,
                                source_branch: name.clone(),
                            })
                        }
                    }
                }
            })
            .child(if on {
                icon(&icons::CHECK, 12.0).color(t.accent)
            } else {
                el().w(12.0).h(12.0)
            })
            .child(
                text(label)
                    .font(FONT_UI)
                    .color(t.text)
                    .grow(1.0)
                    .min_w(0.0)
                    .truncate(),
            );
        if is_remote {
            item = item.child(
                row()
                    .h(16.0)
                    .px(5.0)
                    .center()
                    .radius(4.0)
                    .fill(t.box_alt_bg)
                    .child(text("remote").font(FONT_SM_SEMIBOLD).color(t.text_muted)),
            );
        }
        list = list.child(item);
    }

    let mut body = dialog_body()
        .child(dialog_subtitle(t, subtitle.as_str()))
        .child(
            row()
                .w_fit()
                .padding(2.0)
                .gap(2.0)
                .radius(RADIUS_SM)
                .fill(t.box_alt_bg)
                .child(mode_tab(MergeDialogMode::Merge, "Merge"))
                .child(mode_tab(MergeDialogMode::SquashAndMerge, "Squash"))
                .child(mode_tab(MergeDialogMode::Rebase, "Rebase")),
        )
        .child(search_box(
            t,
            "merge-filter",
            &s.merge_filter,
            "Filter branches",
            |s: &mut AppState| &mut s.merge_filter,
        ))
        .child(list);

    if let (Some(preview), Some(selected)) = (&s.merge_preview, selected_branch)
        && preview.source_branch == selected
    {
        let conflicts = preview.conflicting_files.len();
        let (bg, border, accent, glyph, message) = if conflicts == 0 {
            let count = preview.commits_to_merge;
            let plural = if count == 1 { "" } else { "s" };
            (
                t.success_bg,
                t.success_border,
                t.success,
                &icons::CHECK,
                if preview.is_already_up_to_date {
                    "Already up to date.".to_string()
                } else {
                    match mode {
                        MergeDialogMode::Rebase => format!(
                            "{count} commit{plural} to replay onto {}. No conflicts.",
                            preview.source_branch
                        ),
                        MergeDialogMode::Merge => {
                            format!("{count} commit{plural} to merge. No conflicts.")
                        }
                        MergeDialogMode::SquashAndMerge => {
                            format!("{count} commit{plural} to squash and merge. No conflicts.")
                        }
                    }
                },
            )
        } else {
            (
                t.danger_bg,
                t.danger_border,
                t.danger,
                &icons::ALERT,
                format!(
                    "{} conflict{} with {}.",
                    conflicts,
                    if conflicts == 1 { "" } else { "s" },
                    preview.target_branch
                ),
            )
        };
        let mut banner = col()
            .w_full()
            .padding(10.0)
            .gap(3.0)
            .radius(RADIUS_SM)
            .fill(bg)
            .border(1.0, border)
            .child(
                row()
                    .gap(7.0)
                    .center_y()
                    .child(icon(glyph, 14.0).color(accent))
                    .child(text(message).font(FONT_UI_MEDIUM).color(t.text).wrap()),
            );
        for path in preview.conflicting_files.iter().take(3) {
            banner = banner.child(
                text(path)
                    .font(FONT_MONO_SM)
                    .color(t.text_secondary)
                    .truncate(),
            );
        }
        if conflicts > 3 {
            banner = banner.child(
                text(format!("{} more", conflicts - 3))
                    .font(FONT_SM_NUM)
                    .color(t.text_muted),
            );
        }
        body = body.child(banner);
    }

    let label = match mode {
        MergeDialogMode::Merge => "Merge",
        MergeDialogMode::SquashAndMerge => "Squash and Merge",
        MergeDialogMode::Rebase => "Rebase",
    };
    let selected = selected_branch.map(str::to_string);

    dialog_card(t, "dialog-merge", &title, 520.0)
        .child(body)
        .child(
            dialog_footer(t)
                .child(cancel_button(t))
                .child(theme::primary_button(
                    t,
                    "merge-confirm",
                    label,
                    can_mutate_repo(s) && !s.status.is_unborn && selected.is_some(),
                    move |s: &mut AppState, _| {
                        if !can_mutate_repo(s) || s.status.is_unborn {
                            return;
                        }
                        let Some(branch) = selected.clone() else {
                            return;
                        };
                        let Some(repo_path) = s.active_repo_path() else {
                            return;
                        };
                        match mode {
                            MergeDialogMode::Rebase => s.send_bg(BgCommand::RebaseBranch {
                                repo_path,
                                base_branch: branch,
                            }),
                            _ => s.send_bg(BgCommand::MergeBranch {
                                repo_path,
                                source_branch: branch,
                                squash: mode == MergeDialogMode::SquashAndMerge,
                            }),
                        }
                        s.dialog = Dialog::None;
                        s.merge_preview = None;
                    },
                )),
        )
}

pub(super) fn switch_branch_dirty(
    s: &AppState,
    t: &GitTheme,
    target_branch: &str,
    is_remote: bool,
    leave_on_current: bool,
) -> El {
    let current = s.current_branch_name().to_string();
    let target = target_branch.to_string();
    let is_unborn = s.status.is_unborn;
    let effective_leave = leave_on_current && !is_unborn;
    let subtitle = format!("You have changes on {current}. What would you like to do with them?");
    let leave_target = target.clone();
    let bring_target = target.clone();
    let mut body = dialog_body().child(dialog_subtitle(t, subtitle.as_str()));
    if is_unborn {
        body = body.child(hint_text(
            t,
            "Changes cannot be stashed before the first commit, so they will be brought with you.",
        ));
    } else {
        body = body.child(radio_row(
            t,
            "switch-leave",
            format!("Leave my changes on {current}"),
            Some(format!("Your changes will stay on {current}.")),
            effective_leave,
            move |s: &mut AppState| {
                s.dialog = Dialog::SwitchBranchDirty {
                    target_branch: leave_target.clone(),
                    is_remote,
                    leave_on_current: true,
                };
            },
        ));
    }
    let body = body.child(radio_row(
        t,
        "switch-bring",
        format!("Bring my changes to {target}"),
        Some(format!("Your changes will be moved to {target}.")),
        !effective_leave,
        move |s: &mut AppState| {
            s.dialog = Dialog::SwitchBranchDirty {
                target_branch: bring_target.clone(),
                is_remote,
                leave_on_current: false,
            };
        },
    ));

    dialog_card(t, "dialog-switch-branch", "Switch branch", 500.0)
        .child(body)
        .child(
            dialog_footer(t)
                .child(cancel_button(t))
                .child(theme::primary_button(
                    t,
                    "switch-branch-confirm",
                    "Switch Branch",
                    can_mutate_repo(s),
                    move |s: &mut AppState, _| {
                        if !can_mutate_repo(s) {
                            return;
                        }
                        if let Some(repo_path) = s.active_repo_path() {
                            s.send_bg(BgCommand::SwitchBranch {
                                repo_path,
                                name: target.clone(),
                                is_remote,
                                stash_first: leave_on_current && !s.status.is_unborn,
                            });
                        }
                        s.dialog = Dialog::None;
                    },
                )),
        )
}

pub(super) fn squash_commits(
    s: &AppState,
    t: &GitTheme,
    target_sha: &str,
    source_shas: &[String],
) -> El {
    let total = source_shas.len() + 1;
    let subtitle = format!("Squash {total} commits into a single commit.");
    let mut list = col()
        .w_full()
        .max_h(180.0)
        .gap(2.0)
        .padding(8.0)
        .radius(RADIUS_SM)
        .fill(t.box_alt_bg)
        .scroll(ScrollSpec {
            stick_bottom: false,
        });
    for sha in std::iter::once(target_sha.to_string()).chain(source_shas.iter().cloned()) {
        list = list.child(
            row()
                .key(format!("squash-{sha}"))
                .w_full()
                .h(22.0)
                .gap(8.0)
                .center_y()
                .child(icon(&icons::GIT_COMMIT, 12.0).color(t.text_secondary))
                .child(
                    text(commit_label(s, &sha))
                        .font(FONT_UI)
                        .color(t.text)
                        .grow(1.0)
                        .min_w(0.0)
                        .truncate(),
                ),
        );
    }
    let summary = s.modal_field_1.text.trim();
    let can_squash = can_mutate_repo(s) && !summary.is_empty() && !source_shas.is_empty();
    let target = target_sha.to_string();
    let sources = source_shas.to_vec();

    let body = dialog_body()
        .child(dialog_subtitle(t, subtitle.as_str()))
        .child(list)
        .child(form_field(
            t,
            "Summary",
            theme::input_box(
                t,
                "squash-summary",
                &s.modal_field_1,
                "Summary",
                |s: &mut AppState| &mut s.modal_field_1,
            ),
        ))
        .child(form_field(
            t,
            "Description",
            theme::textarea_box(
                t,
                "squash-description",
                &s.modal_textarea,
                "Description (optional)",
                64.0,
                |s: &mut AppState| &mut s.modal_textarea,
            ),
        ));

    dialog_card(t, "dialog-squash", "Squash commits", 500.0)
        .child(body)
        .child(
            dialog_footer(t)
                .child(cancel_button(t))
                .child(theme::primary_button(
                    t,
                    "squash-confirm",
                    "Squash Commits",
                    can_squash,
                    move |s: &mut AppState, _| {
                        if !can_mutate_repo(s) {
                            return;
                        }
                        let summary = s.modal_field_1.text.trim().to_string();
                        if summary.is_empty() || sources.is_empty() {
                            return;
                        }
                        let Some(repo_path) = s.active_repo_path() else {
                            return;
                        };
                        s.send_bg(BgCommand::SquashCommits {
                            repo_path,
                            target_sha: target.clone(),
                            source_shas: sources.clone(),
                            summary,
                            description: s.modal_textarea.text.trim().to_string(),
                        });
                        s.dialog = Dialog::None;
                    },
                )),
        )
}

pub(super) fn cherry_pick(
    s: &AppState,
    t: &GitTheme,
    shas: &[String],
    target_branch: Option<&str>,
) -> El {
    let selected = target_branch
        .map(str::to_string)
        .or_else(|| s.status.current_branch.clone())
        .unwrap_or_default();
    let can_pick = can_mutate_repo(s)
        && !shas.is_empty()
        && s.branches
            .iter()
            .any(|b| b.kind == BranchKind::Local && b.name == selected);
    let mut commits = col()
        .w_full()
        .max_h(150.0)
        .gap(2.0)
        .padding(8.0)
        .radius(RADIUS_SM)
        .fill(t.box_alt_bg)
        .scroll(ScrollSpec {
            stick_bottom: false,
        });
    for sha in shas {
        commits = commits.child(
            row()
                .key(format!("cherry-{sha}"))
                .w_full()
                .h(22.0)
                .gap(8.0)
                .center_y()
                .child(icon(&icons::GIT_COMMIT, 12.0).color(t.text_secondary))
                .child(
                    text(commit_label(s, sha))
                        .font(FONT_UI)
                        .color(t.text)
                        .grow(1.0)
                        .min_w(0.0)
                        .truncate(),
                ),
        );
    }

    let mut branches = col()
        .w_full()
        .max_h(160.0)
        .padding(4.0)
        .gap(1.0)
        .radius(RADIUS_SM)
        .border(1.0, t.border)
        .fill(t.box_bg)
        .scroll(ScrollSpec {
            stick_bottom: false,
        });
    for branch in s.branches.iter().filter(|b| b.kind == BranchKind::Local) {
        let name = branch.name.clone();
        let label = name.clone();
        let on = name == selected;
        let branch_shas = shas.to_vec();
        branches = branches.child(
            row()
                .key(format!("cherry-target-{name}"))
                .w_full()
                .h(28.0)
                .px(8.0)
                .gap(8.0)
                .center_y()
                .radius(RADIUS_SM)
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
                .hover_motion(HOVER_IN, HOVER_OUT)
                .cursor(Cursor::Pointer)
                .on_press(move |s: &mut AppState| {
                    s.dialog = Dialog::CherryPick {
                        shas: branch_shas.clone(),
                        target_branch: Some(name.clone()),
                    };
                })
                .child(if on {
                    icon(&icons::CHECK, 12.0).color(t.accent)
                } else {
                    el().w(12.0).h(12.0)
                })
                .child(
                    text(label)
                        .font(FONT_UI)
                        .color(t.text)
                        .grow(1.0)
                        .min_w(0.0)
                        .truncate(),
                ),
        );
    }

    let title = if shas.len() == 1 {
        "Cherry-pick commit".to_string()
    } else {
        format!("Cherry-pick {} commits", shas.len())
    };
    let body = dialog_body()
        .child(dialog_subtitle(
            t,
            "Choose the branch to cherry-pick these changes onto.",
        ))
        .child(commits)
        .child(text("Target branch").font(FONT_UI_SEMIBOLD).color(t.text))
        .child(branches);
    let target = selected.clone();
    let pick_shas = shas.to_vec();

    dialog_card(t, "dialog-cherry-pick", &title, 520.0)
        .child(body)
        .child(
            dialog_footer(t)
                .child(cancel_button(t))
                .child(theme::primary_button(
                    t,
                    "cherry-confirm",
                    "Cherry-Pick",
                    can_pick,
                    move |s: &mut AppState, _| {
                        if !can_pick || !can_mutate_repo(s) {
                            return;
                        }
                        let Some(repo_path) = s.active_repo_path() else {
                            return;
                        };
                        s.send_bg(BgCommand::CherryPick {
                            repo_path,
                            target_branch: target.clone(),
                            shas: pick_shas.clone(),
                        });
                        s.dialog = Dialog::None;
                    },
                )),
        )
}

pub(super) fn create_worktree(
    s: &AppState,
    t: &GitTheme,
    repo_id: Option<&RepoId>,
    create_new_branch: bool,
) -> El {
    let repo = repo_id
        .and_then(|id| s.store.repositories.iter().find(|r| &r.id == id))
        .or_else(|| s.selected_repo());
    let target_repo_ready = repo.is_some_and(|r| !r.missing) && s.progress.is_none();
    let repo_id_owned = repo_id.cloned();
    let repo_name = repo.map(|r| r.name.clone()).unwrap_or_default();
    let repo_path = repo.map(|r| r.path.clone());
    let selected_repo = match repo_id {
        Some(id) => s.store.selected_repo_id.as_ref() == Some(id),
        None => true,
    };
    let current = s.current_branch_name().to_string();
    let new_toggle = move |s: &mut AppState| {
        if let Dialog::CreateWorktree {
            repo_id,
            create_new_branch,
        } = s.dialog.clone()
        {
            s.modal_field_2.clear();
            s.dialog = Dialog::CreateWorktree {
                repo_id,
                create_new_branch: !create_new_branch,
            };
        }
    };

    let branch_name = if create_new_branch {
        s.modal_field_1.text.trim().to_string()
    } else {
        s.modal_field_2.text.trim().to_string()
    };
    let branch_error = if branch_name.is_empty() {
        None
    } else if let Err(err) = git_exec::validate_ref_name(&branch_name) {
        Some(err.to_string())
    } else if create_new_branch
        && selected_repo
        && s.branches
            .iter()
            .any(|b| b.kind == BranchKind::Local && b.name == branch_name)
    {
        Some(format!("A branch named '{branch_name}' already exists."))
    } else {
        None
    };
    let start_point_text = s.modal_field_2.text.trim();
    let start_point_error = if !create_new_branch || start_point_text.is_empty() {
        None
    } else {
        git_exec::validate_ref_name(start_point_text)
            .err()
            .map(|err| err.to_string())
    };
    let can_create = target_repo_ready
        && !branch_name.is_empty()
        && branch_error.is_none()
        && start_point_error.is_none();
    let folder = branch_ops::sanitize_branch_name(&branch_name).replace('/', "-");
    let path_placeholder = repo_path
        .as_ref()
        .and_then(|p| {
            p.parent()
                .map(|parent| parent.join(format!("{repo_name}-{folder}")))
        })
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_default();
    let picker_start = repo_path
        .as_ref()
        .and_then(|p| p.parent())
        .map(Path::to_path_buf)
        .or_else(|| repo_path.clone())
        .unwrap_or_else(|| s.store.prefs.clone_base_dir.clone());

    let mut body = dialog_body()
        .child(dialog_subtitle(
            t,
            "Check out a branch in a separate directory.",
        ))
        .child(checkbox_row(
            t,
            "worktree-new-branch",
            "Create a new branch",
            create_new_branch,
            new_toggle,
        ));
    if create_new_branch {
        body = body.child(form_field(
            t,
            "Branch name",
            theme::input_box(
                t,
                "worktree-new-branch-name",
                &s.modal_field_1,
                "branch-name",
                |s: &mut AppState| &mut s.modal_field_1,
            ),
        ));
        if let Some(err) = &branch_error {
            body = body.child(text(err.clone()).font(FONT_SM).color(t.danger).wrap());
        }
        body = body.child(form_field(
            t,
            "Start point",
            theme::input_box(
                t,
                "worktree-start",
                &s.modal_field_2,
                if selected_repo { current.as_str() } else { "" },
                |s: &mut AppState| &mut s.modal_field_2,
            ),
        ));
        if let Some(err) = &start_point_error {
            body = body.child(text(err.clone()).font(FONT_SM).color(t.danger).wrap());
        }
    } else {
        body = body.child(form_field(
            t,
            "Branch",
            theme::input_box(
                t,
                "worktree-existing-branch",
                &s.modal_field_2,
                "branch",
                |s: &mut AppState| &mut s.modal_field_2,
            ),
        ));
        if let Some(err) = &branch_error {
            body = body.child(text(err.clone()).font(FONT_SM).color(t.danger).wrap());
        }
    }
    body = body.child(path_field(
        t,
        "Folder name or path",
        "worktree-path",
        &s.modal_field_3,
        path_placeholder,
        picker_start,
        |s: &mut AppState| &mut s.modal_field_3,
    ));

    dialog_card(t, "dialog-create-worktree", "Create worktree", 520.0)
        .child(body)
        .child(
            dialog_footer(t)
                .child(cancel_button(t))
                .child(theme::primary_button(
                    t,
                    "worktree-confirm",
                    "Create Worktree",
                    can_create,
                    move |s: &mut AppState, _| {
                        let Some(target_repo) = repo_id_owned
                            .as_ref()
                            .and_then(|id| s.store.repositories.iter().find(|r| &r.id == id))
                            .or_else(|| s.selected_repo())
                        else {
                            return;
                        };
                        if target_repo.missing || s.progress.is_some() {
                            return;
                        }
                        let repo_path = target_repo.path.clone();
                        let branch = if create_new_branch {
                            s.modal_field_1.text.trim().to_string()
                        } else {
                            s.modal_field_2.text.trim().to_string()
                        };
                        if branch.is_empty() || git_exec::validate_ref_name(&branch).is_err() {
                            return;
                        }
                        let is_selected = match &repo_id_owned {
                            Some(id) => s.store.selected_repo_id.as_ref() == Some(id),
                            None => true,
                        };
                        if create_new_branch
                            && is_selected
                            && s.branches
                                .iter()
                                .any(|b| b.kind == BranchKind::Local && b.name == branch)
                        {
                            return;
                        }
                        let typed_start = s.modal_field_2.text.trim().to_string();
                        if create_new_branch
                            && !typed_start.is_empty()
                            && git_exec::validate_ref_name(&typed_start).is_err()
                        {
                            return;
                        }
                        let parent = repo_path
                            .parent()
                            .map(|p| p.to_path_buf())
                            .unwrap_or_else(|| repo_path.clone());
                        let explicit = s.modal_field_3.text.trim();
                        let target_path = if explicit.is_empty() {
                            let derived =
                                branch_ops::sanitize_branch_name(&branch).replace('/', "-");
                            parent.join(format!("{repo_name}-{derived}"))
                        } else {
                            let candidate = PathBuf::from(explicit);
                            if candidate.is_absolute() {
                                candidate
                            } else {
                                parent.join(candidate)
                            }
                        };
                        let start_point = if create_new_branch {
                            if !typed_start.is_empty() {
                                Some(typed_start)
                            } else if is_selected {
                                s.status.current_branch.clone()
                            } else {
                                None
                            }
                        } else {
                            None
                        };
                        s.send_bg(BgCommand::CreateWorktree {
                            repo_path,
                            target_path,
                            branch_name: branch,
                            create_new_branch,
                            start_point,
                        });
                        s.dialog = Dialog::None;
                    },
                )),
        )
}

pub(super) fn rename_worktree(s: &AppState, t: &GitTheme, old_path: &Path, old_name: &str) -> El {
    let worktree = s.worktrees.iter().find(|wt| wt.path.as_path() == old_path);
    let blocked_reason = if worktree.is_some_and(|wt| wt.is_main) {
        Some("The main worktree cannot be renamed.")
    } else if worktree.is_some_and(|wt| wt.is_locked) {
        Some("This worktree is locked and cannot be renamed. Unlock it first.")
    } else {
        None
    };
    let name = s.modal_field_1.text.trim().to_string();
    let invalid_name = !name.is_empty()
        && (name == "."
            || name.starts_with('-')
            || name.contains('/')
            || name.contains('\\')
            || name.contains(".."));
    let can_rename = can_mutate_repo(s)
        && blocked_reason.is_none()
        && !name.is_empty()
        && !invalid_name
        && name != old_name;
    let path_label = old_path.to_string_lossy().to_string();
    let path = old_path.to_path_buf();
    let submit_path = path.clone();
    let old = old_name.to_string();
    let submit_old = old.clone();
    let mut body = dialog_body()
        .child(dialog_subtitle(t, path_label.as_str()))
        .child(form_field(
            t,
            "Name",
            theme::submit_input(
                t,
                "rename-worktree-name",
                &s.modal_field_1,
                old_name,
                |s: &mut AppState| &mut s.modal_field_1,
                move |s: &mut AppState| {
                    if !can_mutate_repo(s)
                        || s.worktrees
                            .iter()
                            .any(|wt| wt.path == submit_path && (wt.is_main || wt.is_locked))
                    {
                        return;
                    }
                    let new_name = s.modal_field_1.text.trim().to_string();
                    if new_name.is_empty()
                        || new_name == submit_old
                        || new_name == "."
                        || new_name.starts_with('-')
                        || new_name.contains('/')
                        || new_name.contains('\\')
                        || new_name.contains("..")
                    {
                        return;
                    }
                    if let Some(repo_path) = s.active_repo_path() {
                        s.send_bg(BgCommand::RenameWorktree {
                            repo_path,
                            old_path: submit_path.clone(),
                            new_name,
                        });
                    }
                    s.dialog = Dialog::None;
                },
            ),
        ));
    if let Some(reason) = blocked_reason {
        body = body.child(hint_text(t, reason));
    }
    if invalid_name {
        body = body.child(
            text("Worktree name cannot be '.', start with '-', or contain '/', '\\', or '..'.")
                .font(FONT_SM)
                .color(t.danger)
                .wrap(),
        );
    }

    dialog_card(t, "dialog-rename-worktree", "Rename worktree", 500.0)
        .child(body)
        .child(
            dialog_footer(t)
                .child(cancel_button(t))
                .child(theme::primary_button(
                    t,
                    "rename-worktree-confirm",
                    "Rename Worktree",
                    can_rename,
                    move |s: &mut AppState, _| {
                        if !can_mutate_repo(s)
                            || s.worktrees
                                .iter()
                                .any(|wt| wt.path == path && (wt.is_main || wt.is_locked))
                        {
                            return;
                        }
                        let new_name = s.modal_field_1.text.trim().to_string();
                        if new_name.is_empty()
                            || new_name == old
                            || new_name == "."
                            || new_name.starts_with('-')
                            || new_name.contains('/')
                            || new_name.contains('\\')
                            || new_name.contains("..")
                        {
                            return;
                        }
                        if let Some(repo_path) = s.active_repo_path() {
                            s.send_bg(BgCommand::RenameWorktree {
                                repo_path,
                                old_path: path.clone(),
                                new_name,
                            });
                        }
                        s.dialog = Dialog::None;
                    },
                )),
        )
}

pub(super) fn delete_worktree(
    s: &AppState,
    t: &GitTheme,
    path: &Path,
    name: &str,
    force: bool,
) -> El {
    let worktree = s.worktrees.iter().find(|wt| wt.path.as_path() == path);
    let is_main = worktree.is_some_and(|wt| wt.is_main);
    let is_locked = worktree.is_some_and(|wt| wt.is_locked);
    let blocked_reason = if is_main {
        Some("The main worktree cannot be deleted.")
    } else if is_locked && !force {
        Some("This worktree is locked; force removal is required.")
    } else {
        None
    };
    let can_delete = can_mutate_repo(s) && blocked_reason.is_none();
    let subtitle = format!("The worktree {name} will be removed from disk.");
    let force_toggle = move |s: &mut AppState| {
        if let Dialog::DeleteWorktree { path, name, force } = s.dialog.clone() {
            s.dialog = Dialog::DeleteWorktree {
                path,
                name,
                force: !force,
            };
        }
    };
    let mut body = dialog_body()
        .child(dialog_subtitle(t, subtitle.as_str()))
        .child(hint_text(t, "The branch itself is not deleted."))
        .child(checkbox_row(
            t,
            "delete-worktree-force",
            "Force delete worktree (also discards uncommitted changes inside it)",
            force,
            force_toggle,
        ));
    if let Some(reason) = blocked_reason {
        body = body.child(hint_text(t, reason));
    }
    if force {
        body = body.child(
            text("Any uncommitted or untracked changes in this worktree will be lost.")
                .font(FONT_SM)
                .color(t.danger)
                .wrap(),
        );
    }
    let path = path.to_path_buf();

    dialog_card(t, "dialog-delete-worktree", "Delete worktree", 500.0)
        .child(body)
        .child(
            dialog_footer(t)
                .child(cancel_button(t))
                .child(theme::danger_button(
                    t,
                    "delete-worktree-confirm",
                    "Delete Worktree",
                    can_delete,
                    move |s: &mut AppState, _| {
                        if !can_mutate_repo(s) {
                            return;
                        }
                        if let Some((is_main, is_locked)) = s
                            .worktrees
                            .iter()
                            .find(|wt| wt.path == path)
                            .map(|wt| (wt.is_main, wt.is_locked))
                        {
                            if is_main {
                                s.push_toast("The main worktree cannot be removed.", true);
                                return;
                            }
                            if is_locked && !force {
                                s.push_toast(
                                    "This worktree is locked; enable force delete to remove it.",
                                    true,
                                );
                                return;
                            }
                        }
                        if let Some(repo_path) = s.active_repo_path() {
                            s.send_bg(BgCommand::DeleteWorktree {
                                repo_path,
                                path: path.clone(),
                                force,
                            });
                        }
                        s.dialog = Dialog::None;
                    },
                )),
        )
}

pub(super) fn create_tag(s: &AppState, t: &GitTheme, target_sha: &str, push_to_remote: bool) -> El {
    let name = s.modal_field_1.text.trim().to_string();
    let validation_error = if name.is_empty() {
        None
    } else if let Err(err) = git_exec::validate_ref_name(&name) {
        Some(err.to_string())
    } else if s.tags.iter().any(|tag| tag.name == name) {
        Some(format!("A tag named '{name}' already exists."))
    } else {
        None
    };
    let can_create = can_mutate_repo(s) && !name.is_empty() && validation_error.is_none();
    let push_remote = default_remote_name(s);
    let mut body = dialog_body()
        .child(dialog_subtitle(t, "Create a tag on this commit."))
        .child(
            row()
                .w_full()
                .padding(8.0)
                .gap(8.0)
                .center_y()
                .radius(RADIUS_SM)
                .fill(t.box_alt_bg)
                .child(icon(&icons::TAG, 14.0).color(t.text_secondary))
                .child(
                    text(commit_label(s, target_sha))
                        .font(FONT_UI)
                        .color(t.text)
                        .truncate(),
                ),
        )
        .child(form_field(
            t,
            "Name",
            theme::input_box(
                t,
                "tag-name",
                &s.modal_field_1,
                "v1.0.0",
                |s: &mut AppState| &mut s.modal_field_1,
            ),
        ));
    if let Some(err) = &validation_error {
        body = body.child(text(err.clone()).font(FONT_SM).color(t.danger).wrap());
    }
    let mut body = body.child(form_field(
        t,
        "Description",
        theme::textarea_box(
            t,
            "tag-message",
            &s.modal_field_2,
            "Description (optional)",
            64.0,
            |s: &mut AppState| &mut s.modal_field_2,
        ),
    ));
    if let Some(remote) = &push_remote {
        let push_toggle = move |s: &mut AppState| {
            if let Dialog::CreateTag {
                target_sha,
                push_to_remote,
            } = s.dialog.clone()
            {
                s.dialog = Dialog::CreateTag {
                    target_sha,
                    push_to_remote: !push_to_remote,
                };
            }
        };
        body = body.child(checkbox_row(
            t,
            "tag-push-origin",
            format!("Push tag to {remote}"),
            push_to_remote,
            push_toggle,
        ));
    }
    let target = target_sha.to_string();

    dialog_card(t, "dialog-create-tag", "Create tag", 500.0)
        .child(body)
        .child(
            dialog_footer(t)
                .child(cancel_button(t))
                .child(theme::primary_button(
                    t,
                    "tag-confirm",
                    "Create Tag",
                    can_create,
                    move |s: &mut AppState, _| {
                        if !can_mutate_repo(s) {
                            return;
                        }
                        let Some(repo_path) = s.active_repo_path() else {
                            return;
                        };
                        let tag_name = s.modal_field_1.text.trim().to_string();
                        if tag_name.is_empty()
                            || git_exec::validate_ref_name(&tag_name).is_err()
                            || s.tags.iter().any(|tag| tag.name == tag_name)
                        {
                            return;
                        }
                        let message = s.modal_field_2.text.trim().to_string();
                        if s.try_send_bg(BgCommand::CreateTag {
                            repo_path: repo_path.clone(),
                            name: tag_name.clone(),
                            target_sha: target.clone(),
                            message: if message.is_empty() {
                                None
                            } else {
                                Some(message)
                            },
                        })
                        .is_some()
                            && push_to_remote
                            && let Some(remote) = default_remote_name(s)
                        {
                            s.send_bg(BgCommand::PushTag {
                                repo_path,
                                remote,
                                tag: tag_name,
                            });
                        }
                        s.dialog = Dialog::None;
                    },
                )),
        )
}

pub(super) fn discard_changes(
    s: &AppState,
    t: &GitTheme,
    paths: &[String],
    discard_all: bool,
) -> El {
    let affected: Vec<(&str, bool)> = if discard_all {
        s.status
            .files
            .iter()
            .map(|f| (f.path.as_str(), f.status == FileStatusKind::Untracked))
            .collect()
    } else {
        paths
            .iter()
            .map(|p| {
                let is_untracked = s
                    .status
                    .files
                    .iter()
                    .find(|f| &f.path == p)
                    .is_some_and(|f| f.status == FileStatusKind::Untracked);
                (p.as_str(), is_untracked)
            })
            .collect()
    };
    let count = affected.len();
    let untracked_count = affected.iter().filter(|(_, u)| *u).count();
    let subtitle = if discard_all {
        "Discard all changes in this repository?".to_string()
    } else {
        format!(
            "Discard changes to {count} file{}?",
            if count == 1 { "" } else { "s" }
        )
    };
    let mut body = dialog_body().child(
        row()
            .w_full()
            .gap(12.0)
            .items_start()
            .child(
                row()
                    .size(32.0, 32.0)
                    .center()
                    .radius(RADIUS)
                    .fill(t.danger_bg)
                    .child(icon(&icons::TRASH, 16.0).color(t.danger)),
            )
            .child(dialog_subtitle(t, subtitle.as_str()).grow(1.0).min_w(0.0)),
    );
    if !affected.is_empty() {
        let mut list = col()
            .w_full()
            .max_h(160.0)
            .padding(8.0)
            .gap(2.0)
            .radius(RADIUS_SM)
            .fill(t.box_alt_bg)
            .scroll(ScrollSpec {
                stick_bottom: false,
            });
        for (path, is_untracked) in &affected {
            let mut item = row()
                .key(format!("discard-{path}"))
                .w_full()
                .gap(8.0)
                .center_y()
                .child(
                    text(*path)
                        .font(FONT_MONO_SM)
                        .color(t.text_secondary)
                        .grow(1.0)
                        .min_w(0.0)
                        .truncate(),
                );
            if *is_untracked {
                item = item.child(text("untracked").font(FONT_SM).color(t.warning));
            }
            list = list.child(item);
        }
        body = body.child(list);
    }
    if untracked_count > 0 {
        let note = if untracked_count == 1 {
            "1 untracked file will be removed and cannot be recovered from Git.".to_string()
        } else {
            format!(
                "{untracked_count} untracked files will be removed and cannot be recovered from Git."
            )
        };
        body = body.child(hint_text(t, note));
    }
    body = body.child(
        text("This cannot be undone.")
            .font(FONT_UI_MEDIUM)
            .color(t.danger),
    );
    let label = if discard_all {
        "Discard All Changes"
    } else {
        "Discard Changes"
    };
    let target_paths = paths.to_vec();

    dialog_card(t, "dialog-discard", "Discard changes", 480.0)
        .child(body)
        .child(
            dialog_footer(t)
                .child(cancel_button(t))
                .child(theme::danger_button(
                    t,
                    "discard-confirm",
                    label,
                    can_mutate_repo(s),
                    move |s: &mut AppState, _| {
                        if !can_mutate_repo(s) {
                            return;
                        }
                        let Some(repo_path) = s.active_repo_path() else {
                            return;
                        };
                        if discard_all {
                            s.send_bg(BgCommand::DiscardAll { repo_path });
                        } else {
                            let files: Vec<FileChange> = s
                                .status
                                .files
                                .iter()
                                .filter(|f| target_paths.contains(&f.path))
                                .cloned()
                                .collect();
                            if files.is_empty() {
                                dismiss_dialog(s);
                                return;
                            }
                            s.send_bg(BgCommand::DiscardFiles {
                                repo_path,
                                files,
                                permanently: false,
                            });
                        }
                        s.dialog = Dialog::None;
                    },
                )),
        )
}

pub(super) fn confirm_discard_stash(s: &AppState, t: &GitTheme, index: usize, branch: &str) -> El {
    let subtitle = format!("Discard the stashed changes on {branch}?");
    let expected = s
        .status
        .stashes
        .iter()
        .find(|st| st.index == index && st.branch_name == branch)
        .map(|st| (st.branch_name.clone(), st.message.clone(), st.timestamp));
    let can_discard = !s.stash_in_flight && can_mutate_repo(s) && expected.is_some();
    let body = dialog_body()
        .child(
            row()
                .w_full()
                .gap(12.0)
                .items_start()
                .child(
                    row()
                        .size(32.0, 32.0)
                        .center()
                        .radius(RADIUS)
                        .fill(t.danger_bg)
                        .child(icon(&icons::TRASH, 16.0).color(t.danger)),
                )
                .child(dialog_subtitle(t, subtitle.as_str()).grow(1.0).min_w(0.0)),
        )
        .child(
            text("This cannot be undone.")
                .font(FONT_UI_MEDIUM)
                .color(t.danger),
        );

    dialog_card(t, "dialog-discard-stash", "Discard stash", 480.0)
        .child(body)
        .child(
            dialog_footer(t)
                .child(cancel_button(t))
                .child(theme::danger_button(
                    t,
                    "discard-stash-confirm",
                    "Discard Stash",
                    can_discard,
                    move |s: &mut AppState, _| {
                        if s.stash_in_flight || !can_mutate_repo(s) {
                            return;
                        }
                        let matches = expected.as_ref().is_some_and(
                            |(expected_branch, expected_message, expected_timestamp)| {
                                s.status.stashes.iter().any(|st| {
                                    st.index == index
                                        && st.branch_name == *expected_branch
                                        && st.message == *expected_message
                                        && st.timestamp == *expected_timestamp
                                })
                            },
                        );
                        if !matches {
                            s.push_toast("Stash list changed; please re-select the stash.", true);
                            dismiss_dialog(s);
                            return;
                        }
                        let Some(repo_path) = s.active_repo_path() else {
                            return;
                        };
                        if s.try_send_bg(BgCommand::DropStash { repo_path, index })
                            .is_some()
                        {
                            s.stash_in_flight = true;
                        }
                        s.dialog = Dialog::None;
                    },
                )),
        )
}

pub(super) fn force_push_confirm(s: &AppState, t: &GitTheme, branch: &str) -> El {
    let remote = upstream_remote_name(s, branch).unwrap_or_else(|| "the remote".to_string());
    let subtitle = format!("Force push {branch} to {remote}?");
    let body = dialog_body()
        .child(dialog_subtitle(t, subtitle.as_str()))
        .child(
            row()
                .w_full()
                .padding(8.0)
                .gap(8.0)
                .center_y()
                .radius(RADIUS_SM)
                .fill(t.box_alt_bg)
                .child(icon(&icons::ARROW_UP, 14.0).color(t.text_secondary))
                .child(text(branch).font(FONT_MONO_SM).color(t.text).truncate()),
        )
        .child(hint_text(
            t,
            "Uses --force-with-lease to overwrite the remote branch only if no new commits \
             have been pushed since your last fetch.",
        ));
    let can_push = can_mutate_repo(s) && !s.status.is_unborn;
    let branch = branch.to_string();

    dialog_card(t, "dialog-force-push", "Force push", 500.0)
        .child(body)
        .child(
            dialog_footer(t)
                .child(cancel_button(t))
                .child(theme::danger_button(
                    t,
                    "force-push-confirm",
                    "Force Push",
                    can_push,
                    move |s: &mut AppState, _| {
                        if !can_mutate_repo(s) || s.status.is_unborn {
                            return;
                        }
                        let Some(repo_path) = s.active_repo_path() else {
                            return;
                        };
                        if s.try_send_bg(BgCommand::Push {
                            repo_path,
                            branch: branch.clone(),
                            set_upstream: false,
                            force_with_lease: true,
                        })
                        .is_some()
                        {
                            s.progress = Some(GitProgress {
                                title: "Force pushing…".into(),
                                description: branch.clone(),
                                fraction: None,
                            });
                        }
                        s.dialog = Dialog::None;
                    },
                )),
        )
}

pub(super) fn reset_confirm(
    s: &AppState,
    t: &GitTheme,
    sha: &str,
    short_sha: &str,
    summary: &str,
    mode: ResetMode,
) -> El {
    let is_hard = mode == ResetMode::Hard;
    let current = s.current_branch_name().to_string();
    let subtitle = format!("Reset {current} to {short_sha}.");
    let mode_row = |target: ResetMode, label: &str, hint: &str| -> El {
        let key = match target {
            ResetMode::Soft => "reset-soft",
            ResetMode::Mixed => "reset-mixed",
            ResetMode::Hard => "reset-hard",
        };
        radio_row(
            t,
            key,
            label.to_string(),
            Some(hint.to_string()),
            mode == target,
            move |s: &mut AppState| {
                if let Dialog::ResetConfirm {
                    sha,
                    short_sha,
                    summary,
                    ..
                } = s.dialog.clone()
                {
                    s.dialog = Dialog::ResetConfirm {
                        sha,
                        short_sha,
                        summary,
                        mode: target,
                    };
                }
            },
        )
    };

    let mode_note = match mode {
        ResetMode::Soft => "Your changes will be kept and remain staged in the index.",
        ResetMode::Mixed => "Your changes will be kept in your working directory, unstaged.",
        ResetMode::Hard => "All uncommitted changes will be permanently discarded.",
    };

    let body = dialog_body()
        .gap(12.0)
        .child(dialog_subtitle(t, subtitle.as_str()))
        .child(
            row()
                .w_full()
                .gap(8.0)
                .center_y()
                .child(icon(&icons::GIT_COMMIT, 14.0).color(if is_hard {
                    t.danger
                } else {
                    t.text_secondary
                }))
                .child(text(short_sha).font(FONT_MONO_SM).color(t.text_secondary))
                .child(
                    text(summary)
                        .font(FONT_UI)
                        .color(t.text)
                        .grow(1.0)
                        .min_w(0.0)
                        .truncate(),
                ),
        )
        .child(mode_row(
            ResetMode::Soft,
            "Soft",
            "Keep the changes staged in the index.",
        ))
        .child(mode_row(
            ResetMode::Mixed,
            "Mixed",
            "Keep the changes in the working directory, unstaged.",
        ))
        .child(mode_row(
            ResetMode::Hard,
            "Hard",
            "Discard all changes and reset the working directory.",
        ))
        .child(hint_text(t, mode_note));
    let target_sha = sha.to_string();
    let can_reset = can_mutate_repo(s);

    let on_confirm = move |s: &mut AppState, _: &mut rune::Tx| {
        if !can_mutate_repo(s) {
            return;
        }
        if let Some(repo_path) = s.active_repo_path() {
            s.send_bg(BgCommand::ResetToCommit {
                repo_path,
                sha: target_sha.clone(),
                mode,
            });
        }
        s.dialog = Dialog::None;
    };

    if is_hard {
        dialog_card(t, "dialog-reset", "Reset to commit", 500.0)
            .fill(t.danger_bg)
            .border(1.0, t.danger_border)
            .child(body)
            .child(
                row()
                    .w_full()
                    .h(52.0)
                    .shrink_by(0.0)
                    .px(20.0)
                    .gap(8.0)
                    .center_y()
                    .justify_end()
                    .border_sides([1.0, 0.0, 0.0, 0.0], t.danger_border)
                    .child(cancel_button(t))
                    .child(theme::danger_button(
                        t,
                        "reset-confirm",
                        "Reset",
                        can_reset,
                        on_confirm,
                    )),
            )
    } else {
        dialog_card(t, "dialog-reset", "Reset to commit", 500.0)
            .child(body)
            .child(
                dialog_footer(t)
                    .child(cancel_button(t))
                    .child(theme::primary_button(
                        t,
                        "reset-confirm",
                        "Reset",
                        can_reset,
                        on_confirm,
                    )),
            )
    }
}
