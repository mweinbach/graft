//! Exact 50px GitHub Desktop top toolbar:
//! Current Repository | Worktree (when present) | Current Branch + PR/CI | Fetch/Pull/Push/Publish,
//! plus the app's quick actions. The window's own controls live in the 28px titlebar strip above
//! it (macOS traffic lights, Rune's Windows caption buttons) or in the native frame (Linux), so
//! the toolbar starts flush at the window's left edge.

use crate::git::CheckStatus;
use crate::git::history::format_timestamp;
use crate::git::persist;
use rune::{Cursor, Cx, El, Icon, PointerPress, Tx, col, el, icon, row, text};

use crate::icons;
use crate::state::{
    AppState, BgCommand, ContextMenuAction, ContextMenuItem, ContextMenuState, Dialog, DragState,
    Foldout, SettingsTab,
};
use crate::theme::{
    self, CONTROL_HEIGHT, FONT_SM, FONT_SM_NUM, FONT_UI_SEMIBOLD, FONT_XS, GitTheme, HOVER_IN,
    HOVER_OUT, RADIUS, SPACING, TOOLBAR_HEIGHT,
};

/// Narrowest the repository segment gets before the sidebar divider stops lining up with it.
const REPO_BUTTON_MIN_W: f32 = 120.0;
/// GitHub Desktop's worktree dropdown, branch dropdown (widened to fit the PR badge) and
/// push/pull button plus its dropdown arrow, sized to avoid unnecessary truncation at 1280px
/// while shrinking cleanly down to 900px.
pub const WORKTREE_BUTTON_W: f32 = 165.0;
const WORKTREE_BUTTON_MIN_W: f32 = 104.0;
pub const BRANCH_BUTTON_W: f32 = 285.0;
const BRANCH_BUTTON_MIN_W: f32 = 132.0;
const SYNC_BUTTON_W: f32 = 235.0;
const SYNC_BUTTON_MIN_W: f32 = 112.0;
const SYNC_ARROW_W: f32 = 34.0;
const ICON_BUTTON_SIZE: f32 = 30.0;

/// Width of the repository segment: it starts flush at the window's left edge and ends exactly
/// at the sidebar's right edge, so the sidebar divider runs straight up through the toolbar.
/// The titlebar inset is ignored: the window's controls sit in the titlebar strip above.
pub fn repo_button_width(s: &AppState, _inset: f32) -> f32 {
    s.sidebar_width.max(REPO_BUTTON_MIN_W)
}

/// Whether the toolbar shows the worktree segment (a repository with linked worktrees).
pub fn shows_worktrees(s: &AppState) -> bool {
    s.worktrees.len() > 1
}

/// Left edge and width of the toolbar segment a foldout hangs from. Queries the live laid-out
/// rect so foldouts stay aligned when segments shrink, falling back to nominal widths on frame 0.
pub fn segment_frame(s: &AppState, cx: &Cx<AppState>, foldout: Foldout) -> (f32, f32) {
    let repo_w = repo_button_width(s, 0.0);
    let worktree_w = if shows_worktrees(s) {
        WORKTREE_BUTTON_W
    } else {
        0.0
    };
    match foldout {
        Foldout::None => (0.0, 0.0),
        Foldout::Repositories => cx
            .layout("toolbar-repository")
            .map(|r| (r[0], r[2]))
            .unwrap_or((0.0, repo_w)),
        Foldout::Worktrees if shows_worktrees(s) => cx
            .layout("toolbar-worktree")
            .map(|r| (r[0], r[2]))
            .unwrap_or((repo_w, WORKTREE_BUTTON_W)),
        Foldout::Worktrees => (0.0, 0.0),
        Foldout::Branches => cx
            .layout("toolbar-branch")
            .map(|r| (r[0], r[2]))
            .unwrap_or((repo_w + worktree_w, BRANCH_BUTTON_W)),
    }
}

/// The network action the right-hand split button performs in its current state.
#[derive(Clone, Copy)]
enum SyncAction {
    PublishRepository,
    PublishBranch,
    Pull,
    Push,
    Fetch,
}

impl SyncAction {
    fn current(s: &AppState) -> Self {
        let Some(repo) = s.selected_repo() else {
            return Self::Fetch;
        };
        if repo.remote_url.is_none() {
            return Self::PublishRepository;
        }
        if s.status.is_detached || s.status.is_unborn || s.status.current_branch.is_none() {
            return Self::Fetch;
        }
        if s.status.upstream.is_none() {
            return Self::PublishBranch;
        }
        if s.status.ahead_behind.behind > 0 {
            Self::Pull
        } else if s.status.ahead_behind.ahead > 0 {
            Self::Push
        } else {
            Self::Fetch
        }
    }

    fn title(self) -> &'static str {
        match self {
            Self::PublishRepository => "Publish repository",
            Self::PublishBranch => "Publish branch",
            Self::Pull => "Pull origin",
            Self::Push => "Push origin",
            Self::Fetch => "Fetch origin",
        }
    }

    fn glyph(self) -> &'static Icon {
        match self {
            Self::PublishRepository | Self::PublishBranch => &icons::CLOUD_UPLOAD,
            Self::Pull => &icons::ARROW_DOWN,
            Self::Push => &icons::ARROW_UP,
            Self::Fetch => &icons::SYNC,
        }
    }

    fn shows_counts(self) -> bool {
        matches!(self, Self::Pull | Self::Push)
    }

    fn shows_last_fetched(self) -> bool {
        matches!(self, Self::Pull | Self::Push | Self::Fetch)
    }
}

pub fn view(s: &AppState, t: &GitTheme, cx: &Cx<AppState>) -> El {
    // The window's controls sit in the titlebar strip above the toolbar (or the native frame),
    // so "Current repository" starts flush at x = 0 across the full sidebar width.
    let repo = s.selected_repo();
    let repo_active = s.foldout == Foldout::Repositories;
    let repo_glyph = if repo.is_some_and(|r| r.is_private) {
        &icons::LOCK
    } else if repo.is_some_and(|r| r.is_fork) {
        &icons::REPO_FORKED
    } else if repo.is_some_and(|r| r.is_origin()) {
        &icons::ORIGIN
    } else {
        &icons::REPO
    };

    let window_w = cx
        .layout_size("window")
        .or_else(|| cx.layout_size("graft-root"))
        .map(|sz| sz[0])
        .unwrap_or(1280.0);
    let compact = window_w < 1100.0;
    let repo_w = repo_button_width(s, 0.0);
    let shrink_repo = compact || repo_w + 720.0 > window_w;

    let mut repo_button = toolbar_button(t, "toolbar-repository", repo_w, repo_active);
    repo_button = if shrink_repo {
        repo_button.min_w(160.0).shrink()
    } else {
        repo_button.shrink_by(0.0)
    }
    .on_press(|s: &mut AppState| s.toggle_foldout(Foldout::Repositories))
    .on_secondary_press(|s: &mut AppState, press: PointerPress, _tx: &mut Tx| {
        if let Some(menu) = repository_menu(s, press.x, press.y) {
            s.context_menu = Some(menu);
        }
    })
    .child(segment_icon(t, repo_glyph, repo_active))
    .child(toolbar_text(
        t,
        "Current Repository",
        repo.map(|r| r.display_name()).unwrap_or_default(),
        repo_active,
    ))
    .child(chevron(t, repo_active));

    let worktree_button = shows_worktrees(s).then(|| {
        let active = s.foldout == Foldout::Worktrees;
        toolbar_button(t, "toolbar-worktree", WORKTREE_BUTTON_W, active)
            .min_w(WORKTREE_BUTTON_MIN_W)
            .shrink()
            .on_press(|s: &mut AppState| s.toggle_foldout(Foldout::Worktrees))
            .child(segment_icon(t, &icons::WORKTREE, active))
            .child(toolbar_text(
                t,
                "Current Worktree",
                active_worktree_name(s),
                active,
            ))
            .child(chevron(t, active))
    });

    let has_repo = repo.is_some();
    let branch_active = has_repo && s.foldout == Foldout::Branches;
    let branch_drag_target = matches!(
        &s.drag,
        DragState::HistoryCommits {
            hover_branch_target: true,
            ..
        }
    );
    let mut branch_button = if has_repo {
        toolbar_button(t, "toolbar-branch", BRANCH_BUTTON_W, branch_active)
            .on_press(|s: &mut AppState| s.toggle_foldout(Foldout::Branches))
    } else {
        toolbar_segment(t, "toolbar-branch", BRANCH_BUTTON_W, false).opacity(0.45)
    }
    .min_w(BRANCH_BUTTON_MIN_W)
    .shrink()
    .child(segment_icon(t, &icons::GIT_BRANCH, branch_active))
    .child(toolbar_text(
        t,
        "Current Branch",
        if has_repo {
            s.current_branch_name()
        } else {
            ""
        },
        branch_active,
    ));
    if let Some(pr) = s.active_pr() {
        branch_button = branch_button.child(pr_pill(t, pr.number, pr.ci_status, branch_active));
    }
    branch_button = branch_button.child(chevron(t, branch_active));
    if branch_drag_target {
        branch_button = branch_button
            .fill(t.accent.mix(t.toolbar_bg, 0.82))
            .border(1.0, t.accent);
    }

    let mut bar = row()
        .key("toolbar")
        .w_full()
        .h(TOOLBAR_HEIGHT)
        .min_w(0.0)
        .fill(t.toolbar_bg)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.toolbar_border)
        .child(repo_button);
    if let Some(worktree_button) = worktree_button {
        bar = bar.child(worktree_button);
    }
    bar.child(branch_button)
        .child(sync_button(s, t))
        .child(sync_arrow(s, t, cx))
        .child(
            row()
                .key("toolbar-drag-spacer")
                .h_full()
                .grow(1.0)
                .min_w(0.0)
                .window_drag(),
        )
        .child(right_actions(s, t, compact))
        .pr(8.0)
}

fn sync_button(s: &AppState, t: &GitTheme) -> El {
    let action = SyncAction::current(s);
    let progress = s.progress.as_ref();
    let glyph = if progress.is_some() {
        &icons::SYNC
    } else {
        action.glyph()
    };
    let title = progress
        .map(|p| p.title.clone())
        .unwrap_or_else(|| action.title().to_string());
    let description = match progress {
        Some(p) if !p.description.is_empty() => Some(p.description.clone()),
        Some(_) => None,
        None if action.shows_last_fetched() => last_fetched(s),
        None => None,
    };

    let mut sync_text = col().grow(1.0).min_w(0.0).child(
        text(title.clone())
            .font(FONT_UI_SEMIBOLD)
            .color(t.toolbar_text)
            .truncate(),
    );
    if let Some(description) = description {
        sync_text = sync_text.child(
            text(description)
                .font(FONT_SM)
                .color(t.toolbar_secondary)
                .truncate(),
        );
    }
    let mut content = row()
        .key("toolbar-sync-content")
        .w_full()
        .grow(1.0)
        .min_w(0.0)
        .px(SPACING)
        .gap(SPACING)
        .center_y()
        .child(icon(glyph, 16.0).color(t.toolbar_text))
        .child(sync_text);
    if progress.is_none() && action.shows_counts() {
        content = content.child(ahead_behind_badge(
            t,
            s.status.ahead_behind.ahead,
            s.status.ahead_behind.behind,
        ));
    }

    let mut button = col()
        .key("toolbar-sync")
        .label(title.clone())
        .h_full()
        .w(SYNC_BUTTON_W)
        .min_w(SYNC_BUTTON_MIN_W)
        .shrink()
        .border_sides([0.0, 1.0, 0.0, 0.0], t.toolbar_border)
        .fill(t.toolbar_bg)
        .hover_motion(HOVER_IN, HOVER_OUT)
        .child(content);
    if let Some(progress) = progress {
        let fraction = progress.fraction.unwrap_or(0.5).clamp(0.0, 1.0);
        button = button.child(
            el().key("toolbar-sync-progress")
                .h(2.0)
                .w_frac(fraction)
                .fill(t.accent)
                .motion(crate::theme::SPRING_PANEL),
        );
    } else if s.selected_repo().is_some_and(|r| !r.missing) {
        button = button
            .cursor(Cursor::Pointer)
            .hover_fill(t.toolbar_hover_bg)
            .press_fill(t.toolbar_hover_bg.mix(t.toolbar_text, 0.08))
            .on_press(move |s: &mut AppState| perform(s, action));
    } else {
        button = button.opacity(0.45);
    }
    button
}

fn sync_arrow(s: &AppState, t: &GitTheme, cx: &Cx<AppState>) -> El {
    let anchor = cx.layout("toolbar-sync-menu");
    let mut button = row()
        .key("toolbar-sync-menu")
        .role("button")
        .label("Sync options")
        .h_full()
        .w(SYNC_ARROW_W)
        .shrink_by(0.0)
        .center()
        .border_sides([0.0, 1.0, 0.0, 0.0], t.toolbar_border)
        .fill(t.toolbar_bg)
        .hover_motion(HOVER_IN, HOVER_OUT)
        .child(icon(&icons::CHEVRON_DOWN, 12.0).color(t.toolbar_secondary));
    if s.selected_repo().is_some() {
        button = button
            .hover_fill(t.toolbar_hover_bg)
            .press_fill(t.toolbar_hover_bg.mix(t.toolbar_text, 0.08))
            .cursor(Cursor::Pointer)
            .on_press(move |s: &mut AppState, tx: &mut Tx| {
                let (x, y) = if let Some(r) = anchor {
                    ((r[0] + r[2] - 200.0).max(8.0), r[1] + r[3] + 2.0)
                } else if let Some(point) = tx.press_point() {
                    (point.window_x, point.window_y)
                } else {
                    return;
                };
                let menu = sync_menu(s, x, y);
                s.foldout = Foldout::None;
                s.context_menu = Some(menu);
            });
    } else {
        button = button.opacity(0.45);
    }
    button
}

fn command_palette_pill(t: &GitTheme) -> El {
    let shortcut = if theme::mac_keys() { "⌘K" } else { "Ctrl+K" };
    let keycap = row()
        .h(18.0)
        .min_w(18.0)
        .px(4.0)
        .center()
        .radius(theme::RADIUS_SM)
        .fill(t.toolbar_bg)
        .border(1.0, t.toolbar_text.alpha(0.16))
        .child(text(shortcut).font(FONT_SM_NUM).color(t.toolbar_secondary));
    row()
        .key("toolbar-command-palette")
        .role("button")
        .label("Commands")
        .h(CONTROL_HEIGHT)
        .pl(8.0)
        .pr(4.0)
        .gap(6.0)
        .mr(4.0)
        .center_y()
        .radius(RADIUS)
        .fill(t.toolbar_badge_bg.mix(t.toolbar_bg, 0.45))
        .border(1.0, t.toolbar_text.alpha(0.14))
        .hover_fill(t.toolbar_hover_bg)
        .press_fill(t.toolbar_hover_bg.mix(t.toolbar_text, 0.08))
        .hover_motion(HOVER_IN, HOVER_OUT)
        .press_scale(0.98)
        .cursor(Cursor::Pointer)
        .on_press(|s: &mut AppState| s.toggle_command_palette())
        .child(icon(&icons::SEARCH, 13.0).color(t.toolbar_secondary))
        .child(text("Commands").font(FONT_SM).color(t.toolbar_secondary))
        .child(keycap)
}

fn right_actions(s: &AppState, t: &GitTheme, compact: bool) -> El {
    let has_present_repo = s.selected_repo().is_some_and(|r| !r.missing);
    let can_open_editor = has_present_repo && s.selected_editor().is_some();
    let can_open_terminal = has_present_repo && s.selected_shell().is_some();
    let palette_trigger = if compact {
        quick_action(
            t,
            "toolbar-command-palette",
            "Command Palette",
            &icons::SEARCH,
        )
        .on_press(|s: &mut AppState| s.toggle_command_palette())
    } else {
        command_palette_pill(t)
    };
    let open_editor = if can_open_editor {
        quick_action(
            t,
            "toolbar-open-editor",
            "Open in External Editor",
            &icons::CODE,
        )
        .on_press(|s: &mut AppState| {
            if s.selected_repo().is_some_and(|r| !r.missing)
                && let Some(path) = s.active_repo_path()
            {
                s.open_path_in_editor(&path);
            }
        })
    } else {
        quick_action_disabled(
            t,
            "toolbar-open-editor",
            "Open in External Editor",
            &icons::CODE,
        )
    };
    let open_terminal = if can_open_terminal {
        quick_action(
            t,
            "toolbar-open-terminal",
            "Open in Terminal",
            &icons::TERMINAL,
        )
        .on_press(|s: &mut AppState| open_in_terminal(s))
    } else {
        quick_action_disabled(
            t,
            "toolbar-open-terminal",
            "Open in Terminal",
            &icons::TERMINAL,
        )
    };
    row()
        .key("toolbar-right-actions")
        .h_full()
        .shrink_by(0.0)
        .gap(2.0)
        .center_y()
        .child(palette_trigger)
        .child(
            quick_action(t, "toolbar-command-log", "Git Command Log", &icons::LOG).on_press(
                |s: &mut AppState| {
                    s.execute_context_action(ContextMenuAction::OpenCommandLog);
                },
            ),
        )
        .child(open_editor)
        .child(open_terminal)
        .child(
            quick_action(t, "toolbar-settings", "Preferences", &icons::GEAR).on_press(
                |s: &mut AppState| {
                    s.open_preferences(SettingsTab::Accounts);
                },
            ),
        )
}

/// A toolbar segment: full height, 10px padding, a 1px divider on its right edge. The open
/// segment takes the foldout's own fill so it reads as one surface with the panel below it.
fn toolbar_segment(t: &GitTheme, key: &str, width: f32, active: bool) -> El {
    row()
        .key(key)
        .h_full()
        .w(width)
        .min_w(0.0)
        .px(SPACING)
        .gap(SPACING)
        .center_y()
        .border_sides([0.0, 1.0, 0.0, 0.0], t.toolbar_border)
        .fill(if active {
            t.toolbar_active_bg
        } else {
            t.toolbar_bg
        })
}

fn toolbar_button(t: &GitTheme, key: &str, width: f32, active: bool) -> El {
    let mut button = toolbar_segment(t, key, width, active)
        .hover_motion(HOVER_IN, HOVER_OUT)
        .cursor(Cursor::Pointer);
    if !active {
        button = button
            .hover_fill(t.toolbar_hover_bg)
            .press_fill(t.toolbar_hover_bg.mix(t.toolbar_text, 0.08));
    }
    button
}

fn segment_icon(t: &GitTheme, glyph: &'static Icon, active: bool) -> El {
    icon(glyph, 16.0).color(if active {
        t.toolbar_active_text
    } else {
        t.toolbar_text
    })
}

fn chevron(t: &GitTheme, active: bool) -> El {
    icon(&icons::CHEVRON_DOWN, 12.0).color(if active {
        t.toolbar_active_text
    } else {
        t.toolbar_secondary
    })
}

fn toolbar_text(t: &GitTheme, label: &str, value: &str, active: bool) -> El {
    col()
        .grow(1.0)
        .min_w(0.0)
        .child(
            text(label)
                .font(FONT_SM)
                .color(if active {
                    t.text_secondary
                } else {
                    t.toolbar_secondary
                })
                .truncate(),
        )
        .child(
            text(value)
                .font(FONT_UI_SEMIBOLD)
                .color(if active {
                    t.toolbar_active_text
                } else {
                    t.toolbar_text
                })
                .truncate(),
        )
}

fn quick_action(t: &GitTheme, key: &str, label: &str, glyph: &'static Icon) -> El {
    el().key(key)
        .role("button")
        .label(label.to_string())
        .size(ICON_BUTTON_SIZE, ICON_BUTTON_SIZE)
        .center()
        .radius(RADIUS)
        .hover_fill(t.toolbar_hover_bg)
        .press_fill(t.toolbar_hover_bg.mix(t.toolbar_text, 0.08))
        .hover_motion(HOVER_IN, HOVER_OUT)
        .press_scale(0.96)
        .cursor(Cursor::Pointer)
        .child(
            icon(glyph, 16.0)
                .color(t.toolbar_secondary)
                .group_color(t.toolbar_text),
        )
        .hover_group()
}

fn quick_action_disabled(t: &GitTheme, key: &str, label: &str, glyph: &'static Icon) -> El {
    el().key(key)
        .role("button")
        .label(label.to_string())
        .size(ICON_BUTTON_SIZE, ICON_BUTTON_SIZE)
        .center()
        .radius(RADIUS)
        .opacity(0.45)
        .child(icon(glyph, 16.0).color(t.toolbar_secondary))
}

/// GitHub Desktop's PR badge: #number with the combined CI status, opening the checks popover.
fn pr_pill(t: &GitTheme, number: u64, status: Option<CheckStatus>, active: bool) -> El {
    let pill_bg = if active {
        t.badge_bg
    } else {
        t.toolbar_badge_bg
    };
    let pill_ink = if active { t.text } else { t.toolbar_text };
    let mut pill = row()
        .key("toolbar-pr")
        .role("button")
        .label(format!("Pull Request #{number}"))
        .h(20.0)
        .shrink_by(0.0)
        .px(6.0)
        .gap(4.0)
        .center_y()
        .radius(10.0)
        .fill(pill_bg)
        .cursor(Cursor::Pointer)
        .hover_motion(HOVER_IN, HOVER_OUT)
        .hover_fill(pill_bg.mix(pill_ink, 0.08))
        .on_press(move |s: &mut AppState| {
            s.foldout = Foldout::None;
            s.dialog = Dialog::PrChecks { pr_number: number };
        })
        .child(text(format!("#{number}")).font(FONT_SM_NUM).color(pill_ink));
    if let Some(status) = status {
        pill = pill.child(icon(t.check_icon(status), 12.0).color(t.check_color(status)));
    }
    pill
}

/// GitHub Desktop's ahead/behind pill: 13px tall, semicircle ends, tabular counts.
fn ahead_behind_badge(t: &GitTheme, ahead: u32, behind: u32) -> El {
    let mut badge = row()
        .h(16.0)
        .px(6.0)
        .gap(5.0)
        .center()
        .radius(8.0)
        .fill(t.toolbar_badge_bg);
    for (count, arrow) in [(behind, &icons::ARROW_DOWN), (ahead, &icons::ARROW_UP)] {
        if count > 0 {
            badge = badge.child(
                row()
                    .gap(2.0)
                    .center_y()
                    .child(text(count.to_string()).font(FONT_XS).color(t.toolbar_text))
                    .child(icon(arrow, 10.0).color(t.toolbar_text)),
            );
        }
    }
    badge
}

fn active_worktree_name(s: &AppState) -> &str {
    s.active_worktree_path
        .as_ref()
        .and_then(|path| s.worktrees.iter().find(|w| w.path == *path))
        .or_else(|| s.worktrees.iter().find(|w| w.is_main))
        .or_else(|| s.worktrees.first())
        .map(|w| w.name.as_str())
        .unwrap_or_default()
}

fn last_fetched(s: &AppState) -> Option<String> {
    let repo = s.selected_repo()?;
    match repo.last_fetched_epoch {
        Some(epoch) => Some(format!("Last fetched {}", format_timestamp(epoch, false))),
        None => Some("Never fetched".to_string()),
    }
}

/// Opens GitHub Desktop's Publish Repository dialog for the selected repository: fresh fields,
/// the name seeded with the repository's folder name, and private by default.
pub fn open_publish_repository(s: &mut AppState) {
    let name = s
        .selected_repo()
        .map(|r| r.name.clone())
        .unwrap_or_default();
    let account_idx = s
        .account_for_selected_repo()
        .and_then(|acc| s.store.accounts.iter().position(|a| a.id == acc.id))
        .unwrap_or(0);
    s.clear_modal_fields();
    s.modal_field_1.replace_text(name);
    s.foldout = Foldout::None;
    s.context_menu = None;
    s.dialog = Dialog::PublishRepository {
        private: true,
        account_idx,
    };
}

/// Whether creating a pull request is available for the currently selected repository and branch.
pub(crate) fn can_create_pr(s: &AppState) -> bool {
    s.selected_repo().is_some_and(|r| {
        !r.missing
            && r.github_owner_repo().is_some()
            && !s.status.is_detached
            && !s.status.is_unborn
            && s.status
                .current_branch
                .as_deref()
                .is_some_and(|b| b != r.default_branch)
    })
}

/// Opens the active repository in the configured external shell, showing a toast if none is set.
pub(crate) fn open_in_terminal(s: &mut AppState) {
    if s.selected_repo().is_none_or(|r| r.missing) {
        return;
    }
    let Some(path) = s.active_repo_path() else {
        return;
    };
    let Some(shell) = s.selected_shell().cloned() else {
        s.push_toast(
            "No shell configured. Choose one in Preferences → Integrations.",
            true,
        );
        return;
    };
    if let Err(err) = persist::open_in_shell(&shell, &path) {
        s.push_toast(format!("Couldn't open {}: {err}", shell.name), true);
    }
}

/// Repository › Push (⌘P): publishes a repository without a remote, sets the upstream of a
/// branch without one, and pushes otherwise.
pub fn push_or_publish(s: &mut AppState) {
    if s.progress.is_some() {
        return;
    }
    let Some(repo) = s.selected_repo() else {
        return;
    };
    if repo.missing {
        return;
    }
    if repo.remote_url.is_none() {
        open_publish_repository(s);
        return;
    }
    if s.status.is_detached || s.status.is_unborn {
        return;
    }
    let Some(branch) = s.status.current_branch.clone() else {
        return;
    };
    if let Some(repo_path) = s.active_repo_path() {
        let set_upstream = s.status.upstream.is_none();
        if s.try_send_bg(BgCommand::Push {
            repo_path,
            branch: branch.clone(),
            set_upstream,
            force_with_lease: false,
        })
        .is_some()
        {
            s.progress = Some(crate::git::GitProgress {
                title: if set_upstream {
                    "Publishing branch…".into()
                } else {
                    "Pushing origin…".into()
                },
                description: branch,
                fraction: None,
            });
        }
    }
}

fn perform(s: &mut AppState, action: SyncAction) {
    if s.progress.is_some() || s.selected_repo().is_none_or(|r| r.missing) {
        return;
    }
    match action {
        SyncAction::PublishRepository => open_publish_repository(s),
        SyncAction::PublishBranch | SyncAction::Push => {
            if s.status.is_detached || s.status.is_unborn {
                return;
            }
            let Some(branch) = s.status.current_branch.clone() else {
                return;
            };
            if let Some(repo_path) = s.active_repo_path() {
                let publish = matches!(action, SyncAction::PublishBranch);
                if s.try_send_bg(BgCommand::Push {
                    repo_path,
                    branch: branch.clone(),
                    set_upstream: publish,
                    force_with_lease: false,
                })
                .is_some()
                {
                    s.progress = Some(crate::git::GitProgress {
                        title: if publish {
                            "Publishing branch…".into()
                        } else {
                            "Pushing origin…".into()
                        },
                        description: branch,
                        fraction: None,
                    });
                }
            }
        }
        SyncAction::Pull => s.execute_context_action(ContextMenuAction::PullOrigin),
        SyncAction::Fetch => s.execute_context_action(ContextMenuAction::FetchOrigin),
    }
}

fn repository_menu(s: &AppState, x: f32, y: f32) -> Option<ContextMenuState> {
    let repo = s.selected_repo()?;
    let id = repo.id.clone();
    let has_alias = repo.alias.is_some();
    let has_forge = repo.github_owner_repo().is_some();
    let forge_name = repo.forge_name();
    let is_origin = repo.is_origin();
    let is_inbound_mirror = repo.is_origin_inbound_mirror();
    let missing = repo.missing;
    let idle = s.progress.is_none();
    let editor = s.selected_editor().map(|e| e.name.clone());
    let shell = s.selected_shell().map(|e| e.name.clone());

    let mut items = vec![
        menu_item(
            if has_alias {
                "Change Alias…"
            } else {
                "Create Alias…"
            },
            true,
            false,
            ContextMenuAction::RenameRepoAlias(id.clone()),
        ),
        menu_item(
            "Repository Settings…",
            !missing,
            false,
            ContextMenuAction::OpenRepositorySettings(id.clone()),
        ),
        menu_item(
            "New Worktree…",
            !missing,
            false,
            ContextMenuAction::NewWorktreeForRepo(id.clone()),
        ),
        ContextMenuItem::Separator,
        menu_item(
            format!("View on {forge_name}"),
            has_forge,
            false,
            ContextMenuAction::ViewRepoOnGitHub,
        ),
        menu_item(
            shell
                .as_deref()
                .map(|name| format!("Open in {name}"))
                .unwrap_or_else(|| "Open in Terminal".to_string()),
            shell.is_some() && !missing,
            false,
            ContextMenuAction::OpenRepoInShell(id.clone()),
        ),
        menu_item(
            format!("Show in {}", theme::os_file_manager_name()),
            !missing,
            false,
            ContextMenuAction::RevealRepo(id.clone()),
        ),
        menu_item(
            editor
                .as_deref()
                .map(|name| format!("Open in {name}"))
                .unwrap_or_else(|| "Open in Editor".to_string()),
            editor.is_some() && !missing,
            false,
            ContextMenuAction::OpenRepoInEditor(id.clone()),
        ),
        menu_item(
            "Reflog / Recovery…",
            !missing,
            false,
            ContextMenuAction::OpenReflog,
        ),
    ];

    if is_origin {
        items.push(ContextMenuItem::Separator);
        if is_inbound_mirror {
            items.push(menu_item(
                "Origin: Sync Mirror",
                !missing && idle,
                false,
                ContextMenuAction::OriginSyncMirror,
            ));
            items.push(menu_item(
                "Origin: Push Local (origin/*)",
                !missing && idle,
                false,
                ContextMenuAction::OriginPushLocal,
            ));
        }
        items.push(menu_item(
            "Origin: Run Repo Doctor",
            !missing && idle,
            false,
            ContextMenuAction::OriginRepoDoctor,
        ));
        items.push(menu_item(
            "Origin Stack: Restack",
            !missing && idle,
            false,
            ContextMenuAction::OriginStackAction("restack"),
        ));
        items.push(menu_item(
            "Origin Stack: Push",
            !missing && idle,
            false,
            ContextMenuAction::OriginStackAction("push"),
        ));
        items.push(menu_item(
            "Origin Stack: Sync",
            !missing && idle,
            false,
            ContextMenuAction::OriginStackAction("sync"),
        ));
    }

    items.push(ContextMenuItem::Separator);
    items.push(menu_item(
        "Remove Repository",
        true,
        true,
        ContextMenuAction::RemoveRepo(id),
    ));

    Some(ContextMenuState { x, y, items })
}

fn sync_menu(s: &AppState, x: f32, y: f32) -> ContextMenuState {
    let repo = s.selected_repo();
    let has_remote = repo.is_some_and(|r| r.remote_url.is_some());
    let has_forge = repo.is_some_and(|r| r.github_owner_repo().is_some());
    let forge_name = repo.map(|r| r.forge_name()).unwrap_or("GitHub");
    let is_origin = repo.is_some_and(|r| r.is_origin());
    let is_inbound_mirror = repo.is_some_and(|r| r.is_origin_inbound_mirror());
    let missing = repo.is_some_and(|r| r.missing);
    let idle = s.progress.is_none();
    let can_sync_remote = has_remote && idle && !missing;
    let can_force_push = can_sync_remote
        && s.status.upstream.is_some()
        && s.status.current_branch.is_some()
        && !s.status.is_detached
        && !s.status.is_unborn;
    let can_create_pr = self::can_create_pr(s);

    let mut items = vec![
        menu_item(
            "Fetch origin",
            can_sync_remote,
            false,
            ContextMenuAction::FetchOrigin,
        ),
        menu_item(
            "Pull origin",
            can_sync_remote,
            false,
            ContextMenuAction::PullOrigin,
        ),
        menu_item(
            "Pull origin with rebase",
            can_sync_remote,
            false,
            ContextMenuAction::PullRebaseOrigin,
        ),
        menu_item(
            "Force push origin",
            can_force_push,
            false,
            ContextMenuAction::ForcePushOrigin,
        ),
        ContextMenuItem::Separator,
        menu_item(
            format!("View on {forge_name}"),
            has_forge,
            false,
            ContextMenuAction::ViewRepoOnGitHub,
        ),
    ];

    if !is_origin {
        items.push(menu_item(
            "Create Issue on GitHub",
            has_forge,
            false,
            ContextMenuAction::CreateIssueOnGitHub,
        ));
    }

    if is_origin {
        items.push(ContextMenuItem::Separator);
        if is_inbound_mirror {
            items.push(menu_item(
                "Origin: Sync Mirror",
                !missing && idle,
                false,
                ContextMenuAction::OriginSyncMirror,
            ));
            items.push(menu_item(
                "Origin: Push Local (origin/*)",
                !missing && idle,
                false,
                ContextMenuAction::OriginPushLocal,
            ));
        }
        items.push(menu_item(
            "Origin: Run Repo Doctor",
            !missing && idle,
            false,
            ContextMenuAction::OriginRepoDoctor,
        ));
        items.push(menu_item(
            "Origin Stack: Restack",
            !missing && idle,
            false,
            ContextMenuAction::OriginStackAction("restack"),
        ));
        items.push(menu_item(
            "Origin Stack: Push",
            !missing && idle,
            false,
            ContextMenuAction::OriginStackAction("push"),
        ));
        items.push(menu_item(
            "Origin Stack: Sync",
            !missing && idle,
            false,
            ContextMenuAction::OriginStackAction("sync"),
        ));
    }

    items.push(ContextMenuItem::Separator);
    items.push(menu_item(
        "Create Pull Request…",
        can_create_pr,
        false,
        ContextMenuAction::OpenCreatePrDialog,
    ));
    items.push(menu_item(
        "Git Command Log…",
        true,
        false,
        ContextMenuAction::OpenCommandLog,
    ));

    ContextMenuState { x, y, items }
}

fn menu_item(
    label: impl Into<String>,
    enabled: bool,
    danger: bool,
    action: ContextMenuAction,
) -> ContextMenuItem {
    ContextMenuItem::Action {
        label: label.into(),
        shortcut: None,
        danger,
        enabled,
        action,
    }
}
