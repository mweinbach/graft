//! Non-modal overlays: top status banners, context menu, and toast notification stack.

use crate::git::*;
use rune::{
    Align, Color, Cursor, El, Icon, ScrollSpec, Side, Transition, col, el, icon, row, text,
};

use super::h_divider_keyed;
use crate::icons;
use crate::state::{AppState, Banner, BgCommand, ContextMenuAction, ContextMenuItem, Dialog};
use crate::theme::{
    self, FONT_SM, FONT_SM_MEDIUM, FONT_SM_NUM, FONT_UI, FONT_UI_MEDIUM, FONT_UI_SEMIBOLD,
    GitTheme, HOVER_IN, HOVER_OUT, RADIUS_SM, SPRING_POPOVER,
};

struct BannerTone {
    bg: Color,
    accent: Color,
    border: Color,
}

fn banner_button(
    t: &GitTheme,
    key: &str,
    label: &str,
    border: Color,
    enabled: bool,
    on_press: impl Fn(&mut AppState, &mut rune::Tx) + 'static,
) -> El {
    let mut button = row()
        .key(key)
        .h(24.0)
        .px(10.0)
        .shrink_by(0.0)
        .center()
        .radius(RADIUS_SM)
        .fill(Color::TRANSPARENT)
        .border(1.0, border)
        .hover_motion(HOVER_IN, HOVER_OUT)
        .child(text(label).font(FONT_UI_MEDIUM).color(t.text).truncate());
    if enabled {
        button = button
            .cursor(Cursor::Pointer)
            .hover_fill(t.text.alpha(0.08))
            .press_scale(0.98)
            .on_press(on_press);
    } else {
        button = button.opacity(0.45);
    }
    button
}

fn banner_close_button(t: &GitTheme, key: &str) -> El {
    row()
        .key(key)
        .role("button")
        .label("Dismiss")
        .size(24.0, 24.0)
        .shrink_by(0.0)
        .center()
        .radius(RADIUS_SM)
        .cursor(Cursor::Pointer)
        .hover_fill(t.text.alpha(0.08))
        .hover_motion(HOVER_IN, HOVER_OUT)
        .on_press(|s: &mut AppState| s.banner = Banner::None)
        .child(icon(&icons::X, 14.0).color(t.text_secondary))
}

fn banner_info(t: &GitTheme, title: &str, subtitle: Option<&str>) -> El {
    let mut info = col()
        .grow(1.0)
        .min_w(0.0)
        .gap(1.0)
        .child(text(title).font(FONT_UI_SEMIBOLD).color(t.text).wrap());
    if let Some(subtitle) = subtitle {
        info = info.child(text(subtitle).font(FONT_SM).color(t.text_secondary).wrap());
    }
    info
}

fn banner_row(key: &str, tone: BannerTone, glyph: &'static Icon, info: El, actions: El) -> El {
    row()
        .key(key)
        .w_full()
        .min_h(44.0)
        .px(14.0)
        .py(6.0)
        .gap(10.0)
        .center_y()
        .fill(tone.bg)
        .border_sides([0.0, 0.0, 1.0, 0.0], tone.border)
        .child(icon(glyph, 16.0).color(tone.accent).shrink_by(0.0))
        .child(info)
        .child(actions)
}

/// Top banner below the toolbar: in-progress operation, rejected push, or an action result.
pub fn banner_view(s: &AppState, t: &GitTheme) -> Option<El> {
    match &s.banner {
        Banner::None => None,
        Banner::OperationInProgress {
            title,
            subtitle,
            conflict_count,
        } => {
            let op = s.status.operation.clone();
            let has_op = !matches!(op, RepoOperationState::None);
            let is_bisecting = matches!(s.status.operation, RepoOperationState::Bisecting);
            let live_conflicts = if *conflict_count > 0 {
                *conflict_count
            } else {
                s.status
                    .files
                    .iter()
                    .filter(|f| f.status == FileStatusKind::Conflicted)
                    .count()
            };
            let can_mutate = has_op
                && !is_bisecting
                && s.active_repo_path().is_some()
                && s.selected_repo().is_some_and(|r| !r.missing)
                && s.progress.is_none();
            let continue_op = op.clone();
            let abort_op = op;
            Some(banner_row(
                "banner-operation",
                BannerTone {
                    bg: t.warning_bg,
                    accent: t.warning,
                    border: t.warning_border,
                },
                &icons::ALERT,
                banner_info(t, title.as_str(), Some(subtitle.as_str())),
                row()
                    .gap(6.0)
                    .flex_wrap()
                    .child(banner_button(
                        t,
                        "banner-resolve",
                        "Resolve Conflicts",
                        t.warning_border,
                        live_conflicts > 0,
                        |s: &mut AppState, _| {
                            s.diff_options_open = false;
                            s.dialog = Dialog::MergeConflicts;
                        },
                    ))
                    .child(banner_button(
                        t,
                        "banner-continue",
                        "Continue",
                        t.warning_border,
                        can_mutate && live_conflicts == 0,
                        move |s: &mut AppState, _| {
                            if can_mutate
                                && !matches!(
                                    s.status.operation,
                                    RepoOperationState::None | RepoOperationState::Bisecting
                                )
                                && s.selected_repo().is_some_and(|r| !r.missing)
                                && s.progress.is_none()
                                && let Some(repo_path) = s.active_repo_path()
                            {
                                s.send_bg(BgCommand::ContinueOp {
                                    repo_path,
                                    op: continue_op.clone(),
                                });
                            }
                        },
                    ))
                    .child(banner_button(
                        t,
                        "banner-abort",
                        "Abort",
                        t.warning_border,
                        can_mutate,
                        move |s: &mut AppState, _| {
                            if can_mutate
                                && !matches!(
                                    s.status.operation,
                                    RepoOperationState::None | RepoOperationState::Bisecting
                                )
                                && s.selected_repo().is_some_and(|r| !r.missing)
                                && s.progress.is_none()
                                && let Some(repo_path) = s.active_repo_path()
                            {
                                s.send_bg(BgCommand::AbortOp {
                                    repo_path,
                                    op: abort_op.clone(),
                                });
                            }
                        },
                    )),
            ))
        }
        Banner::PushRejected { branch } => {
            let subtitle =
                format!("The remote contains work on {branch} that you do not have locally.");
            let remote = s
                .status
                .upstream
                .as_deref()
                .and_then(|u| u.split_once('/').map(|(r, _)| r))
                .filter(|r| !r.is_empty())
                .unwrap_or("origin");
            let pull_label = format!("Pull {remote}");
            let can_pull = s.active_repo_path().is_some()
                && s.selected_repo().is_some_and(|r| !r.missing)
                && s.progress.is_none();
            Some(banner_row(
                "banner-push-rejected",
                BannerTone {
                    bg: t.warning_bg,
                    accent: t.warning,
                    border: t.warning_border,
                },
                &icons::ALERT,
                banner_info(t, "Push rejected", Some(subtitle.as_str())),
                row()
                    .gap(6.0)
                    .flex_wrap()
                    .child(banner_button(
                        t,
                        "banner-pull",
                        &pull_label,
                        t.warning_border,
                        can_pull,
                        |s: &mut AppState, _| {
                            s.execute_context_action(ContextMenuAction::PullOrigin);
                        },
                    ))
                    .child(banner_close_button(t, "banner-push-close")),
            ))
        }
        Banner::Success { message } => Some(banner_row(
            "banner-success",
            BannerTone {
                bg: t.success_bg,
                accent: t.success,
                border: t.success_border,
            },
            &icons::CHECK,
            banner_info(t, message.as_str(), None),
            row().child(banner_close_button(t, "banner-success-close")),
        )),
        Banner::Error { message } => Some(banner_row(
            "banner-error",
            BannerTone {
                bg: t.danger_bg,
                accent: t.danger,
                border: t.danger_border,
            },
            &icons::ALERT,
            banner_info(t, message.as_str(), None),
            row().child(banner_close_button(t, "banner-error-close")),
        )),
    }
}

/// In-window context menu, opened at the pointer and dismissed from anywhere outside. It hangs
/// from a zero-size anchor at the pointer, so Rune flips it above the pointer near the window's
/// bottom edge and keeps it inside the window on both axes.
pub fn context_menu_overlay(s: &AppState, t: &GitTheme) -> Option<El> {
    let menu = s.context_menu.as_ref().filter(|m| !m.items.is_empty())?;
    let anchor = "context-menu-anchor";
    let panel = col()
        .key("context-menu")
        .role("menu")
        .modal(true, |s: &mut AppState| s.context_menu = None)
        .on_escape(|s: &mut AppState, _| s.context_menu = None)
        .anchored_fit(anchor, Side::Bottom, Align::Start, 0.0)
        .min_w(220.0)
        .max_w(320.0)
        .min_h(0.0)
        .padding(4.0)
        .fill(t.raised_bg)
        .radius(8.0)
        .transition(crate::theme::crisp_transition(
            Transition::offset(0.0, -3.0).combined(Transition::opacity()),
        ))
        .transition_motion(SPRING_POPOVER, SPRING_POPOVER);
    let mut items = col().w_full().min_h(0.0).shrink().scroll(ScrollSpec {
        stick_bottom: false,
    });
    for (index, item) in menu.items.iter().enumerate() {
        match item {
            ContextMenuItem::Separator => {
                items = items.child(h_divider_keyed(t, &format!("context-separator-{index}")));
            }
            ContextMenuItem::Action {
                label,
                shortcut,
                danger,
                enabled,
                action,
            } => {
                let action = action.clone();
                let color = if *danger { t.danger } else { t.text };
                let mut entry = row()
                    .key(format!("context-item-{index}"))
                    .w_full()
                    .h(26.0)
                    .px(8.0)
                    .gap(16.0)
                    .center_y()
                    .radius(RADIUS_SM)
                    .child(
                        text(label.clone())
                            .font(FONT_UI)
                            .color(color)
                            .group_color(t.text_on_accent)
                            .grow(1.0)
                            .min_w(0.0)
                            .truncate(),
                    );
                if let Some(shortcut) = shortcut {
                    entry = entry.child(
                        text(shortcut.clone())
                            .font(FONT_SM_NUM)
                            .color(t.text_muted)
                            .group_color(t.text_on_accent)
                            .shrink_by(0.0),
                    );
                }
                if *enabled {
                    entry = entry
                        .hover_group()
                        .hover_fill(t.accent)
                        .hover_motion(HOVER_IN, HOVER_OUT)
                        .cursor(Cursor::Pointer)
                        .on_press(move |s: &mut AppState| s.execute_context_action(action.clone()));
                } else {
                    entry = entry.opacity(0.45);
                }
                items = items.child(entry);
            }
        }
    }
    let panel = theme::floating(t, panel).child(items);
    Some(
        el().key("context-menu-layer")
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .child(
                el().key(anchor)
                    .absolute(menu.x, menu.y)
                    .size(0.0, 0.0)
                    .unmirrored()
                    .a11y_hidden(),
            )
            .child(panel),
    )
}

/// Bottom-right stack of flat toasts, each counting down with a hairline progress bar.
pub fn toast_overlay(s: &AppState, t: &GitTheme) -> Option<El> {
    if s.toasts.is_empty() {
        return None;
    }
    let mut stack = col()
        .key("toast-stack")
        .pin(None, None, Some(16.0), Some(16.0))
        .items_end()
        .gap(8.0);
    for toast in &s.toasts {
        let id = toast.id;
        let accent = if toast.is_error { t.danger } else { t.success };
        let glyph = if toast.is_error {
            &icons::ALERT
        } else {
            &icons::CHECK
        };
        let remaining = ((toast.expires_at - s.clock_secs) / 4.0).clamp(0.0, 1.0) as f32;
        let mut content = row()
            .w_full()
            .padding(10.0)
            .px(12.0)
            .gap(8.0)
            .items_start()
            .child(icon(glyph, 14.0).color(accent))
            .child(
                text(toast.message.as_str())
                    .font(FONT_UI)
                    .color(t.text)
                    .wrap()
                    .grow(1.0)
                    .min_w(0.0),
            );
        if toast.is_error {
            let err_msg = toast.message.clone();
            let toast_action = |key: String, label: &str| {
                row()
                    .key(key)
                    .h(20.0)
                    .px(6.0)
                    .shrink_by(0.0)
                    .center()
                    .radius(RADIUS_SM)
                    .fill(t.box_alt_bg)
                    .border(1.0, t.border_muted)
                    .hover_fill(t.box_hover_bg)
                    .hover_motion(HOVER_IN, HOVER_OUT)
                    .cursor(Cursor::Pointer)
                    .child(
                        text(label.to_string())
                            .font(FONT_SM_MEDIUM)
                            .color(t.text_secondary),
                    )
            };
            content = content.child(
                row()
                    .gap(4.0)
                    .shrink_by(0.0)
                    .child(toast_action(format!("toast-copy-{id}"), "Copy").on_press(
                        move |s: &mut AppState| {
                            s.copy_text(err_msg.clone(), "Copied error");
                        },
                    ))
                    .child(toast_action(format!("toast-log-{id}"), "Log").on_press(
                        |s: &mut AppState| {
                            s.diff_options_open = false;
                            s.execute_context_action(ContextMenuAction::OpenCommandLog);
                        },
                    )),
            );
        }
        stack = stack.child(theme::floating(
            t,
            col()
                .key(format!("toast-{id}"))
                .w(if toast.is_error { 340.0 } else { 300.0 })
                .fill(t.raised_bg)
                .radius(8.0)
                .transition(Transition::offset(0.0, 8.0).combined(Transition::opacity()))
                .transition_motion(SPRING_POPOVER, SPRING_POPOVER)
                .cursor(Cursor::Pointer)
                .on_press(move |s: &mut AppState| s.toasts.retain(|n| n.id != id))
                .child(content)
                .child(
                    row()
                        .w_full()
                        .h(2.0)
                        .px(8.0)
                        .mb(3.0)
                        .child(el().h(2.0).radius(1.0).w_frac(remaining).fill(accent)),
                ),
        ));
    }
    Some(stack)
}
