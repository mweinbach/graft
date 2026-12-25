//! Pull request CI checks dialog.

use crate::git::*;
use rune::{Cursor, El, ScrollSpec, col, el, icon, row, text};

use super::{close_button, dialog_body, dialog_card, dialog_footer, dialog_subtitle, hint_text};
use crate::icons;
use crate::state::{AppState, BgCommand, open_external_url};
use crate::theme::{
    self, FONT_SM, FONT_SM_NUM, FONT_UI, GitTheme, HOVER_IN, HOVER_OUT, RADIUS, RADIUS_SM,
};

fn can_mutate_checks(s: &AppState) -> bool {
    s.selected_repo().is_some_and(|r| !r.missing) && s.progress.is_none()
}

pub(super) fn pr_checks(s: &AppState, t: &GitTheme, pr_number: u64) -> El {
    let Some(pr) = s.pull_requests.iter().find(|p| p.number == pr_number) else {
        return dialog_card(t, "dialog-checks", "Checks", 520.0)
            .child(dialog_body().child(hint_text(
                t,
                format!("Pull request #{pr_number} was not found."),
            )))
            .child(dialog_footer(t).child(close_button(t)));
    };

    let mut passed = 0usize;
    let mut failed = 0usize;
    let mut pending = 0usize;
    let mut cancelled = 0usize;
    for check in &pr.checks {
        match check.status {
            CheckStatus::Success => passed += 1,
            CheckStatus::Failure => failed += 1,
            CheckStatus::Pending => pending += 1,
            CheckStatus::Cancelled => cancelled += 1,
            CheckStatus::Neutral | CheckStatus::Skipped => {}
        }
    }

    let account = s.account_for_selected_repo().cloned();
    let is_origin = account.as_ref().is_some_and(|a| a.is_origin());
    let repo_ready = can_mutate_checks(s);
    let target = s.selected_repo().and_then(|r| {
        r.github_owner_repo()
            .map(|(owner, name)| (owner.to_string(), name.to_string()))
    });

    let mut list = col()
        .w_full()
        .max_h(280.0)
        .padding(4.0)
        .gap(1.0)
        .radius(RADIUS)
        .fill(t.box_alt_bg)
        .box_shadow(rune::Shadow {
            spread: 1.0,
            color: t.border_muted,
            ..Default::default()
        })
        .scroll(ScrollSpec {
            stick_bottom: false,
        });
    if pr.checks.is_empty() {
        list = list.child(
            text("No checks have run for this pull request.")
                .font(FONT_UI)
                .color(t.text_muted)
                .padding(8.0),
        );
    }
    for check in &pr.checks {
        let mut info_row = row()
            .grow(1.0)
            .min_w(0.0)
            .min_h(34.0)
            .px(8.0)
            .py(4.0)
            .gap(8.0)
            .center_y()
            .radius(RADIUS_SM)
            .child(icon(t.check_icon(check.status), 14.0).color(t.check_color(check.status)))
            .child(
                col()
                    .grow(1.0)
                    .min_w(0.0)
                    .gap(1.0)
                    .child(
                        text(check.name.as_str())
                            .font(FONT_UI)
                            .color(t.text)
                            .truncate(),
                    )
                    .child(
                        text(check.app_name.as_str())
                            .font(FONT_SM)
                            .color(t.text_secondary)
                            .truncate(),
                    ),
            );
        if let Some(secs) = check.duration_secs {
            info_row = info_row.child(
                text(format_duration(secs))
                    .font(FONT_SM_NUM)
                    .color(t.text_muted),
            );
        }
        if let Some(url) = check.details_url.as_deref().map(str::trim)
            && (url
                .get(..8)
                .is_some_and(|p| p.eq_ignore_ascii_case("https://"))
                || url
                    .get(..7)
                    .is_some_and(|p| p.eq_ignore_ascii_case("http://")))
        {
            let url = url.to_string();
            info_row = info_row
                .role("button")
                .label(format!("Open {}", check.name))
                .cursor(Cursor::Pointer)
                .hover_fill(t.box_hover_bg)
                .hover_motion(HOVER_IN, HOVER_OUT)
                .on_press(move |_: &mut AppState| open_external_url(&url))
                .child(icon(&icons::LINK_EXTERNAL, 12.0).color(t.text_muted));
        }
        let mut check_row = row()
            .key(format!("check-{}", check.id))
            .w_full()
            .gap(6.0)
            .center_y()
            .child(info_row);
        if is_origin
            && check.is_rerequestable
            && let (Some(ext_id), Some(acc), Some((owner, repo))) =
                (check.external_id.clone(), account.clone(), target.clone())
        {
            let mut rerun_btn = row()
                .key(format!("check-rerun-{}", check.id))
                .role("button")
                .label(format!("Re-run {}", check.name))
                .h(22.0)
                .px(7.0)
                .mr(4.0)
                .shrink_by(0.0)
                .center()
                .radius(RADIUS_SM)
                .fill(t.box_alt_bg)
                .border(1.0, t.border_muted)
                .child(text("Re-run").font(FONT_SM).color(t.text_secondary));
            if repo_ready {
                rerun_btn = rerun_btn
                    .hover_fill(t.box_hover_bg)
                    .hover_motion(HOVER_IN, HOVER_OUT)
                    .cursor(Cursor::Pointer)
                    .on_press(move |s: &mut AppState| {
                        if !can_mutate_checks(s) {
                            return;
                        }
                        s.send_bg(BgCommand::RerunCheckRun {
                            account: acc.clone(),
                            owner: owner.clone(),
                            repo: repo.clone(),
                            check_run_id: ext_id.clone(),
                        });
                    });
            } else {
                rerun_btn = rerun_btn.opacity(0.5).disabled(true);
            }
            check_row = check_row.child(rerun_btn);
        }
        list = list.child(check_row);
    }

    let mut header = col()
        .w_full()
        .gap(6.0)
        .child(dialog_subtitle(t, pr.title.as_str()));
    if !pr.checks.is_empty() {
        let mut summary = row().w_full().gap(12.0).center_y();
        if passed > 0 {
            summary = summary.child(summary_count(
                t,
                CheckStatus::Success,
                format!("{passed} passed"),
            ));
        }
        if failed > 0 {
            summary = summary.child(summary_count(
                t,
                CheckStatus::Failure,
                format!("{failed} failed"),
            ));
        }
        if pending > 0 {
            summary = summary.child(summary_count(
                t,
                CheckStatus::Pending,
                format!("{pending} pending"),
            ));
        }
        if cancelled > 0 {
            summary = summary.child(summary_count(
                t,
                CheckStatus::Cancelled,
                format!("{cancelled} cancelled"),
            ));
        }
        if passed == 0 && failed == 0 && pending == 0 && cancelled == 0 {
            summary = summary.child(
                text(format!(
                    "{} check{}",
                    pr.checks.len(),
                    if pr.checks.len() == 1 { "" } else { "s" }
                ))
                .font(FONT_SM_NUM)
                .color(t.text_muted),
            );
        }
        header = header.child(summary);
    }

    let body = dialog_body().child(header).child(list);
    let title = format!("Checks for #{pr_number}");
    if pr.checks.is_empty() {
        return dialog_card(t, "dialog-checks", &title, 520.0)
            .child(body)
            .child(
                dialog_footer(t)
                    .child(refresh_checks_button(s, t, pr))
                    .child(el().grow(1.0))
                    .child(close_button(t)),
            );
    }

    let mut run_ids: Vec<u64> = pr.checks.iter().filter_map(|c| c.workflow_run_id).collect();
    run_ids.sort_unstable();
    run_ids.dedup();
    let mut failed_run_ids: Vec<u64> = pr
        .checks
        .iter()
        .filter(|c| c.status == CheckStatus::Failure)
        .filter_map(|c| c.workflow_run_id)
        .collect();
    failed_run_ids.sort_unstable();
    failed_run_ids.dedup();

    let mut rerequestable_ids: Vec<String> = pr
        .checks
        .iter()
        .filter(|c| c.is_rerequestable)
        .filter_map(|c| c.external_id.clone())
        .collect();
    rerequestable_ids.sort();
    rerequestable_ids.dedup();
    let mut failed_rerequestable_ids: Vec<String> = pr
        .checks
        .iter()
        .filter(|c| c.status == CheckStatus::Failure && c.is_rerequestable)
        .filter_map(|c| c.external_id.clone())
        .collect();
    failed_rerequestable_ids.sort();
    failed_rerequestable_ids.dedup();

    let can_rerun = repo_ready
        && account.is_some()
        && target.is_some()
        && if is_origin {
            !rerequestable_ids.is_empty()
        } else {
            !run_ids.is_empty()
        };
    let can_rerun_failed = can_rerun
        && if is_origin {
            !failed_rerequestable_ids.is_empty()
        } else {
            !failed_run_ids.is_empty()
        };
    let failed_account = account.clone();
    let failed_target = target.clone();

    dialog_card(t, "dialog-checks", &title, 520.0)
        .child(body)
        .child(
            dialog_footer(t)
                .child(refresh_checks_button(s, t, pr))
                .child(el().grow(1.0))
                .child(close_button(t))
                .child(theme::secondary_button(
                    t,
                    "checks-rerun-failed",
                    "Re-run failed",
                    can_rerun_failed,
                    move |s: &mut AppState, _| {
                        if !can_mutate_checks(s) {
                            return;
                        }
                        let (Some(account), Some((owner, repo))) =
                            (failed_account.clone(), failed_target.clone())
                        else {
                            return;
                        };
                        if is_origin {
                            for check_run_id in &failed_rerequestable_ids {
                                s.send_bg(BgCommand::RerunCheckRun {
                                    account: account.clone(),
                                    owner: owner.clone(),
                                    repo: repo.clone(),
                                    check_run_id: check_run_id.clone(),
                                });
                            }
                        } else {
                            for run_id in &failed_run_ids {
                                s.send_bg(BgCommand::RerunWorkflow {
                                    account: account.clone(),
                                    owner: owner.clone(),
                                    repo: repo.clone(),
                                    run_id: *run_id,
                                    failed_only: true,
                                });
                            }
                        }
                    },
                ))
                .child(theme::primary_button(
                    t,
                    "checks-rerun-all",
                    "Re-run all",
                    can_rerun,
                    move |s: &mut AppState, _| {
                        if !can_mutate_checks(s) {
                            return;
                        }
                        let (Some(account), Some((owner, repo))) =
                            (account.clone(), target.clone())
                        else {
                            return;
                        };
                        if is_origin {
                            for check_run_id in &rerequestable_ids {
                                s.send_bg(BgCommand::RerunCheckRun {
                                    account: account.clone(),
                                    owner: owner.clone(),
                                    repo: repo.clone(),
                                    check_run_id: check_run_id.clone(),
                                });
                            }
                        } else {
                            for run_id in &run_ids {
                                s.send_bg(BgCommand::RerunWorkflow {
                                    account: account.clone(),
                                    owner: owner.clone(),
                                    repo: repo.clone(),
                                    run_id: *run_id,
                                    failed_only: false,
                                });
                            }
                        }
                    },
                )),
        )
}

fn summary_count(t: &GitTheme, status: CheckStatus, label: String) -> El {
    row()
        .gap(4.0)
        .center_y()
        .child(icon(t.check_icon(status), 12.0).color(t.check_color(status)))
        .child(text(label).font(FONT_SM_NUM).color(t.text_secondary))
}

/// Asks GitHub or Origin for the head commit's check runs again (the toolbar badge and this list
/// update when they arrive).
fn refresh_checks_button(s: &AppState, t: &GitTheme, pr: &PullRequest) -> El {
    let account = s.account_for_selected_repo().cloned();
    let target = s.selected_repo().and_then(|r| {
        r.github_owner_repo()
            .map(|(owner, name)| (owner.to_string(), name.to_string()))
    });
    let sha = pr.head_sha.clone();
    let enabled = account.is_some() && target.is_some();
    theme::secondary_button(
        t,
        "checks-refresh",
        "Refresh checks",
        enabled,
        move |s: &mut AppState, _| {
            let (Some(account), Some((owner, repo))) = (account.clone(), target.clone()) else {
                return;
            };
            s.send_bg(BgCommand::FetchCheckRuns {
                account,
                owner,
                repo,
                sha: sha.clone(),
            });
            s.push_toast("Refreshing checks…", false);
        },
    )
}

fn format_duration(secs: u64) -> String {
    if secs < 60 {
        format!("{secs}s")
    } else {
        format!("{}m {}s", secs / 60, secs % 60)
    }
}
