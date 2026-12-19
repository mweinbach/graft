//! Extended dialogs: partial-line discard, pull request creation, commit reword/drop,
//! reflog & recovery, file history, and Git command log viewer.

use git_core::history::format_timestamp;
use git_core::{BranchKind, CreatePrOptions, ResetMode};
use rune::{Color, Cursor, El, ScrollSpec, col, icon, row, text};

use super::{
    cancel_button, checkbox_row, close_button, dialog_body, dialog_card, dialog_footer,
    dialog_subtitle, dismiss_dialog, form_field, hint_text,
};
use crate::icons;
use crate::state::{AppState, BgCommand, ContextMenuAction, Dialog, SidebarTab};
use crate::theme::{
    self, FONT_MONO_SM, FONT_SM, FONT_SM_MEDIUM, FONT_SM_NUM, FONT_SM_SEMIBOLD, FONT_UI,
    FONT_UI_MEDIUM, FONT_UI_SEMIBOLD, GitTheme, HOVER_IN, HOVER_OUT, RADIUS, RADIUS_SM,
};

pub(super) fn render_extra(s: &AppState, t: &GitTheme) -> Option<El> {
    let card = match &s.dialog {
        Dialog::DiscardSelectedLines { path, line_count } => {
            discard_selected_lines(s, t, path, *line_count)
        }
        Dialog::CreatePullRequest {
            draft,
            base_branch,
            account_idx,
            stack_on,
        } => create_pull_request(s, t, *draft, base_branch, *account_idx, *stack_on),
        Dialog::RewordCommit { sha, short_sha } => reword_commit(s, t, sha, short_sha),
        Dialog::DropCommitConfirm {
            sha,
            short_sha,
            summary,
        } => drop_commit_confirm(s, t, sha, short_sha, summary),
        Dialog::Reflog => reflog_dialog(s, t),
        Dialog::FileHistory { path } => file_history_dialog(s, t, path),
        Dialog::CommandLog => command_log_dialog(s, t),
        _ => return None,
    };
    Some(card)
}

fn mini_button(
    t: &GitTheme,
    key: String,
    label: &str,
    danger: bool,
    on_press: impl Fn(&mut AppState) + 'static,
) -> El {
    let (fg, bg, hover_bg, border) = if danger {
        (
            t.danger,
            t.danger_bg,
            t.danger_bg.mix(t.danger, 0.14),
            t.danger_border,
        )
    } else {
        (
            t.text_secondary,
            t.box_alt_bg,
            t.box_hover_bg,
            t.border_muted,
        )
    };
    row()
        .key(key)
        .h(22.0)
        .px(7.0)
        .shrink_by(0.0)
        .center()
        .radius(RADIUS_SM)
        .fill(bg)
        .border(1.0, border)
        .hover_fill(hover_bg)
        .hover_motion(HOVER_IN, HOVER_OUT)
        .cursor(Cursor::Pointer)
        .on_press(on_press)
        .child(text(label.to_string()).font(FONT_SM_MEDIUM).color(fg))
}

fn pill_chip(
    t: &GitTheme,
    key: String,
    label: String,
    active: bool,
    mono: bool,
    on_press: impl Fn(&mut AppState) + 'static,
) -> El {
    row()
        .key(key)
        .h(22.0)
        .px(8.0)
        .shrink_by(0.0)
        .center()
        .radius(RADIUS_SM)
        .fill(if active {
            t.box_selected_bg
        } else {
            t.box_alt_bg
        })
        .border(1.0, if active { t.accent } else { t.border_muted })
        .hover_fill(if active {
            t.box_selected_bg
        } else {
            t.box_hover_bg
        })
        .hover_motion(HOVER_IN, HOVER_OUT)
        .cursor(Cursor::Pointer)
        .on_press(on_press)
        .child(
            text(label)
                .font(if mono {
                    FONT_MONO_SM
                } else if active {
                    FONT_SM_SEMIBOLD
                } else {
                    FONT_SM_MEDIUM
                })
                .color(if active { t.text } else { t.text_secondary })
                .truncate(),
        )
}

fn reflog_action_colors(t: &GitTheme, action: &str) -> (Color, Color) {
    let low = action.to_ascii_lowercase();
    if low.starts_with("commit") {
        (t.success, t.success_bg)
    } else if low.starts_with("checkout") {
        (t.link, t.co_author_bg)
    } else if low.starts_with("merge") {
        (t.status_renamed, t.badge_bg)
    } else if low.starts_with("reset") {
        (t.danger, t.danger_bg)
    } else if low.starts_with("rebase") {
        (t.warning, t.warning_bg)
    } else {
        (t.text_secondary, t.badge_bg)
    }
}

fn empty_list_box(t: &GitTheme, message: &str) -> El {
    row()
        .w_full()
        .py(32.0)
        .center()
        .radius(RADIUS)
        .fill(t.box_alt_bg)
        .border(1.0, t.border_muted)
        .child(text(message.to_string()).font(FONT_UI).color(t.text_muted))
}

fn discard_selected_lines(s: &AppState, t: &GitTheme, path: &str, line_count: usize) -> El {
    let line_word = if line_count == 1 { "line" } else { "lines" };
    let message =
        format!("Discard {line_count} selected {line_word} in {path}? This cannot be undone.");
    let can_discard = s.active_repo_path().is_some() && s.pending_discard_selection.is_some();

    let body = dialog_body().child(
        row()
            .w_full()
            .gap(12.0)
            .items_start()
            .child(
                row()
                    .size(32.0, 32.0)
                    .shrink_by(0.0)
                    .center()
                    .radius(RADIUS)
                    .fill(t.danger_bg)
                    .child(icon(&icons::TRASH, 16.0).color(t.danger)),
            )
            .child(dialog_subtitle(t, &message).grow(1.0).min_w(0.0)),
    );

    dialog_card(
        t,
        "dialog-discard-selected-lines",
        "Discard Selected Lines",
        440.0,
    )
    .child(body)
    .child(
        dialog_footer(t)
            .child(theme::secondary_button(
                t,
                "discard-lines-cancel",
                "Cancel",
                true,
                |s: &mut AppState, _| {
                    s.pending_discard_selection = None;
                    dismiss_dialog(s);
                },
            ))
            .child(theme::danger_button(
                t,
                "discard-lines-confirm",
                "Discard Lines",
                can_discard,
                |s: &mut AppState, _| {
                    if let (Some(repo_path), Some((file, selection))) =
                        (s.active_repo_path(), s.pending_discard_selection.take())
                    {
                        s.send_bg(BgCommand::DiscardSelectedLines {
                            repo_path,
                            file,
                            selection,
                        });
                    }
                    dismiss_dialog(s);
                },
            )),
    )
}

fn create_pull_request(
    s: &AppState,
    t: &GitTheme,
    draft: bool,
    base_branch: &str,
    account_idx: usize,
    stack_on: Option<u64>,
) -> El {
    let head_branch = s.current_branch_name().to_string();
    let effective_account_idx = if s.store.accounts.is_empty() {
        0
    } else {
        account_idx.min(s.store.accounts.len() - 1)
    };
    let selected_account = s.store.accounts.get(effective_account_idx).cloned();
    let selected_repo = s.selected_repo();
    let is_origin = selected_repo.is_some_and(|r| r.is_origin());
    let is_inbound_mirror = selected_repo.is_some_and(|r| r.is_origin_inbound_mirror());
    let forge_name = selected_repo.map(|r| r.forge_name()).unwrap_or("GitHub");
    let repo_target = selected_repo.and_then(|r| {
        r.github_owner_repo()
            .map(|(o, n)| (o.to_string(), n.to_string()))
    });

    let mut body = dialog_body();

    // Branch summary chip: head -> base
    body = body.child(
        row()
            .w_full()
            .px(10.0)
            .py(8.0)
            .gap(8.0)
            .center_y()
            .radius(RADIUS)
            .fill(t.box_alt_bg)
            .border(1.0, t.border_muted)
            .child(icon(&icons::GIT_PULL_REQUEST, 14.0).color(t.accent))
            .child(
                row()
                    .px(6.0)
                    .h(20.0)
                    .center()
                    .radius(RADIUS_SM)
                    .fill(t.badge_bg)
                    .child(text(head_branch.clone()).font(FONT_MONO_SM).color(t.text)),
            )
            .child(text("→").font(FONT_UI_SEMIBOLD).color(t.text_muted))
            .child(
                row()
                    .px(6.0)
                    .h(20.0)
                    .center()
                    .radius(RADIUS_SM)
                    .fill(t.badge_bg)
                    .child(
                        text(base_branch.to_string())
                            .font(FONT_MONO_SM)
                            .color(t.text),
                    ),
            ),
    );

    if is_inbound_mirror {
        body = body.child(
            row()
                .w_full()
                .px(10.0)
                .py(8.0)
                .gap(8.0)
                .center_y()
                .radius(RADIUS_SM)
                .fill(t.warning_bg)
                .border(1.0, t.warning_border)
                .child(icon(&icons::ALERT, 14.0).color(t.warning))
                .child(
                    text("This Origin repository mirrors GitHub — GitHub stays the source of truth for pull requests.")
                        .font(FONT_SM)
                        .color(t.text)
                        .wrap()
                        .grow(1.0)
                        .min_w(0.0),
                ),
        );
    }

    // Base-branch switcher chips
    let candidate_bases: Vec<String> = {
        let mut names = Vec::new();
        for b in &s.branches {
            if b.kind == BranchKind::Local && b.name != head_branch && !names.contains(&b.name) {
                names.push(b.name.clone());
            }
        }
        names.sort_by(|a, b| {
            let a_default = s.branches.iter().any(|br| br.name == *a && br.is_default);
            let b_default = s.branches.iter().any(|br| br.name == *b && br.is_default);
            b_default.cmp(&a_default).then_with(|| a.cmp(b))
        });
        names.truncate(8);
        names
    };
    if !candidate_bases.is_empty() {
        let mut chips = row().w_full().gap(4.0).flex_wrap();
        for (idx, branch_name) in candidate_bases.into_iter().enumerate() {
            let active = branch_name == base_branch;
            let next_base = branch_name.clone();
            chips = chips.child(pill_chip(
                t,
                format!("create-pr-base-{idx}"),
                branch_name,
                active,
                true,
                move |s: &mut AppState| {
                    s.dialog = Dialog::CreatePullRequest {
                        draft,
                        base_branch: next_base.clone(),
                        account_idx: effective_account_idx,
                        stack_on,
                    };
                },
            ));
        }
        body = body.child(form_field(t, "Base branch", chips));
    }

    // Stack on PR (optional, Origin only)
    if is_origin && !s.pull_requests.is_empty() {
        let mut stack_chips = row().w_full().gap(4.0).flex_wrap();
        let base_none = base_branch.to_string();
        stack_chips = stack_chips.child(pill_chip(
            t,
            "create-pr-stack-none".to_string(),
            "None".to_string(),
            stack_on.is_none(),
            false,
            move |s: &mut AppState| {
                s.dialog = Dialog::CreatePullRequest {
                    draft,
                    base_branch: base_none.clone(),
                    account_idx: effective_account_idx,
                    stack_on: None,
                };
            },
        ));
        for pr in s.pull_requests.iter().take(12) {
            let pr_num = pr.number;
            let base_item = base_branch.to_string();
            let active = stack_on == Some(pr_num);
            stack_chips = stack_chips.child(pill_chip(
                t,
                format!("create-pr-stack-{pr_num}"),
                format!("#{pr_num}"),
                active,
                true,
                move |s: &mut AppState| {
                    s.dialog = Dialog::CreatePullRequest {
                        draft,
                        base_branch: base_item.clone(),
                        account_idx: effective_account_idx,
                        stack_on: Some(pr_num),
                    };
                },
            ));
        }
        body = body.child(form_field(t, "Stack on PR (optional)", stack_chips));
    }

    // Account selector or warning
    if s.store.accounts.is_empty() {
        body = body.child(
            row()
                .w_full()
                .px(10.0)
                .py(8.0)
                .gap(8.0)
                .center_y()
                .radius(RADIUS_SM)
                .fill(t.warning_bg)
                .border(1.0, t.warning_border)
                .child(icon(&icons::ALERT, 14.0).color(t.warning))
                .child(
                    text(format!(
                        "Sign in to a {forge_name} account in Preferences to create a pull request."
                    ))
                    .font(FONT_SM)
                    .color(t.text)
                    .wrap()
                    .grow(1.0)
                    .min_w(0.0),
                ),
        );
    } else if s.store.accounts.len() > 1 {
        let base_owned = base_branch.to_string();
        let mut account_row = row().w_full().gap(6.0).flex_wrap();
        for (idx, acc) in s.store.accounts.iter().enumerate() {
            let active = idx == effective_account_idx;
            let label = format!("@{} ({})", acc.login, acc.provider_label());
            let next_base = base_owned.clone();
            account_row = account_row.child(pill_chip(
                t,
                format!("create-pr-account-{idx}"),
                label,
                active,
                false,
                move |s: &mut AppState| {
                    s.dialog = Dialog::CreatePullRequest {
                        draft,
                        base_branch: next_base.clone(),
                        account_idx: idx,
                        stack_on,
                    };
                },
            ));
        }
        body = body.child(form_field(t, "Account", account_row));
    }

    if repo_target.is_none() {
        body = body.child(hint_text(
            t,
            "This repository has no GitHub or Origin remote.",
        ));
    }

    // Unpushed / no-upstream warning banner with quick push
    let needs_upstream = s.status.upstream.is_none();
    let needs_push = needs_upstream || s.status.ahead_behind.ahead > 0;
    if needs_push {
        let push_branch = head_branch.clone();
        body = body.child(
            row()
                .w_full()
                .px(10.0)
                .py(8.0)
                .gap(10.0)
                .center_y()
                .radius(RADIUS_SM)
                .fill(t.warning_bg)
                .border(1.0, t.warning_border)
                .child(icon(&icons::ALERT, 14.0).color(t.warning))
                .child(
                    text(format!(
                        "Push your branch first so {forge_name} has the latest commits."
                    ))
                    .font(FONT_SM)
                    .color(t.text)
                    .wrap()
                    .grow(1.0)
                    .min_w(0.0),
                )
                .child(theme::secondary_button(
                    t,
                    "create-pr-push-now",
                    "Push now",
                    s.active_repo_path().is_some(),
                    move |s: &mut AppState, _| {
                        if let Some(repo_path) = s.active_repo_path() {
                            s.send_bg(BgCommand::Push {
                                repo_path,
                                branch: push_branch.clone(),
                                set_upstream: needs_upstream,
                                force_with_lease: false,
                            });
                        }
                    },
                )),
        );
    }

    body = body
        .child(form_field(
            t,
            "Title",
            theme::input_box(
                t,
                "create-pr-title",
                &s.modal_field_1,
                "Pull request title",
                |s: &mut AppState| &mut s.modal_field_1,
            ),
        ))
        .child(form_field(
            t,
            "Description",
            theme::textarea_box(
                t,
                "create-pr-body",
                &s.modal_textarea,
                "Describe your changes…",
                120.0,
                |s: &mut AppState| &mut s.modal_textarea,
            ),
        ));

    let base_for_toggle = base_branch.to_string();
    body = body.child(checkbox_row(
        t,
        "create-pr-draft",
        "Create as draft pull request",
        draft,
        move |s: &mut AppState| {
            s.dialog = Dialog::CreatePullRequest {
                draft: !draft,
                base_branch: base_for_toggle.clone(),
                account_idx: effective_account_idx,
                stack_on,
            };
        },
    ));

    let can_submit = !s.modal_field_1.text.trim().is_empty()
        && selected_account.is_some()
        && repo_target.is_some();
    let submit_label = if draft {
        "Create Draft PR"
    } else {
        "Create Pull Request"
    };
    let submit_base = base_branch.to_string();
    let submit_head = head_branch;
    let submit_stack_on = stack_on.filter(|_| is_origin);

    dialog_card(t, "dialog-create-pr", "Create Pull Request", 560.0)
        .child(body)
        .child(
            dialog_footer(t)
                .child(cancel_button(t))
                .child(theme::primary_button(
                    t,
                    "create-pr-submit",
                    submit_label,
                    can_submit,
                    move |s: &mut AppState, _| {
                        let title = s.modal_field_1.text.trim().to_string();
                        if title.is_empty() {
                            return;
                        }
                        if let (Some(account), Some((owner, repo))) =
                            (selected_account.clone(), repo_target.clone())
                        {
                            let opts = CreatePrOptions {
                                title,
                                body: s.modal_textarea.text.trim().to_string(),
                                head: submit_head.clone(),
                                base: submit_base.clone(),
                                draft,
                                stack_on: submit_stack_on,
                            };
                            s.send_bg(BgCommand::CreatePullRequest {
                                account,
                                owner,
                                repo,
                                opts,
                            });
                            dismiss_dialog(s);
                        }
                    },
                )),
        )
}

fn reword_commit(s: &AppState, t: &GitTheme, sha: &str, short_sha: &str) -> El {
    let can_save = !s.modal_field_1.text.trim().is_empty() && s.active_repo_path().is_some();
    let sha_owned = sha.to_string();
    let title = format!("Reword Commit {short_sha}");

    let body = dialog_body()
        .child(dialog_subtitle(
            t,
            "Update the commit message. Rewording rewrites history from this commit forward.",
        ))
        .child(form_field(
            t,
            "Summary",
            theme::input_box(
                t,
                "reword-commit-summary",
                &s.modal_field_1,
                "Commit summary",
                |s: &mut AppState| &mut s.modal_field_1,
            ),
        ))
        .child(form_field(
            t,
            "Description",
            theme::textarea_box(
                t,
                "reword-commit-body",
                &s.modal_textarea,
                "Optional extended description…",
                110.0,
                |s: &mut AppState| &mut s.modal_textarea,
            ),
        ));

    dialog_card(t, "dialog-reword-commit", &title, 520.0)
        .child(body)
        .child(
            dialog_footer(t)
                .child(cancel_button(t))
                .child(theme::primary_button(
                    t,
                    "reword-commit-submit",
                    "Update Message",
                    can_save,
                    move |s: &mut AppState, _| {
                        let summary = s.modal_field_1.text.trim().to_string();
                        if summary.is_empty() {
                            return;
                        }
                        if let Some(repo_path) = s.active_repo_path() {
                            s.send_bg(BgCommand::RewordCommit {
                                repo_path,
                                sha: sha_owned.clone(),
                                summary,
                                description: s.modal_textarea.text.trim().to_string(),
                            });
                        }
                        dismiss_dialog(s);
                    },
                )),
        )
}

fn drop_commit_confirm(
    s: &AppState,
    t: &GitTheme,
    sha: &str,
    short_sha: &str,
    summary: &str,
) -> El {
    let sha_owned = sha.to_string();
    let msg = format!(
        "Drop commit {short_sha} (\"{summary}\")? This rewrites branch history and may require a force push if already pushed."
    );

    let body = dialog_body()
        .child(
            row()
                .w_full()
                .gap(12.0)
                .items_start()
                .child(
                    row()
                        .size(32.0, 32.0)
                        .shrink_by(0.0)
                        .center()
                        .radius(RADIUS)
                        .fill(t.danger_bg)
                        .child(icon(&icons::TRASH, 16.0).color(t.danger)),
                )
                .child(dialog_subtitle(t, &msg).grow(1.0).min_w(0.0)),
        )
        .child(hint_text(
            t,
            "You can recover dropped commits from Reflog & Recovery if needed.",
        ));

    dialog_card(t, "dialog-drop-commit", "Drop Commit", 460.0)
        .child(body)
        .child(
            dialog_footer(t)
                .child(cancel_button(t))
                .child(theme::danger_button(
                    t,
                    "drop-commit-confirm",
                    "Drop Commit",
                    s.active_repo_path().is_some(),
                    move |s: &mut AppState, _| {
                        if let Some(repo_path) = s.active_repo_path() {
                            s.send_bg(BgCommand::DropCommit {
                                repo_path,
                                sha: sha_owned.clone(),
                            });
                        }
                        dismiss_dialog(s);
                    },
                )),
        )
}

fn reflog_dialog(s: &AppState, t: &GitTheme) -> El {
    let mut body = dialog_body().child(dialog_subtitle(
        t,
        "Recover commits, branches, or states lost to reset, rebase, or amend.",
    ));

    if s.reflog_entries.is_empty() {
        body = body.child(empty_list_box(t, "No reflog entries found."));
    } else {
        let mut list = col().w_full().max_h(400.0).gap(4.0).scroll(ScrollSpec {
            stick_bottom: false,
        });
        for (idx, entry) in s.reflog_entries.iter().enumerate() {
            let (badge_fg, badge_bg) = reflog_action_colors(t, &entry.action);
            let sha_copy = entry.sha.clone();
            let sha_checkout = entry.sha.clone();
            let sha_branch = entry.sha.clone();
            let sha_reset = entry.sha.clone();
            let short_sha_reset = entry.short_sha.clone();
            let msg_reset = entry.message.clone();
            let when = format_timestamp(entry.timestamp, s.store.prefs.prefer_absolute_dates);

            let row_el = row()
                .key(format!("reflog-row-{idx}"))
                .w_full()
                .px(10.0)
                .py(7.0)
                .gap(8.0)
                .center_y()
                .radius(RADIUS_SM)
                .fill(t.box_alt_bg)
                .border(1.0, t.border_muted)
                .child(
                    text(entry.selector.clone())
                        .font(FONT_MONO_SM)
                        .color(t.text_muted)
                        .w(68.0)
                        .shrink_by(0.0)
                        .truncate(),
                )
                .child(
                    row()
                        .key(format!("reflog-sha-{idx}"))
                        .h(20.0)
                        .px(6.0)
                        .shrink_by(0.0)
                        .center()
                        .radius(RADIUS_SM)
                        .fill(t.badge_bg)
                        .hover_fill(t.box_hover_bg)
                        .hover_motion(HOVER_IN, HOVER_OUT)
                        .cursor(Cursor::Pointer)
                        .on_press(move |s: &mut AppState| {
                            s.copy_text(sha_copy.clone(), "Copied commit SHA");
                        })
                        .child(
                            text(entry.short_sha.clone())
                                .font(FONT_MONO_SM)
                                .color(t.text_secondary),
                        ),
                )
                .child(
                    row()
                        .h(18.0)
                        .px(6.0)
                        .shrink_by(0.0)
                        .center()
                        .radius(9.0)
                        .fill(badge_bg)
                        .child(
                            text(entry.action.clone())
                                .font(FONT_SM_SEMIBOLD)
                                .color(badge_fg)
                                .truncate(),
                        ),
                )
                .child(
                    text(entry.message.clone())
                        .font(FONT_UI)
                        .color(t.text)
                        .grow(1.0)
                        .min_w(0.0)
                        .truncate(),
                )
                .child(
                    text(when)
                        .font(FONT_SM_NUM)
                        .color(t.text_muted)
                        .shrink_by(0.0),
                )
                .child(
                    row()
                        .gap(4.0)
                        .shrink_by(0.0)
                        .child(mini_button(
                            t,
                            format!("reflog-checkout-{idx}"),
                            "Checkout",
                            false,
                            move |s: &mut AppState| {
                                dismiss_dialog(s);
                                s.execute_context_action(ContextMenuAction::CheckoutCommit(
                                    sha_checkout.clone(),
                                ));
                            },
                        ))
                        .child(mini_button(
                            t,
                            format!("reflog-branch-{idx}"),
                            "Branch",
                            false,
                            move |s: &mut AppState| {
                                s.execute_context_action(
                                    ContextMenuAction::CreateBranchFromCommit(sha_branch.clone()),
                                );
                            },
                        ))
                        .child(mini_button(
                            t,
                            format!("reflog-reset-{idx}"),
                            "Reset",
                            true,
                            move |s: &mut AppState| {
                                s.dialog = Dialog::ResetConfirm {
                                    sha: sha_reset.clone(),
                                    short_sha: short_sha_reset.clone(),
                                    summary: msg_reset.clone(),
                                    mode: ResetMode::Mixed,
                                };
                            },
                        )),
                );
            list = list.child(row_el);
        }
        body = body.child(list);
    }

    dialog_card(t, "dialog-reflog", "Reflog & Recovery", 680.0)
        .child(body)
        .child(
            dialog_footer(t)
                .child(theme::secondary_button(
                    t,
                    "reflog-refresh",
                    "Refresh",
                    s.active_repo_path().is_some(),
                    |s: &mut AppState, _| {
                        if let Some(repo_path) = s.active_repo_path() {
                            s.send_bg(BgCommand::LoadReflog { repo_path });
                        }
                    },
                ))
                .child(theme::primary_button(
                    t,
                    "reflog-close",
                    "Close",
                    true,
                    |s: &mut AppState, _| dismiss_dialog(s),
                )),
        )
}

fn file_history_dialog(s: &AppState, t: &GitTheme, path: &str) -> El {
    let path_copy = path.to_string();
    let mut body = dialog_body().child(
        row()
            .key("file-history-path")
            .w_full()
            .px(8.0)
            .py(6.0)
            .gap(8.0)
            .center_y()
            .radius(RADIUS_SM)
            .fill(t.box_alt_bg)
            .border(1.0, t.border_muted)
            .hover_fill(t.box_hover_bg)
            .hover_motion(HOVER_IN, HOVER_OUT)
            .cursor(Cursor::Pointer)
            .on_press(move |s: &mut AppState| {
                s.copy_text(path_copy.clone(), "Copied file path");
            })
            .child(icon(&icons::FILE_CODE, 14.0).color(t.text_secondary))
            .child(
                text(path.to_string())
                    .font(FONT_MONO_SM)
                    .color(t.text)
                    .grow(1.0)
                    .min_w(0.0)
                    .truncate_head(),
            )
            .child(icon(&icons::COPY, 12.0).color(t.text_muted)),
    );

    if s.file_history_commits.is_empty() {
        body = body.child(empty_list_box(t, "No history found for this file."));
    } else {
        let mut list = col().w_full().max_h(400.0).gap(2.0).scroll(ScrollSpec {
            stick_bottom: false,
        });
        for (idx, commit) in s.file_history_commits.iter().enumerate() {
            let sha = commit.sha.clone();
            let target_path = path.to_string();
            let when =
                format_timestamp(commit.author_timestamp, s.store.prefs.prefer_absolute_dates);
            let item = row()
                .key(format!("file-history-row-{idx}"))
                .w_full()
                .px(10.0)
                .py(7.0)
                .gap(10.0)
                .center_y()
                .radius(RADIUS_SM)
                .hover_fill(t.box_hover_bg)
                .hover_motion(HOVER_IN, HOVER_OUT)
                .cursor(Cursor::Pointer)
                .on_press(move |s: &mut AppState| {
                    dismiss_dialog(s);
                    s.set_tab(SidebarTab::History);
                    s.select_commit(sha.clone(), false, false);
                    s.active_commit_file = Some(target_path.clone());
                })
                .child(theme::avatar_badge_themed(
                    &commit.author_name,
                    20.0,
                    t.dark,
                ))
                .child(
                    col()
                        .grow(1.0)
                        .min_w(0.0)
                        .gap(1.0)
                        .child(
                            text(commit.summary.clone())
                                .font(FONT_UI_MEDIUM)
                                .color(t.text)
                                .truncate(),
                        )
                        .child(
                            text(format!("{} · {when}", commit.author_name))
                                .font(FONT_SM)
                                .color(t.text_muted)
                                .truncate(),
                        ),
                )
                .child(
                    row()
                        .h(20.0)
                        .px(6.0)
                        .shrink_by(0.0)
                        .center()
                        .radius(RADIUS_SM)
                        .fill(t.badge_bg)
                        .child(
                            text(commit.short_sha.clone())
                                .font(FONT_MONO_SM)
                                .color(t.text_secondary),
                        ),
                );
            list = list.child(item);
        }
        body = body.child(list);
    }

    dialog_card(t, "dialog-file-history", "File History", 640.0)
        .child(body)
        .child(dialog_footer(t).child(close_button(t)))
}

fn command_log_dialog(s: &AppState, t: &GitTheme) -> El {
    let mut body = dialog_body().child(dialog_subtitle(
        t,
        "Recent Git subprocesses executed by Graft (newest first).",
    ));

    if s.command_logs.is_empty() {
        body = body.child(empty_list_box(t, "No git commands recorded yet."));
    } else {
        let mut list = col().w_full().max_h(420.0).gap(6.0).scroll(ScrollSpec {
            stick_bottom: false,
        });
        for entry in &s.command_logs {
            let ok = entry.exit_code == 0;
            let (status_label, status_fg, status_bg) = if ok {
                ("ok".to_string(), t.success, t.success_bg)
            } else {
                (format!("exit {}", entry.exit_code), t.danger, t.danger_bg)
            };
            let copy_payload = if entry.stderr.trim().is_empty() {
                entry.command.clone()
            } else {
                format!("{}\n{}", entry.command, entry.stderr)
            };

            let mut header = row()
                .w_full()
                .gap(8.0)
                .center_y()
                .child(
                    row()
                        .h(18.0)
                        .px(6.0)
                        .shrink_by(0.0)
                        .center()
                        .radius(9.0)
                        .fill(status_bg)
                        .child(text(status_label).font(FONT_SM_SEMIBOLD).color(status_fg)),
                )
                .child(
                    text(entry.command.clone())
                        .font(FONT_MONO_SM)
                        .color(t.text)
                        .grow(1.0)
                        .min_w(0.0)
                        .wrap()
                        .selectable(true),
                );
            if !entry.repo_name.is_empty() {
                header = header.child(
                    row()
                        .h(18.0)
                        .px(6.0)
                        .shrink_by(0.0)
                        .center()
                        .radius(RADIUS_SM)
                        .fill(t.badge_bg)
                        .child(
                            text(entry.repo_name.clone())
                                .font(FONT_SM)
                                .color(t.text_secondary),
                        ),
                );
            }
            header = header
                .child(
                    text(format!("{} ms", entry.duration_ms))
                        .font(FONT_SM_NUM)
                        .color(t.text_muted)
                        .shrink_by(0.0),
                )
                .child(mini_button(
                    t,
                    format!("cmdlog-copy-{}", entry.id),
                    "Copy",
                    false,
                    move |s: &mut AppState| {
                        s.copy_text(copy_payload.clone(), "Copied command");
                    },
                ));

            let mut card = col()
                .key(format!("cmdlog-row-{}", entry.id))
                .w_full()
                .px(10.0)
                .py(8.0)
                .gap(6.0)
                .radius(RADIUS_SM)
                .fill(t.box_alt_bg)
                .border(1.0, if ok { t.border_muted } else { t.danger_border })
                .child(header);

            if !entry.stderr.trim().is_empty() {
                card = card.child(
                    col()
                        .w_full()
                        .px(8.0)
                        .py(6.0)
                        .radius(RADIUS_SM)
                        .fill(t.danger_bg)
                        .border(1.0, t.danger_border)
                        .child(
                            text(entry.stderr.trim().to_string())
                                .font(FONT_MONO_SM)
                                .color(t.danger)
                                .wrap()
                                .selectable(true),
                        ),
                );
            }

            list = list.child(card);
        }
        body = body.child(list);
    }

    dialog_card(t, "dialog-command-log", "Git Command Log", 720.0)
        .child(body)
        .child(
            dialog_footer(t)
                .child(theme::secondary_button(
                    t,
                    "cmdlog-clear",
                    "Clear",
                    !s.command_logs.is_empty(),
                    |s: &mut AppState, _| {
                        s.send_bg(BgCommand::ClearCommandLogs);
                    },
                ))
                .child(theme::secondary_button(
                    t,
                    "cmdlog-refresh",
                    "Refresh",
                    true,
                    |s: &mut AppState, _| {
                        s.send_bg(BgCommand::LoadCommandLogs);
                    },
                ))
                .child(theme::primary_button(
                    t,
                    "cmdlog-close",
                    "Close",
                    true,
                    |s: &mut AppState, _| dismiss_dialog(s),
                )),
        )
}
