//! Slide-down foldouts hanging from their toolbar segments: Repository List (Cmd-T),
//! Worktree List, and Branches / Pull Requests (Cmd-B). Each panel starts on its segment's
//! left divider and shares the open segment's fill, so segment and panel read as one surface.

use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;
use std::str::FromStr;

use crate::git::history::format_timestamp;
use crate::git::{
    AheadBehind, Branch, BranchKind, PullRequest, RepoHost, RepoId, Repository, WorktreeInfo,
};
use rune::{
    Color, Cursor, Cx, El, Key, KeyEvent, PointerPress, ScrollSpec, Transition, Tx, col, el, icon,
    row, text,
};

use crate::icons;
use crate::state::{
    AppState, BgCommand, BranchFoldoutTab, ContextMenuAction, ContextMenuItem, ContextMenuState,
    Dialog, Foldout, MergeDialogMode,
};
use crate::theme::{
    self, CONTROL_HEIGHT, FONT_SM, FONT_SM_NUM, FONT_SM_SEMIBOLD, FONT_UI, FONT_UI_MEDIUM,
    FONT_UI_SEMIBOLD, GitTheme, HOVER_IN, HOVER_OUT, RADIUS, SPACING, SPRING_PANEL, SPRING_POPOVER,
    TAB_BAR_HEIGHT,
};
use crate::toolbar;

const TOP_BAR_HEIGHT: f32 = 46.0;
const GROUP_HEADER_HEIGHT: f32 = 26.0;
const REPO_ROW_HEIGHT: f32 = 30.0;
const BRANCH_ROW_HEIGHT: f32 = 30.0;
/// Two-line rows: 16pt title, 2pt gap, 15pt subtitle, 8pt padding above and below.
const WORKTREE_ROW_HEIGHT: f32 = 49.0;
const PR_ROW_HEIGHT: f32 = 49.0;
const FOOTER_HEIGHT: f32 = 46.0;
const REPO_PANEL_MIN_W: f32 = 280.0;
const WORKTREE_PANEL_W: f32 = 340.0;
const BRANCH_PANEL_W: f32 = 365.0;
const REPO_PANEL_MAX_H: f32 = 540.0;
const WORKTREE_PANEL_MAX_H: f32 = 460.0;
const BRANCH_PANEL_MAX_H: f32 = 560.0;
const MENU_WIDTH: f32 = 220.0;
const RECENT_BRANCH_LIMIT: usize = 5;
const EMPTY_STATE_HEIGHT: f32 = 72.0;

pub fn view(s: &AppState, t: &GitTheme, cx: &Cx<AppState>) -> Option<El> {
    if s.foldout == Foldout::None {
        return None;
    }
    // Without a second worktree there is no worktree segment for its foldout to hang from.
    if s.foldout == Foldout::Worktrees && s.worktrees.len() <= 1 {
        return None;
    }
    let (segment_x, segment_w) = toolbar::segment_frame(s, cx, s.foldout);
    let [raw_w, raw_h] = cx
        .layout_size("graft-root")
        .filter(|sz| sz[0] > 0.0 && sz[1] > 0.0)
        .unwrap_or_else(|| {
            let (w, h) = cx.window_size();
            [w, h]
        });
    let win_w = (raw_w > 0.0).then_some(raw_w);
    let avail_h = (raw_h > 0.0).then_some((raw_h - theme::top_chrome_height()).max(0.0));
    // The repository list starts at the window's edge; the others start on the divider
    // left of their segment, so their left hairline continues that divider straight down.
    let (mut x, mut panel_w) = match s.foldout {
        Foldout::None => return None,
        Foldout::Repositories => (0.0, s.sidebar_width.max(REPO_PANEL_MIN_W)),
        Foldout::Worktrees => (
            segment_x - 1.0,
            WORKTREE_PANEL_W.max(toolbar::WORKTREE_BUTTON_W + 1.0),
        ),
        Foldout::Branches => (segment_x - 1.0, branch_panel_w()),
    };
    if let Some(win_w) = win_w {
        panel_w = panel_w.min(win_w);
        x = x.min((win_w - panel_w).max(0.0)).max(0.0);
    }
    let panel = match s.foldout {
        Foldout::None => return None,
        Foldout::Repositories => repositories(s, t, panel_w, avail_h),
        Foldout::Worktrees => worktrees(s, t, panel_w, avail_h),
        Foldout::Branches => branches(s, t, panel_w, avail_h),
    };

    // A 1px bridge over the toolbar's bottom hairline under the open segment (its own right
    // divider excepted) removes the seam between the segment and the panel below it.
    let bridge = el()
        .key("foldout-bridge")
        .absolute(segment_x, -1.0)
        .w((segment_w - 1.0).max(0.0))
        .h(1.0)
        .fill(t.toolbar_active_bg);

    let is_top_modal =
        s.context_menu.as_ref().is_none_or(|m| m.items.is_empty()) && s.dialog == Dialog::None;
    let mut overlay = el()
        .key("foldout-overlay")
        .pin(
            Some(0.0),
            Some(theme::top_chrome_height()),
            Some(0.0),
            Some(0.0),
        )
        .fill(t.foldout_scrim)
        .on_press(|s: &mut AppState| {
            if s.context_menu.is_some() {
                s.context_menu = None;
            } else {
                s.foldout = Foldout::None;
            }
        })
        .role("presentation")
        .child(panel.absolute(x, 0.0))
        .child(bridge);
    if is_top_modal {
        overlay = overlay
            .modal(true, |s: &mut AppState| s.foldout = Foldout::None)
            .on_escape(|s: &mut AppState, _| s.foldout = Foldout::None);
    }
    Some(overlay)
}

/// A foldout panel: the open segment's fill, hairlines on its sides and bottom only (the top
/// is the toolbar's own hairline, bridged under the segment), and Rune's floating drop shadows
/// without their ring.
fn panel(
    t: &GitTheme,
    key: &str,
    width: f32,
    max_h: f32,
    height: f32,
    left_edge: bool,
    children: impl IntoIterator<Item = El>,
) -> El {
    let k = theme::kit(t.dark);
    // Clip inside an inner body container so fixed chrome cannot paint past a tiny `max_h`
    // while the outer frame keeps its floating drop shadows unclipped.
    let body = col()
        .w_full()
        .min_w(0.0)
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .clip_corners([0.0, 0.0, RADIUS, RADIUS])
        .children(children);
    let mut e = col()
        .key(key)
        .w(width)
        .h(height.min(max_h))
        .max_h(max_h)
        .fill(t.toolbar_active_bg)
        .border_sides([0.0, 1.0, 1.0, if left_edge { 1.0 } else { 0.0 }], t.border)
        .corners([0.0, 0.0, RADIUS, RADIUS])
        .transition(crate::theme::crisp_transition(
            Transition::offset(0.0, -4.0).combined(Transition::opacity()),
        ))
        .transition_motion(SPRING_POPOVER, SPRING_PANEL)
        .motion(SPRING_POPOVER)
        .on_key_preview(handle_foldout_key_preview)
        .key_layer(handle_foldout_key)
        // Presses on the panel's own surface must not reach the scrim underneath it.
        .on_press(|s: &mut AppState| {
            if s.context_menu.is_some() {
                s.context_menu = None;
            }
        })
        .role("group")
        .label(key.to_string())
        .child(body);
    for shadow in k.elevation.floating.iter().filter(|layer| layer.blur > 0.0) {
        e = e.box_shadow(*shadow);
    }
    e
}

fn empty_state(t: &GitTheme, key: &str, message: &str) -> El {
    row()
        .key(key)
        .w_full()
        .h(EMPTY_STATE_HEIGHT)
        .px(SPACING)
        .center()
        .child(text(message.to_string()).font(FONT_UI).color(t.text_muted))
}

fn can_mutate_repo(s: &AppState) -> bool {
    s.selected_repo().is_some_and(|r| !r.missing) && s.progress.is_none()
}

fn ordered_repos(s: &AppState) -> Vec<(String, Vec<&Repository>)> {
    let query = s.repo_filter.text.trim().to_lowercase();
    let mut by_group: BTreeMap<String, Vec<&Repository>> = BTreeMap::new();
    for repo in &s.store.repositories {
        if !query.is_empty() {
            let name = repo.display_name().to_lowercase();
            let path = repo.path.to_string_lossy().to_lowercase();
            if !name.contains(&query) && !path.contains(&query) {
                continue;
            }
        }
        by_group.entry(repo.group_name()).or_default().push(repo);
    }

    // GitHub.com first, enterprise hosts alphabetically, and local repositories last.
    let other = by_group.remove("Other");
    let mut ordered: Vec<(String, Vec<&Repository>)> = Vec::new();
    if let Some(group) = by_group.remove("GitHub.com") {
        ordered.push(("GitHub.com".to_string(), group));
    }
    ordered.extend(by_group);
    if let Some(group) = other {
        ordered.push(("Other".to_string(), group));
    }
    ordered
}

fn filtered_worktrees(s: &AppState) -> Vec<&WorktreeInfo> {
    let query = s.worktree_filter.text.trim().to_lowercase();
    s.worktrees
        .iter()
        .filter(|wt| {
            if query.is_empty() {
                return true;
            }
            let path = wt.path.to_string_lossy().to_lowercase();
            let branch = wt.branch.as_deref().unwrap_or_default().to_lowercase();
            wt.name.to_lowercase().contains(&query)
                || path.contains(&query)
                || branch.contains(&query)
        })
        .collect()
}

/// Remote-tracking branch names (e.g. `origin/main`) that are already tracked by a local branch.
pub(crate) fn tracked_remote_upstreams(branches: &[Branch]) -> HashSet<&str> {
    branches
        .iter()
        .filter(|b| b.kind == BranchKind::Local)
        .filter_map(|b| b.upstream.as_deref())
        .collect()
}

fn ordered_branches(s: &AppState) -> (Vec<&Branch>, Vec<&Branch>, Vec<&Branch>) {
    let query = s.branch_filter.text.trim().to_lowercase();
    let tracked = tracked_remote_upstreams(&s.branches);
    let mut defaults = Vec::new();
    let mut recent = Vec::new();
    let mut other = Vec::new();
    for branch in &s.branches {
        if branch.kind == BranchKind::Remote && tracked.contains(branch.name.as_str()) {
            continue;
        }
        if !query.is_empty()
            && !branch.short_name.to_lowercase().contains(&query)
            && !branch.name.to_lowercase().contains(&query)
        {
            continue;
        }
        if branch.is_default {
            defaults.push(branch);
        } else if branch.kind == BranchKind::Local {
            recent.push(branch);
        } else {
            other.push(branch);
        }
    }
    recent.sort_by_key(|branch| std::cmp::Reverse(branch.tip_timestamp));
    if recent.len() > RECENT_BRANCH_LIMIT {
        other.extend(recent.drain(RECENT_BRANCH_LIMIT..));
    }
    other.sort_by(|a, b| a.name.cmp(&b.name));
    (defaults, recent, other)
}

fn filtered_pull_requests(s: &AppState) -> Vec<&PullRequest> {
    let query = s.pr_filter.text.trim().to_lowercase();
    s.pull_requests
        .iter()
        .filter(|pr| {
            query.is_empty()
                || pr.title.to_lowercase().contains(&query)
                || pr.author_login.to_lowercase().contains(&query)
                || pr.head_ref.to_lowercase().contains(&query)
        })
        .collect()
}

fn foldout_item_count(s: &AppState) -> usize {
    match s.foldout {
        Foldout::None => 0,
        Foldout::Repositories => ordered_repos(s).iter().map(|(_, rs)| rs.len()).sum(),
        Foldout::Worktrees => filtered_worktrees(s).len(),
        Foldout::Branches => match s.branch_foldout_tab {
            BranchFoldoutTab::Branches => {
                let (d, r, o) = ordered_branches(s);
                d.len() + r.len() + o.len()
            }
            BranchFoldoutTab::PullRequests => filtered_pull_requests(s).len(),
        },
    }
}

fn handle_foldout_key_preview(s: &mut AppState, key: &KeyEvent, _tx: &mut Tx) -> bool {
    if s.context_menu.as_ref().is_some_and(|m| !m.items.is_empty())
        || s.dialog != Dialog::None
        || key.mods != Default::default()
    {
        return false;
    }
    match &key.key {
        Key::Escape => {
            s.foldout = Foldout::None;
            true
        }
        Key::Down => {
            let count = foldout_item_count(s);
            if count > 0 {
                let cur = s.foldout_selected_index.min(count - 1);
                s.foldout_selected_index = (cur + 1) % count;
            }
            true
        }
        Key::Up => {
            let count = foldout_item_count(s);
            if count > 0 {
                let cur = s.foldout_selected_index.min(count - 1);
                s.foldout_selected_index = if cur == 0 { count - 1 } else { cur - 1 };
            }
            true
        }
        _ => false,
    }
}

fn handle_foldout_key(s: &mut AppState, key: &KeyEvent, tx: &mut Tx) -> bool {
    if s.context_menu.as_ref().is_some_and(|m| !m.items.is_empty()) || s.dialog != Dialog::None {
        return false;
    }
    if key.key == Key::Enter && key.mods == Default::default() {
        activate_selected_foldout_item(s);
        return true;
    }
    handle_foldout_key_preview(s, key, tx)
}

fn activate_selected_foldout_item(s: &mut AppState) {
    let idx = s.foldout_selected_index;
    match s.foldout {
        Foldout::None => {}
        Foldout::Repositories => {
            let repo_id = {
                let ordered = ordered_repos(s);
                let flat: Vec<RepoId> = ordered
                    .into_iter()
                    .flat_map(|(_, repos)| repos.into_iter().map(|r| r.id.clone()))
                    .collect();
                flat.get(idx.min(flat.len().saturating_sub(1))).cloned()
            };
            if let Some(id) = repo_id {
                s.select_repository(id);
            }
        }
        Foldout::Worktrees => {
            let target = {
                let list = filtered_worktrees(s);
                list.get(idx.min(list.len().saturating_sub(1))).map(|wt| {
                    (
                        wt.path.clone(),
                        wt.name.clone(),
                        wt.missing || wt.is_prunable,
                    )
                })
            };
            if let Some((path, name, stale)) = target {
                if stale {
                    if can_mutate_repo(s) {
                        s.foldout = Foldout::None;
                        s.dialog = Dialog::DeleteWorktree {
                            path,
                            name,
                            force: true,
                        };
                    }
                } else {
                    s.switch_worktree(path);
                }
            }
        }
        Foldout::Branches => match s.branch_foldout_tab {
            BranchFoldoutTab::Branches => {
                let target = {
                    let (d, r, o) = ordered_branches(s);
                    let flat: Vec<(String, bool, bool)> = d
                        .into_iter()
                        .chain(r)
                        .chain(o)
                        .map(|b| (b.name.clone(), b.kind == BranchKind::Remote, b.is_head))
                        .collect();
                    flat.get(idx.min(flat.len().saturating_sub(1))).cloned()
                };
                if let Some((name, is_remote, is_head)) = target {
                    if is_head {
                        s.foldout = Foldout::None;
                    } else if can_mutate_repo(s) {
                        s.execute_context_action(ContextMenuAction::SwitchBranch(name, is_remote));
                    }
                }
            }
            BranchFoldoutTab::PullRequests => {
                if !can_mutate_repo(s) {
                    return;
                }
                let target = {
                    let list = filtered_pull_requests(s);
                    list.get(idx.min(list.len().saturating_sub(1))).map(|pr| {
                        (
                            pr.number,
                            pr.head_ref.clone(),
                            pr.head_sha.clone(),
                            pr.head_repo_clone_url.clone(),
                        )
                    })
                };
                if let Some((number, head_ref, head_sha, head_repo_clone_url)) = target {
                    s.execute_context_action(ContextMenuAction::CheckoutPullRequest {
                        number,
                        head_ref,
                        head_sha,
                        head_repo_clone_url,
                    });
                }
            }
        },
    }
}

fn scroll_list(key: &str, height: f32, rows: Vec<El>) -> El {
    col()
        .key(key)
        .w_full()
        .h(height.max(0.0))
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .children(rows)
}

/// Filter field plus an optional trailing action button, GitHub Desktop's foldout header row.
fn top_bar(t: &GitTheme, key: &str, field: El, action: Option<El>) -> El {
    let mut bar = row()
        .key(key)
        .w_full()
        .h(TOP_BAR_HEIGHT)
        .px(SPACING)
        .gap(8.0)
        .center_y()
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border)
        .child(field.grow(1.0).min_w(0.0));
    if let Some(action) = action {
        bar = bar.child(action);
    }
    bar
}

/// Selection- and keyboard-highlight-aware list row background.
fn list_row(t: &GitTheme, key: String, height: f32, selected: bool, kbd_selected: bool) -> El {
    row()
        .key(key)
        .w_full()
        .h(height)
        .px(SPACING)
        .gap(8.0)
        .center_y()
        .fill(if selected {
            t.box_selected_bg
        } else if kbd_selected {
            t.hover_overlay
        } else {
            Color::TRANSPARENT
        })
        .hover_fill(if selected {
            t.box_selected_bg
        } else {
            t.hover_overlay
        })
        .hover_motion(HOVER_IN, HOVER_OUT)
}

fn repositories(s: &AppState, t: &GitTheme, width: f32, avail_h: Option<f32>) -> El {
    let query_empty = s.repo_filter.text.trim().is_empty();
    let ordered = ordered_repos(s);
    let total_repos: usize = ordered.iter().map(|(_, rs)| rs.len()).sum();
    let active_kbd = s.foldout_selected_index.min(total_repos.saturating_sub(1));

    let mut rows = Vec::new();
    let mut content_h;
    if total_repos == 0 {
        rows.push(empty_state(
            t,
            "repo-foldout-empty",
            if query_empty {
                "No repositories yet"
            } else {
                "No matching repositories"
            },
        ));
        content_h = EMPTY_STATE_HEIGHT;
    } else {
        content_h = 0.0;
        let mut flat_idx = 0usize;
        for (group, repos) in ordered {
            rows.push(group_header(t, &format!("repo-group-{group}"), &group));
            content_h += GROUP_HEADER_HEIGHT;
            for repo in repos {
                rows.push(repo_row(s, t, repo, flat_idx == active_kbd));
                flat_idx += 1;
                content_h += REPO_ROW_HEIGHT;
            }
        }
        content_h += 6.0;
    }
    let max_h = avail_h.map_or(REPO_PANEL_MAX_H, |h| REPO_PANEL_MAX_H.min(h));
    let list_h = content_h.min((max_h - TOP_BAR_HEIGHT).max(0.0));

    let add_menu = vec![
        menu_action(
            "Clone repository…",
            ContextMenuAction::OpenCloneDialog,
            true,
            false,
        ),
        menu_action(
            "Create new repository…",
            ContextMenuAction::OpenCreateRepoDialog,
            true,
            false,
        ),
        menu_action(
            "Add existing repository…",
            ContextMenuAction::OpenAddLocalDialog,
            true,
            false,
        ),
    ];
    let menu_x = (width - MENU_WIDTH - SPACING).max(0.0);
    let add = dropdown_button(t, "repo-foldout-add", "Add", move |s: &mut AppState| {
        s.context_menu = Some(ContextMenuState {
            x: menu_x,
            y: theme::top_chrome_height() + TOP_BAR_HEIGHT - 6.0,
            items: add_menu.clone(),
        });
    });
    let filter = theme::input_box_autofocus(
        t,
        "repo-foldout-filter",
        &s.repo_filter,
        "Filter",
        |s: &mut AppState| &mut s.repo_filter,
    );

    panel(
        t,
        "repo-foldout",
        width,
        max_h,
        TOP_BAR_HEIGHT + list_h,
        false,
        [
            top_bar(t, "repo-foldout-top", filter, Some(add)),
            scroll_list("repo-foldout-list", list_h, rows).pb(6.0),
        ],
    )
}

/// A secondary button with a trailing chevron, opening a menu.
fn dropdown_button(
    t: &GitTheme,
    key: &str,
    label: &str,
    on_press: impl Fn(&mut AppState) + 'static,
) -> El {
    let k = theme::kit(t.dark);
    let b = row()
        .key(key)
        .h(CONTROL_HEIGHT)
        .pl(10.0)
        .pr(7.0)
        .gap(5.0)
        .center()
        .radius(RADIUS)
        .fill(t.secondary_btn_bg)
        .cursor(Cursor::Pointer)
        .hover_fill(t.secondary_btn_hover_bg)
        .hover_motion(HOVER_IN, HOVER_OUT)
        .press_scale(0.98)
        .on_press(on_press)
        .child(text(label.to_string()).font(FONT_UI_MEDIUM).color(t.text))
        .child(icon(&icons::CHEVRON_DOWN, 10.0).color(t.text_secondary));
    k.elevate(b, &k.elevation.button_neutral)
}

fn repo_row(s: &AppState, t: &GitTheme, repo: &Repository, kbd_selected: bool) -> El {
    let selected = s.store.selected_repo_id.as_ref() == Some(&repo.id);
    let open_id = repo.id.clone();
    let menu_id = repo.id.clone();
    let glyph = if repo.is_private {
        &icons::LOCK
    } else if repo.is_fork {
        &icons::REPO_FORKED
    } else if repo.is_origin() {
        &icons::ORIGIN
    } else {
        &icons::REPO
    };

    let mut r = list_row(
        t,
        format!("repo-row-{}", repo.id.0),
        REPO_ROW_HEIGHT,
        selected,
        kbd_selected,
    )
    .cursor(Cursor::Pointer)
    .on_press(move |s: &mut AppState| s.select_repository(open_id.clone()))
    .on_secondary_press(move |s: &mut AppState, press: PointerPress, _tx: &mut Tx| {
        let items = repo_menu(s, menu_id.clone());
        s.context_menu = Some(ContextMenuState {
            x: press.x,
            y: press.y,
            items,
        });
    })
    .child(icon(glyph, 16.0).color(if repo.missing {
        t.text_muted
    } else {
        t.text_secondary
    }))
    .child(
        text(repo.display_name())
            .font(if selected { FONT_UI_SEMIBOLD } else { FONT_UI })
            .color(if repo.missing { t.text_muted } else { t.text })
            .truncate()
            .grow(1.0)
            .min_w(0.0),
    );

    if repo.is_origin_inbound_mirror() {
        r = r.child(muted_pill(t, "mirror".to_string()));
    }
    if repo.missing {
        r = r.child(icon(&icons::ALERT, 12.0).color(t.warning));
    } else {
        if let Some(counts) = ahead_behind(
            t,
            AheadBehind {
                ahead: repo.cached_ahead,
                behind: repo.cached_behind,
            },
        ) {
            r = r.child(counts);
        }
        if repo.cached_dirty {
            r = r.child(el().size(6.0, 6.0).radius(3.0).fill(t.status_modified));
        }
    }
    r
}

fn repo_menu(s: &AppState, id: RepoId) -> Vec<ContextMenuItem> {
    let editor = s.selected_editor();
    let shell = s.selected_shell();
    let missing = s
        .store
        .repositories
        .iter()
        .find(|r| r.id == id)
        .is_none_or(|r| r.missing);
    vec![
        menu_action(
            &editor
                .map(|e| format!("Open in {}", e.name))
                .unwrap_or_else(|| "Open in editor".to_string()),
            ContextMenuAction::OpenRepoInEditor(id.clone()),
            !missing && editor.is_some(),
            false,
        ),
        menu_action(
            &shell
                .map(|e| format!("Open in {}", e.name))
                .unwrap_or_else(|| "Open in shell".to_string()),
            ContextMenuAction::OpenRepoInShell(id.clone()),
            !missing && shell.is_some(),
            false,
        ),
        menu_action(
            &format!("Show in {}", theme::os_file_manager_name()),
            ContextMenuAction::RevealRepo(id.clone()),
            !missing,
            false,
        ),
        ContextMenuItem::Separator,
        menu_action(
            "Rename repository…",
            ContextMenuAction::RenameRepoAlias(id.clone()),
            true,
            false,
        ),
        menu_action(
            "Repository Settings…",
            ContextMenuAction::OpenRepositorySettings(id.clone()),
            true,
            false,
        ),
        menu_action(
            "New worktree…",
            ContextMenuAction::NewWorktreeForRepo(id.clone()),
            !missing,
            false,
        ),
        ContextMenuItem::Separator,
        menu_action(
            "Remove repository…",
            ContextMenuAction::RemoveRepo(id),
            true,
            true,
        ),
    ]
}

fn worktrees(s: &AppState, t: &GitTheme, width: f32, avail_h: Option<f32>) -> El {
    let worktrees = filtered_worktrees(s);
    let active_kbd = s
        .foldout_selected_index
        .min(worktrees.len().saturating_sub(1));

    let (rows, content_h) = if worktrees.is_empty() {
        (
            vec![empty_state(
                t,
                "worktree-foldout-empty",
                "No matching worktrees",
            )],
            EMPTY_STATE_HEIGHT,
        )
    } else {
        let len = worktrees.len();
        let rows = worktrees
            .into_iter()
            .enumerate()
            .map(|(idx, wt)| worktree_row(s, t, wt, idx == active_kbd))
            .collect();
        (rows, len as f32 * WORKTREE_ROW_HEIGHT + 6.0)
    };
    let max_h = avail_h.map_or(WORKTREE_PANEL_MAX_H, |h| WORKTREE_PANEL_MAX_H.min(h));
    let list_h = content_h.min((max_h - TOP_BAR_HEIGHT - FOOTER_HEIGHT).max(0.0));

    let filter = theme::input_box_autofocus(
        t,
        "worktree-foldout-filter",
        &s.worktree_filter,
        "Filter worktrees",
        |s: &mut AppState| &mut s.worktree_filter,
    );
    let can_mutate = can_mutate_repo(s);
    let prune = theme::secondary_button(
        t,
        "worktree-foldout-prune",
        "Prune",
        can_mutate,
        |s: &mut AppState, _| {
            s.execute_context_action(ContextMenuAction::PruneWorktrees);
        },
    );
    let new = theme::secondary_button(
        t,
        "worktree-foldout-new",
        "New Worktree…",
        can_mutate,
        |s: &mut AppState, _| {
            s.foldout = Foldout::None;
            s.clear_modal_fields();
            s.dialog = Dialog::CreateWorktree {
                repo_id: None,
                create_new_branch: true,
            };
        },
    );
    let footer = row()
        .key("worktree-foldout-footer")
        .w_full()
        .h(FOOTER_HEIGHT)
        .px(SPACING)
        .gap(8.0)
        .center_y()
        .border_sides([1.0, 0.0, 0.0, 0.0], t.border)
        .child(prune)
        .child(el().grow(1.0).min_w(0.0))
        .child(new);

    panel(
        t,
        "worktree-foldout",
        width,
        max_h,
        TOP_BAR_HEIGHT + list_h + FOOTER_HEIGHT,
        true,
        [
            top_bar(t, "worktree-foldout-top", filter, None),
            scroll_list("worktree-foldout-list", list_h, rows).pb(6.0),
            footer,
        ],
    )
}

fn worktree_row(s: &AppState, t: &GitTheme, wt: &WorktreeInfo, kbd_selected: bool) -> El {
    let active = match &s.active_worktree_path {
        Some(path) => path == &wt.path,
        None => wt.is_main,
    };
    let stale = wt.missing || wt.is_prunable;
    let is_main = wt.is_main;
    let open_path = wt.path.clone();
    let open_name = wt.name.clone();
    let menu_path = wt.path.clone();
    let menu_name = wt.name.clone();
    let menu_locked = wt.is_locked;

    let mut title = row().w_full().min_w(0.0).gap(6.0).center_y().child(
        text(&wt.name)
            .font(if active {
                FONT_UI_SEMIBOLD
            } else {
                FONT_UI_MEDIUM
            })
            .color(t.text)
            .truncate()
            .shrink()
            .min_w(0.0),
    );
    if wt.is_main {
        title = title.child(chip(t, "Main", None));
    }
    if let Some(branch) = wt.branch.as_deref() {
        title = title.child(
            chip(t, branch, Some(&icons::GIT_BRANCH))
                .min_w(0.0)
                .shrink(),
        );
    }
    if wt.is_locked {
        title = title.child(icon(&icons::LOCK, 12.0).color(t.text_muted));
    }

    let mut path = row().w_full().gap(4.0).center_y().child(
        text(wt.path.display().to_string())
            .font(FONT_SM)
            .color(if wt.missing {
                t.warning
            } else {
                t.text_secondary
            })
            .truncate_head()
            .grow(1.0)
            .min_w(0.0),
    );
    if wt.missing {
        path = path.child(icon(&icons::ALERT, 12.0).color(t.warning));
    }

    let mut r = col()
        .key(format!("worktree-row-{}", wt.path.display()))
        .w_full()
        .h(WORKTREE_ROW_HEIGHT)
        .pl(SPACING + 22.0)
        .pr(SPACING)
        .pt(8.0)
        .gap(2.0)
        .fill(if active {
            t.box_selected_bg
        } else if kbd_selected {
            t.hover_overlay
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
        .on_press(move |s: &mut AppState| {
            if stale {
                if can_mutate_repo(s) {
                    s.foldout = Foldout::None;
                    s.dialog = Dialog::DeleteWorktree {
                        path: open_path.clone(),
                        name: open_name.clone(),
                        force: true,
                    };
                }
            } else {
                s.switch_worktree(open_path.clone());
            }
        })
        .on_secondary_press(move |s: &mut AppState, press: PointerPress, _tx: &mut Tx| {
            let items = worktree_menu(
                s,
                menu_path.clone(),
                menu_name.clone(),
                menu_locked,
                is_main,
                stale,
            );
            s.context_menu = Some(ContextMenuState {
                x: press.x,
                y: press.y,
                items,
            });
        })
        .child(title)
        .child(path);
    if active {
        r = r.child(
            el().absolute(SPACING, 9.0)
                .child(icon(&icons::CHECK, 14.0).color(t.link)),
        );
    } else {
        r = r.child(
            el().absolute(SPACING, 9.0)
                .child(icon(&icons::WORKTREE, 14.0).color(t.text_secondary)),
        );
    }
    r
}

/// A small rounded chip (a worktree's branch, "Main").
fn chip(t: &GitTheme, label: &str, glyph: Option<&'static rune::Icon>) -> El {
    let mut c = row()
        .h(18.0)
        .px(6.0)
        .gap(3.0)
        .center()
        .radius(9.0)
        .fill(t.hover_overlay)
        .border(1.0, t.border_muted);
    if let Some(glyph) = glyph {
        c = c.child(icon(glyph, 10.0).color(t.text_secondary));
    }
    c.child(
        text(label.to_string())
            .font(FONT_SM_SEMIBOLD)
            .color(t.text)
            .max_w(150.0)
            .min_w(0.0)
            .shrink()
            .truncate(),
    )
}

/// A compact muted pill badge (e.g. "mirror" on Origin inbound mirrors, "↳ #12" on stacked PRs).
fn muted_pill(t: &GitTheme, label: String) -> El {
    row()
        .h(16.0)
        .px(5.0)
        .center()
        .radius(8.0)
        .fill(t.hover_overlay)
        .border(1.0, t.border_muted)
        .child(text(label).font(FONT_SM).color(t.text_muted))
}

fn worktree_menu(
    s: &AppState,
    path: PathBuf,
    name: String,
    locked: bool,
    is_main: bool,
    missing: bool,
) -> Vec<ContextMenuItem> {
    let editor = s.selected_editor();
    let shell = s.selected_shell();
    let idle = s.progress.is_none();
    vec![
        menu_action(
            &editor
                .map(|e| format!("Open in {}", e.name))
                .unwrap_or_else(|| "Open in editor".to_string()),
            ContextMenuAction::OpenWorktreeInEditor(path.clone()),
            !missing && editor.is_some(),
            false,
        ),
        menu_action(
            &shell
                .map(|e| format!("Open in {}", e.name))
                .unwrap_or_else(|| "Open in shell".to_string()),
            ContextMenuAction::OpenWorktreeInShell(path.clone()),
            !missing && shell.is_some(),
            false,
        ),
        menu_action(
            &format!("Show in {}", theme::os_file_manager_name()),
            ContextMenuAction::RevealWorktree(path.clone()),
            !missing,
            false,
        ),
        ContextMenuItem::Separator,
        menu_action(
            "Rename worktree…",
            ContextMenuAction::RenameWorktree(path.clone(), name.clone()),
            !is_main && !missing && !locked && idle,
            false,
        ),
        menu_action(
            if locked {
                "Unlock worktree"
            } else {
                "Lock worktree"
            },
            ContextMenuAction::ToggleLockWorktree(path.clone(), !locked),
            !is_main && idle,
            false,
        ),
        ContextMenuItem::Separator,
        menu_action(
            "Delete worktree…",
            ContextMenuAction::DeleteWorktree(path, name),
            !is_main && idle,
            true,
        ),
    ]
}

fn branches(s: &AppState, t: &GitTheme, width: f32, avail_h: Option<f32>) -> El {
    match s.branch_foldout_tab {
        BranchFoldoutTab::Branches => branch_list(s, t, width, avail_h),
        BranchFoldoutTab::PullRequests => pull_request_list(s, t, width, avail_h),
    }
}

fn branch_panel_w() -> f32 {
    BRANCH_PANEL_W.max(toolbar::BRANCH_BUTTON_W + 1.0)
}

fn branch_list(s: &AppState, t: &GitTheme, width: f32, avail_h: Option<f32>) -> El {
    let query_empty = s.branch_filter.text.trim().is_empty();
    let (defaults, recent, other) = ordered_branches(s);
    let total = defaults.len() + recent.len() + other.len();
    let active_kbd = s.foldout_selected_index.min(total.saturating_sub(1));

    let mut rows = Vec::new();
    let mut content_h;
    if total == 0 {
        rows.push(empty_state(
            t,
            "branch-foldout-empty",
            if query_empty {
                "No branches"
            } else {
                "No matching branches"
            },
        ));
        content_h = EMPTY_STATE_HEIGHT;
    } else {
        content_h = 6.0;
        let mut flat_idx = 0usize;
        for (label, branches) in [
            ("Default Branch", defaults),
            ("Recent Branches", recent),
            ("Other Branches", other),
        ] {
            if branches.is_empty() {
                continue;
            }
            rows.push(group_header(t, &format!("branch-group-{label}"), label));
            content_h += GROUP_HEADER_HEIGHT;
            for branch in branches {
                rows.push(branch_row(s, t, branch, flat_idx == active_kbd));
                flat_idx += 1;
                content_h += BRANCH_ROW_HEIGHT;
            }
        }
    }

    let max_h = avail_h.map_or(BRANCH_PANEL_MAX_H, |h| BRANCH_PANEL_MAX_H.min(h));
    let list_h = content_h.min((max_h - TAB_BAR_HEIGHT - TOP_BAR_HEIGHT - FOOTER_HEIGHT).max(0.0));
    let panel_h = TAB_BAR_HEIGHT + TOP_BAR_HEIGHT + list_h + FOOTER_HEIGHT;

    let filter = theme::input_box_autofocus(
        t,
        "branch-foldout-filter",
        &s.branch_filter,
        "Filter",
        |s: &mut AppState| &mut s.branch_filter,
    );
    let new = theme::secondary_button(
        t,
        "branch-foldout-new",
        "New Branch",
        can_mutate_repo(s),
        |s: &mut AppState, _| {
            s.foldout = Foldout::None;
            s.modal_field_1.clear();
            s.dialog = Dialog::CreateBranch {
                from_commit: None,
                use_default_branch: false,
            };
        },
    );

    panel(
        t,
        "branch-foldout",
        width,
        max_h,
        panel_h,
        true,
        [
            tab_bar(s, t),
            top_bar(t, "branch-foldout-filter-bar", filter, Some(new)),
            scroll_list("branch-foldout-list", list_h, rows).pb(6.0),
            branch_footer(s, t),
        ],
    )
}

fn pull_request_list(s: &AppState, t: &GitTheme, width: f32, avail_h: Option<f32>) -> El {
    let query_empty = s.pr_filter.text.trim().is_empty();
    let pull_requests = filtered_pull_requests(s);
    let active_kbd = s
        .foldout_selected_index
        .min(pull_requests.len().saturating_sub(1));

    let (rows, content_h) = if pull_requests.is_empty() {
        (
            vec![empty_state(
                t,
                "pull-request-foldout-empty",
                if query_empty {
                    "No open pull requests"
                } else {
                    "No matching pull requests"
                },
            )],
            EMPTY_STATE_HEIGHT,
        )
    } else {
        let len = pull_requests.len();
        let rows = pull_requests
            .into_iter()
            .enumerate()
            .map(|(idx, pr)| pull_request_row(s, t, pr, idx == active_kbd))
            .collect();
        (rows, len as f32 * PR_ROW_HEIGHT + 6.0)
    };
    let max_h = avail_h.map_or(BRANCH_PANEL_MAX_H, |h| BRANCH_PANEL_MAX_H.min(h));
    let list_h = content_h.min((max_h - TAB_BAR_HEIGHT - TOP_BAR_HEIGHT - FOOTER_HEIGHT).max(0.0));
    let panel_h = TAB_BAR_HEIGHT + TOP_BAR_HEIGHT + list_h + FOOTER_HEIGHT;

    let filter = theme::input_box_autofocus(
        t,
        "pull-request-foldout-filter",
        &s.pr_filter,
        "Filter pull requests",
        |s: &mut AppState| &mut s.pr_filter,
    );
    let can_refresh = s
        .selected_repo()
        .is_some_and(|r| r.github_owner_repo().is_some())
        && s.progress.is_none();
    let k = theme::kit(t.dark);
    let mut refresh = k.elevate(
        row()
            .key("pull-request-foldout-refresh")
            .role("button")
            .label("Refresh pull requests")
            .size(CONTROL_HEIGHT, CONTROL_HEIGHT)
            .center()
            .radius(RADIUS)
            .fill(t.secondary_btn_bg)
            .child(icon(&icons::SYNC, 13.0).color(t.text_secondary)),
        &k.elevation.button_neutral,
    );
    if can_refresh {
        refresh = refresh
            .hover_fill(t.secondary_btn_hover_bg)
            .hover_motion(HOVER_IN, HOVER_OUT)
            .cursor(Cursor::Pointer)
            .press_scale(0.96)
            .on_press(|s: &mut AppState| s.request_github_metadata());
    } else {
        refresh = refresh.opacity(0.5).disabled(true);
    }

    let footer = row()
        .key("pull-request-foldout-footer")
        .w_full()
        .h(FOOTER_HEIGHT)
        .px(SPACING)
        .center_y()
        .border_sides([1.0, 0.0, 0.0, 0.0], t.border)
        .child(
            theme::secondary_button(
                t,
                "pull-request-foldout-create",
                "Create Pull Request…",
                toolbar::can_create_pr(s) && s.progress.is_none(),
                |s: &mut AppState, _| {
                    if toolbar::can_create_pr(s) && s.progress.is_none() {
                        s.execute_context_action(ContextMenuAction::OpenCreatePrDialog);
                    }
                },
            )
            .w_full(),
        );

    panel(
        t,
        "branch-foldout",
        width,
        max_h,
        panel_h,
        true,
        [
            tab_bar(s, t),
            top_bar(t, "pull-request-foldout-filter-bar", filter, Some(refresh)),
            scroll_list("pull-request-foldout-list", list_h, rows).pb(6.0),
            footer,
        ],
    )
}

fn tab_bar(s: &AppState, t: &GitTheme) -> El {
    let branches = s.branch_foldout_tab == BranchFoldoutTab::Branches;
    row()
        .key("branch-foldout-tabs")
        .w_full()
        .h(TAB_BAR_HEIGHT)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border)
        .child(tab_item(
            t,
            "branch-tab-branches",
            "Branches",
            None,
            branches,
            BranchFoldoutTab::Branches,
        ))
        .child(theme::v_divider(t))
        .child(tab_item(
            t,
            "branch-tab-pull-requests",
            "Pull Requests",
            Some(s.pull_requests.len()),
            !branches,
            BranchFoldoutTab::PullRequests,
        ))
}

fn tab_item(
    t: &GitTheme,
    key: &str,
    label: &str,
    count: Option<usize>,
    selected: bool,
    target: BranchFoldoutTab,
) -> El {
    let mut inner = row().center().gap(6.0).child(
        text(label.to_string())
            .font(if selected { FONT_UI_SEMIBOLD } else { FONT_UI })
            .color(if selected { t.text } else { t.text_secondary }),
    );
    if let Some(count) = count.filter(|count| *count > 0) {
        inner = inner.child(theme::count_badge(
            t,
            count.to_string(),
            t.tab_count_bg,
            t.text,
        ));
    }
    let bar = el()
        .key(format!("{key}-bar"))
        .w_full()
        .h(if selected { 3.0 } else { 0.0 })
        .fill(t.tab_active_bar)
        .motion(SPRING_POPOVER);

    col()
        .key(key)
        .grow(1.0)
        .h(TAB_BAR_HEIGHT)
        .hover_fill(t.hover_overlay)
        .hover_motion(HOVER_IN, HOVER_OUT)
        .cursor(Cursor::Pointer)
        .on_press(move |s: &mut AppState| {
            if target == BranchFoldoutTab::PullRequests && s.pull_requests.is_empty() {
                s.request_github_metadata();
            }
            s.branch_foldout_tab = target;
            s.foldout_selected_index = 0;
        })
        .child(row().grow(1.0).w_full().center().child(inner))
        .child(bar)
}

fn branch_row(s: &AppState, t: &GitTheme, branch: &Branch, kbd_selected: bool) -> El {
    let head = branch.is_head;
    let is_remote = branch.kind == BranchKind::Remote;
    let switch_name = branch.name.clone();
    let menu_name = branch.name.clone();

    let mut r = list_row(
        t,
        format!(
            "branch-row-{}-{}",
            if is_remote { "remote" } else { "local" },
            branch.name
        ),
        BRANCH_ROW_HEIGHT,
        head,
        kbd_selected,
    )
    .on_secondary_press(move |s: &mut AppState, press: PointerPress, _tx: &mut Tx| {
        let items = branch_menu(
            &menu_name,
            is_remote,
            head,
            can_mutate_repo(s),
            s.status.is_detached,
            s.status.is_unborn,
        );
        s.context_menu = Some(ContextMenuState {
            x: press.x,
            y: press.y,
            items,
        });
    })
    .child(
        icon(
            if head {
                &icons::CHECK
            } else {
                &icons::GIT_BRANCH
            },
            16.0,
        )
        .color(if head { t.link } else { t.text_secondary }),
    )
    .child(
        text(if is_remote {
            branch.name.as_str()
        } else {
            branch.short_name.as_str()
        })
        .font(if head { FONT_UI_SEMIBOLD } else { FONT_UI })
        .color(t.text)
        .truncate()
        .grow(1.0)
        .min_w(0.0),
    );

    if let Some(counts) = branch
        .ahead_behind
        .and_then(|counts| ahead_behind(t, counts))
    {
        r = r.child(counts);
    }
    r = r.child(
        text(format_timestamp(
            branch.tip_timestamp,
            s.store.prefs.prefer_absolute_dates,
        ))
        .font(FONT_SM_NUM)
        .color(t.text_muted),
    );
    if !head && can_mutate_repo(s) {
        r = r.cursor(Cursor::Pointer).on_press(move |s: &mut AppState| {
            if can_mutate_repo(s) {
                s.execute_context_action(ContextMenuAction::SwitchBranch(
                    switch_name.clone(),
                    is_remote,
                ));
            }
        });
    }
    r
}

fn branch_menu(
    name: &str,
    is_remote: bool,
    is_head: bool,
    can_mutate: bool,
    is_detached: bool,
    is_unborn: bool,
) -> Vec<ContextMenuItem> {
    let local = !is_remote;
    let can_integrate = can_mutate && !is_head && !is_detached && !is_unborn;
    vec![
        menu_action(
            "Switch to branch",
            ContextMenuAction::SwitchBranch(name.to_string(), is_remote),
            can_mutate && !is_head,
            false,
        ),
        menu_action(
            "Rename branch…",
            ContextMenuAction::RenameBranch(name.to_string()),
            can_mutate && !is_head && local,
            false,
        ),
        menu_action(
            "Delete branch…",
            ContextMenuAction::DeleteBranch(name.to_string()),
            can_mutate && !is_head && local,
            true,
        ),
        ContextMenuItem::Separator,
        menu_action(
            "Merge into current branch…",
            ContextMenuAction::MergeBranchIntoCurrent(name.to_string()),
            can_integrate,
            false,
        ),
        menu_action(
            "Rebase current branch onto…",
            ContextMenuAction::RebaseCurrentOnto(name.to_string()),
            can_integrate,
            false,
        ),
        ContextMenuItem::Separator,
        menu_action(
            "Create worktree…",
            ContextMenuAction::CreateWorktreeForBranch(name.to_string()),
            can_mutate,
            false,
        ),
    ]
}

fn branch_footer(s: &AppState, t: &GitTheme) -> El {
    let current = s.current_branch_name().to_string();
    let can_merge = can_mutate_repo(s) && !s.status.is_detached && !s.status.is_unborn;
    row()
        .key("branch-foldout-footer")
        .w_full()
        .h(FOOTER_HEIGHT)
        .px(SPACING)
        .center_y()
        .border_sides([1.0, 0.0, 0.0, 0.0], t.border)
        .child(
            theme::secondary_button(
                t,
                "branch-foldout-merge",
                format!("Choose a branch to merge into {current}"),
                can_merge,
                |s: &mut AppState, _| {
                    s.merge_preview = None;
                    s.merge_filter.clear();
                    let current = s.status.current_branch.clone();
                    let default_branch = s.selected_repo().map(|r| r.default_branch.clone());
                    let preselect =
                        default_branch.filter(|def| current.as_deref() != Some(def.as_str()));
                    let repo_path = s.active_repo_path();
                    s.foldout = Foldout::None;
                    s.dialog = Dialog::MergeOrRebase {
                        mode: MergeDialogMode::Merge,
                        selected_branch: preselect.clone(),
                    };
                    if let (Some(p), Some(branch)) = (repo_path, preselect) {
                        s.send_bg(BgCommand::PreviewMerge {
                            repo_path: p,
                            source_branch: branch,
                        });
                    }
                },
            )
            .w_full(),
        )
}

fn is_current_pr(s: &AppState, pr: &PullRequest) -> bool {
    let Some(branch) = s.status.current_branch.as_deref() else {
        return false;
    };
    if branch == format!("pr/{}", pr.number) {
        return true;
    }
    if branch != pr.head_ref {
        return false;
    }
    let Some(head_url) = pr.head_repo_clone_url.as_deref() else {
        return true;
    };
    if !pr.head_sha.is_empty() && s.status.head_sha.as_deref() == Some(pr.head_sha.as_str()) {
        return true;
    }
    s.selected_repo().is_some_and(|repo| {
        match (
            crate::git::git_exec::parse_github_remote(head_url),
            &repo.host,
        ) {
            (
                RepoHost::GitHub {
                    owner: ho,
                    name: hn,
                    enterprise_host: hh,
                },
                RepoHost::GitHub {
                    owner: ro,
                    name: rn,
                    enterprise_host: rh,
                },
            ) => {
                ho.eq_ignore_ascii_case(ro)
                    && hn.eq_ignore_ascii_case(rn)
                    && match (hh.as_deref(), rh.as_deref()) {
                        (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
                        (None, None) => true,
                        _ => false,
                    }
            }
            (
                RepoHost::Origin {
                    owner: ho,
                    name: hn,
                    host: hh,
                },
                RepoHost::Origin {
                    owner: ro,
                    name: rn,
                    host: rh,
                },
            ) => {
                ho.eq_ignore_ascii_case(ro)
                    && hn.eq_ignore_ascii_case(rn)
                    && hh.eq_ignore_ascii_case(rh)
            }
            _ => repo.remote_url.as_deref().is_some_and(|remote| {
                fn trim_git_url(u: &str) -> &str {
                    let u = u.trim_end_matches('/');
                    u.strip_suffix(".git").unwrap_or(u)
                }
                trim_git_url(head_url).eq_ignore_ascii_case(trim_git_url(remote))
            }),
        }
    })
}

fn pull_request_row(s: &AppState, t: &GitTheme, pr: &PullRequest, kbd_selected: bool) -> El {
    let number = pr.number;
    let head_ref = pr.head_ref.clone();
    let head_sha = pr.head_sha.clone();
    let head_repo_clone_url = pr.head_repo_clone_url.clone();
    let current = is_current_pr(s, pr);
    let updated = jiff::Timestamp::from_str(&pr.updated_at)
        .map(|ts| format_timestamp(ts.as_second(), s.store.prefs.prefer_absolute_dates))
        .unwrap_or_else(|_| pr.updated_at.clone());

    let mut title = row()
        .w_full()
        .gap(6.0)
        .center_y()
        .child(icon(&icons::GIT_PULL_REQUEST, 16.0).color(if pr.draft {
            t.text_muted
        } else {
            t.success
        }))
        .child(
            text(&pr.title)
                .font(FONT_UI_MEDIUM)
                .color(t.text)
                .truncate()
                .grow(1.0)
                .min_w(0.0),
        );
    if pr.draft {
        title = title.child(chip(t, "Draft", None));
    }
    if let Some(status) = pr.ci_status {
        title = title.child(icon(t.check_icon(status), 12.0).color(t.check_color(status)));
    }

    let mut meta = row().w_full().pl(22.0).gap(6.0).center_y().child(
        text(format!(
            "#{} opened by {} · {}",
            pr.number, pr.author_login, updated
        ))
        .font(FONT_SM)
        .color(t.text_secondary)
        .shrink()
        .min_w(0.0)
        .truncate(),
    );
    if let Some(parent) = pr.stack_parent_number {
        meta = meta.child(muted_pill(t, format!("↳ #{parent}")));
    }

    let mut r = col()
        .key(format!("pull-request-row-{}", pr.number))
        .w_full()
        .h(PR_ROW_HEIGHT)
        .px(SPACING)
        .pt(8.0)
        .gap(2.0)
        .fill(if current {
            t.box_selected_bg
        } else if kbd_selected {
            t.hover_overlay
        } else {
            Color::TRANSPARENT
        })
        .hover_fill(if current {
            t.box_selected_bg
        } else {
            t.hover_overlay
        })
        .hover_motion(HOVER_IN, HOVER_OUT)
        .child(title)
        .child(meta);
    if can_mutate_repo(s) {
        r = r.cursor(Cursor::Pointer).on_press(move |s: &mut AppState| {
            if can_mutate_repo(s) {
                s.execute_context_action(ContextMenuAction::CheckoutPullRequest {
                    number,
                    head_ref: head_ref.clone(),
                    head_sha: head_sha.clone(),
                    head_repo_clone_url: head_repo_clone_url.clone(),
                });
            }
        });
    }
    r
}

fn group_header(t: &GitTheme, key: &str, label: &str) -> El {
    row()
        .key(key)
        .w_full()
        .h(GROUP_HEADER_HEIGHT)
        .px(SPACING)
        .pt(4.0)
        .center_y()
        .child(
            text(label.to_string())
                .font(FONT_SM_SEMIBOLD)
                .color(t.text_secondary)
                .w_full()
                .truncate(),
        )
}

/// GitHub Desktop's ahead/behind indicator: tabular counts with their arrows.
fn ahead_behind(t: &GitTheme, counts: AheadBehind) -> Option<El> {
    if counts.ahead == 0 && counts.behind == 0 {
        return None;
    }
    let mut r = row()
        .h(16.0)
        .px(5.0)
        .center_y()
        .gap(5.0)
        .radius(8.0)
        .fill(t.hover_overlay)
        .border(1.0, t.border_muted);
    for (count, arrow) in [
        (counts.behind, &icons::ARROW_DOWN),
        (counts.ahead, &icons::ARROW_UP),
    ] {
        if count > 0 {
            r = r.child(
                row()
                    .gap(2.0)
                    .center_y()
                    .child(text(count.to_string()).font(theme::FONT_XS).color(t.text))
                    .child(icon(arrow, 10.0).color(t.text_secondary)),
            );
        }
    }
    Some(r)
}

fn menu_action(
    label: &str,
    action: ContextMenuAction,
    enabled: bool,
    danger: bool,
) -> ContextMenuItem {
    ContextMenuItem::Action {
        label: label.to_string(),
        shortcut: None,
        danger,
        enabled,
        action,
    }
}
