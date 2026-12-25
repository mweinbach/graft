//! History sidebar tab (filter + full-history search, Compare-to-branch Behind/Ahead,
//! virtualized 50px commits, drag-to-squash / reorder / cherry-pick with an insertion overlay)
//! and the right pane: GitHub Desktop's commit summary header, the resizable commit file list
//! and its diff.

use std::borrow::Cow;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use crate::git::history::format_timestamp;
use crate::git::{Commit, CommitDetails, CommitGraphRow, FileChange, FileStatusKind, ResetMode};
use rune::{
    Color, Cursor, Cx, Drag, El, GrowthSpec, Icon, Phase, PointerPress, ScrollSpec, Tx, col, el,
    icon, row, text, text_input,
};

use crate::diff_view;
use crate::file_tree::{self, TreeRow};
use crate::icons;
use crate::state::{
    AppState, BgCommand, CompareTab, ContextMenuAction, ContextMenuItem, ContextMenuState, Dialog,
    DragState, MergeDialogMode,
};
use crate::theme::{
    self, COMMIT_FILES_MAX_W, COMMIT_FILES_MIN_W, COMMIT_ROW_HEIGHT, CONTROL_HEIGHT,
    FILE_ROW_HEIGHT, FONT_MD, FONT_MONO_SM, FONT_SM, FONT_SM_MEDIUM, FONT_SM_NUM, FONT_UI,
    FONT_UI_MEDIUM, FONT_UI_NUM, FONT_UI_SEMIBOLD, FONT_XS, GitTheme, HOVER_IN, HOVER_OUT, RADIUS,
    RADIUS_SM, SPACING, SPRING_TAB, TAB_BAR_HEIGHT, secondary_button,
};

/// Widest a tag or ref pill gets before its name truncates.
const TAG_PILL_MAX_W: f32 = 104.0;
const GRAPH_LANE_W: f32 = 12.0;
const MAX_GRAPH_LANES: usize = 8;

fn history_rows_version(s: &AppState) -> u64 {
    let mut hasher = DefaultHasher::new();
    s.history_revision.hash(&mut hasher);
    s.history_filter.text.hash(&mut hasher);
    s.history_search_active.hash(&mut hasher);
    s.store.prefs.show_commit_graph.hash(&mut hasher);
    s.store.prefs.history_all_branches.hash(&mut hasher);
    s.store.prefs.prefer_absolute_dates.hash(&mut hasher);
    s.selected_commit_shas.hash(&mut hasher);
    s.compare_mode.hash(&mut hasher);
    std::mem::discriminant(&s.compare_tab).hash(&mut hasher);
    s.compare_data.is_some().hash(&mut hasher);
    if let Some(cmp) = s.compare_data.as_ref() {
        cmp.base_branch.hash(&mut hasher);
        cmp.behind.len().hash(&mut hasher);
        cmp.behind.first().map(|c| c.sha.as_str()).hash(&mut hasher);
        cmp.behind.last().map(|c| c.sha.as_str()).hash(&mut hasher);
        cmp.ahead.len().hash(&mut hasher);
        cmp.ahead.first().map(|c| c.sha.as_str()).hash(&mut hasher);
        cmp.ahead.last().map(|c| c.sha.as_str()).hash(&mut hasher);
    }
    std::mem::discriminant(&s.drag).hash(&mut hasher);
    if let DragState::HistoryCommits {
        shas,
        hover_squash_index,
        hover_reorder_before,
        hover_branch_target,
        ..
    } = &s.drag
    {
        shas.hash(&mut hasher);
        hover_squash_index.hash(&mut hasher);
        hover_reorder_before.hash(&mut hasher);
        hover_branch_target.hash(&mut hasher);
    }
    hasher.finish()
}

fn commit_files_version(s: &AppState, details: &CommitDetails) -> u64 {
    let mut hasher = DefaultHasher::new();
    s.history_revision.hash(&mut hasher);
    s.active_commit_file.hash(&mut hasher);
    s.store.prefs.history_tree_view.hash(&mut hasher);
    s.collapsed_history_dirs.hash(&mut hasher);
    details.commits.len().hash(&mut hasher);
    if let Some(first) = details.commits.first() {
        first.sha.hash(&mut hasher);
    }
    if let Some(last) = details.commits.last() {
        last.sha.hash(&mut hasher);
    }
    hasher.finish()
}

pub fn sidebar(s: &AppState, t: &GitTheme, branch_rect: Option<[f32; 4]>) -> El {
    let mut root = col()
        .key("history-sidebar")
        .w_full()
        .h_full()
        .fill(t.box_bg);
    root = root.child(filter_bar(s, t));
    if s.compare_mode {
        root = root.child(compare_bar(s, t));
    }

    let scope = if s.compare_mode {
        match s.compare_tab {
            CompareTab::Behind => "behind",
            CompareTab::Ahead => "ahead",
        }
    } else {
        "commit"
    };
    let rows: Rc<Vec<Commit>> = if s.compare_mode {
        let list: &[Commit] = match (s.compare_data.as_ref(), s.compare_tab) {
            (Some(data), CompareTab::Behind) => &data.behind,
            (Some(data), CompareTab::Ahead) => &data.ahead,
            (None, _) => &[],
        };
        Rc::new(list.to_vec())
    } else if s
        .history_search_active
        .as_deref()
        .is_some_and(|active| active.trim() == s.history_filter.text.trim())
    {
        // A search reaches past the loaded branch log (authors, regexes, full SHAs), so its
        // results are shown as Git returned them while the input still matches that query.
        Rc::new(s.commits.clone())
    } else {
        let query = s.history_filter.text.trim().to_lowercase();
        Rc::new(
            s.commits
                .iter()
                .filter(|commit| commit_matches(commit, &query))
                .cloned()
                .collect(),
        )
    };

    let show_graph = s.store.prefs.show_commit_graph
        && !s.compare_mode
        && s.history_search_active.is_none()
        && s.history_filter.text.trim().is_empty();

    let count = rows.len();
    let scroll_body = if count == 0 {
        let msg = if s.history_loading {
            "Loading commits…"
        } else if s.compare_mode && s.compare_data.is_none() && !s.fixture_mode {
            "Loading comparison…"
        } else if s.history_search_active.is_some() || !s.history_filter.text.trim().is_empty() {
            "No commits match filter"
        } else {
            "No commits yet"
        };
        col()
            .key("history-empty")
            .w_full()
            .grow(1.0)
            .center()
            .padding(24.0)
            .child(text(msg).font(FONT_UI).color(t.text_secondary))
    } else {
        let keys: Rc<Vec<String>> = Rc::new(
            rows.iter()
                .map(|c| format!("history-{scope}-{}", c.sha))
                .collect(),
        );
        let build_rows = rows;
        let reorderable =
            is_linear_branch_view(s) && s.history_filter.text.trim().is_empty() && can_mutate(s);
        let version = history_rows_version(s);
        let theme = *t;
        col()
            .key("history-rows")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                count,
                COMMIT_ROW_HEIGHT,
                move |_s: &AppState, i: usize| Cow::Owned(keys.get(i).cloned().unwrap_or_default()),
                move |s: &AppState, i: usize| {
                    commit_row(
                        s,
                        &theme,
                        &build_rows,
                        i,
                        reorderable,
                        show_graph,
                        branch_rect,
                    )
                },
            )
            .virtual_rows_version(version)
    };

    root = root.child(
        col()
            .key("history-scroll")
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .scroll(ScrollSpec {
                stick_bottom: false,
            })
            .child(scroll_body),
    );

    if !s.compare_mode && s.has_more_commits {
        root = root.child(load_older_button(s, t));
    }
    if s.compare_mode
        && s.compare_tab == CompareTab::Behind
        && let Some(data) = s.compare_data.as_ref()
        && !data.behind.is_empty()
    {
        root = root.child(merge_into_bar(s, t, &data.base_branch));
    }
    root.child(theme::sidebar_divider(t))
}

pub fn detail_pane(s: &AppState, t: &GitTheme, cx: &Cx<AppState>) -> El {
    let Some(details) = s.commit_details.as_ref() else {
        return empty_detail(t);
    };
    if details.commits.is_empty() {
        return empty_detail(t);
    }

    let header = if details.commits.len() > 1 {
        multi_commit_header(s, t, details)
    } else {
        commit_header(s, t, details)
    };
    let active_file = s
        .active_commit_file
        .as_ref()
        .and_then(|path| details.files.iter().find(|file| &file.path == path));
    let viewport_w = cx.layout_size("diff-body").map(|sz| sz[0]).unwrap_or(720.0);

    col()
        .key("history-detail")
        .w_full()
        .h_full()
        .fill(t.bg)
        .child(header)
        .child(
            row()
                .key("history-detail-body")
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .child(commit_files(s, t, details))
                .child(
                    diff_view::render_file_diff_with_width(
                        s,
                        t,
                        active_file,
                        s.commit_file_diff.as_ref(),
                        false,
                        viewport_w,
                    )
                    .grow(1.0)
                    .min_w(0.0)
                    .h_full(),
                )
                // Drawn last so it straddles the list's hairline above both panes.
                .child(resize_grip(t, s.commit_files_width)),
        )
}

fn empty_detail(t: &GitTheme) -> El {
    col()
        .key("history-detail-empty")
        .w_full()
        .h_full()
        .center()
        .gap(8.0)
        .fill(t.bg)
        .child(icon(&icons::GIT_COMMIT, 28.0).color(t.text_muted))
        .child(
            text("No commit selected")
                .font(FONT_UI)
                .color(t.text_secondary),
        )
}

fn filter_icon_toggle(
    t: &GitTheme,
    key: &str,
    label: &str,
    glyph: &'static Icon,
    active: bool,
    on_press: impl Fn(&mut AppState) + 'static,
) -> El {
    row()
        .key(key)
        .label(label)
        .size(CONTROL_HEIGHT, CONTROL_HEIGHT)
        .center()
        .radius(RADIUS)
        .fill(if active { t.accent } else { t.secondary_btn_bg })
        .border(1.0, if active { t.accent } else { t.border })
        .cursor(Cursor::Pointer)
        .hover_motion(HOVER_IN, HOVER_OUT)
        .hover_fill(if active {
            t.accent_hover
        } else {
            t.secondary_btn_hover_bg
        })
        .press_scale(0.96)
        .on_press(on_press)
        .child(icon(glyph, 14.0).color(if active {
            t.text_on_accent
        } else {
            t.text_secondary
        }))
}

fn filter_bar(s: &AppState, t: &GitTheme) -> El {
    let compare_active = s.compare_mode;
    let all_branches = s.store.prefs.history_all_branches;
    let show_graph = s.store.prefs.show_commit_graph;
    let filter_field = if compare_active {
        row()
            .key("history-filter-disabled")
            .grow(1.0)
            .min_w(0.0)
            .h(CONTROL_HEIGHT)
            .px(8.0)
            .center_y()
            .radius(RADIUS)
            .fill(t.raised_bg)
            .border(1.0, t.border)
            .opacity(0.5)
            .child(
                text(if s.history_filter.text.is_empty() {
                    "Filter"
                } else {
                    s.history_filter.text.as_str()
                })
                .font(FONT_UI)
                .color(t.text_muted)
                .truncate(),
            )
    } else {
        let clear =
            (s.history_search_active.is_some() || !s.history_filter.text.is_empty()).then(|| {
                let clear_label = if s.history_search_active.is_some() {
                    "Clear search"
                } else {
                    "Clear filter"
                };
                row()
                    .key("history-filter-clear")
                    .label(clear_label)
                    .size(18.0, 18.0)
                    .center()
                    .radius(9.0)
                    .cursor(Cursor::Pointer)
                    .hover_fill(t.hover_overlay)
                    .hover_motion(HOVER_IN, HOVER_OUT)
                    .on_press(|s: &mut AppState| {
                        s.history_filter.clear();
                        if s.history_search_active.take().is_some() {
                            s.pending_search_seq.set(0);
                            s.request_refresh();
                            if s.pending_refresh_seq.get() == 0 {
                                s.history_loading = false;
                            }
                        }
                    })
                    .child(icon(&icons::X, 11.0).color(t.text_muted))
            });
        // Built directly instead of `theme::input_with_trailing` so `on_input_change` attaches
        // to the `text_input` itself and clears `history_search_active` when the field empties.
        let field = text_input(&s.history_filter, FONT_UI)
            .key("history-filter")
            .label("Filter")
            .grow(1.0)
            .shrink()
            .min_w(0.0)
            .single_line()
            .no_focus_ring()
            .color(t.text)
            .placeholder("Filter", t.text_muted)
            .caret(t.text, t.accent.alpha(0.35))
            .on_edit(|s: &mut AppState| &mut s.history_filter)
            .on_input_change(|s: &mut AppState, _tx: &mut Tx| {
                if s.history_search_active.is_some() && s.history_filter.text.trim().is_empty() {
                    s.history_search_active = None;
                    s.pending_search_seq.set(0);
                    s.request_refresh();
                    if s.pending_refresh_seq.get() == 0 {
                        s.history_loading = false;
                    }
                }
            })
            .on_submit(|s: &mut AppState, _tx: &mut Tx| {
                if s.compare_mode {
                    return;
                }
                // Return searches the whole history, past the commits loaded so far;
                // an empty filter brings the branch log back.
                let query = s.history_filter.text.trim().to_string();
                s.history_search_active = if query.is_empty() {
                    None
                } else {
                    Some(query.clone())
                };
                if query.is_empty() {
                    s.pending_search_seq.set(0);
                    s.request_refresh();
                    if s.pending_refresh_seq.get() == 0 {
                        s.history_loading = false;
                    }
                } else if let Some(repo_path) = s.active_repo_path() {
                    s.history_loading = !s.fixture_mode;
                    s.send_bg(BgCommand::SearchCommits { repo_path, query });
                }
            });
        let value = row()
            .grow(1.0)
            .shrink()
            .min_w(0.0)
            .h_full()
            .center_y()
            .clip_rounded(0.0)
            .child(field);
        let mut line = row()
            .w_full()
            .min_w(0.0)
            .h(CONTROL_HEIGHT)
            .px(8.0)
            .gap(6.0)
            .center_y()
            .child(value);
        if let Some(trailing) = clear {
            line = line.pr(4.0).child(trailing);
        }
        let frame = col()
            .w_full()
            .min_w(0.0)
            .radius(RADIUS)
            .fill(t.raised_bg)
            .focus_within_ring(1.0, -1.0, t.focus)
            .child(line);
        let framed = if t.dark {
            let k = theme::kit(true);
            k.elevate(frame, k.elevation.input())
        } else {
            frame.border(1.0, t.border.mix(t.border_contrast, 0.35))
        };
        framed.grow(1.0).min_w(0.0)
    };
    row()
        .key("history-filter-bar")
        .w_full()
        .padding(SPACING)
        .gap(6.0)
        .center_y()
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border)
        .child(filter_field)
        .child(filter_icon_toggle(
            t,
            "history-all-branches",
            "Show all branches",
            &icons::GLOBE,
            all_branches,
            |s: &mut AppState| {
                s.store.prefs.history_all_branches = !s.store.prefs.history_all_branches;
                s.history_search_active = None;
                s.pending_search_seq.set(0);
                s.history_filter.clear();
                s.save_prefs();
                s.history_loading = !s.fixture_mode;
                s.history_revision = s.history_revision.wrapping_add(1);
                s.request_refresh();
                if s.pending_refresh_seq.get() == 0 {
                    s.history_loading = false;
                }
            },
        ))
        .child(filter_icon_toggle(
            t,
            "history-graph-toggle",
            "Toggle commit graph",
            &icons::GIT_MERGE,
            show_graph,
            |s: &mut AppState| {
                s.store.prefs.show_commit_graph = !s.store.prefs.show_commit_graph;
                s.history_revision = s.history_revision.wrapping_add(1);
                s.save_prefs();
            },
        ))
        .child(filter_icon_toggle(
            t,
            "history-compare-toggle",
            "Compare to branch",
            &icons::GIT_BRANCH,
            compare_active,
            |s: &mut AppState| {
                if s.compare_mode {
                    s.compare_mode = false;
                    s.compare_data = None;
                    s.pending_compare_seq
                        .set(s.pending_compare_seq.get().wrapping_add(1).max(1));
                    s.history_revision = s.history_revision.wrapping_add(1);
                    return;
                }
                if s.selected_repo().is_none_or(|r| r.missing) {
                    return;
                }
                s.compare_mode = true;
                let current = s.current_branch_name().to_string();
                let default = s
                    .selected_repo()
                    .map(|repo| repo.default_branch.clone())
                    .unwrap_or_default();
                let base = if !default.is_empty() && default != current {
                    Some(default)
                } else {
                    s.branches
                        .iter()
                        .find(|b| {
                            b.kind == crate::git::BranchKind::Local
                                && b.short_name != current
                                && b.name != current
                        })
                        .or_else(|| {
                            s.branches
                                .iter()
                                .find(|b| b.short_name != current && b.name != current)
                        })
                        .map(|b| b.name.clone())
                };
                let Some(base) = base else {
                    s.compare_mode = false;
                    s.compare_data = None;
                    s.push_toast("No other branch to compare against", false);
                    return;
                };
                if let Some(repo_path) = s.active_repo_path() {
                    s.send_bg(BgCommand::CompareBranch {
                        repo_path,
                        base_branch: base,
                    });
                }
            },
        ))
}

fn compare_bar(s: &AppState, t: &GitTheme) -> El {
    let current = s.current_branch_name();
    let base = s
        .compare_data
        .as_ref()
        .map(|data| data.base_branch.as_str());
    let repo_present = s.selected_repo().is_some_and(|r| !r.missing);

    let mut chips = Vec::new();
    for branch in &s.branches {
        if branch.name == current {
            continue;
        }
        let selected = base == Some(branch.name.as_str());
        let name = branch.name.clone();
        let mut chip = row()
            .key(format!("history-compare-{}", branch.name))
            .h(22.0)
            .px(7.0)
            .max_w(180.0)
            .center()
            .gap(4.0)
            .radius(11.0)
            .fill(if selected {
                t.accent.alpha(0.14)
            } else {
                t.raised_bg
            })
            .border(1.0, if selected { t.accent } else { t.border })
            .child(icon(&icons::GIT_BRANCH, 12.0).color(if selected {
                t.link
            } else {
                t.text_muted
            }))
            .child(
                text(&branch.short_name)
                    .font(FONT_SM_MEDIUM)
                    .color(t.text)
                    .truncate(),
            );
        if repo_present {
            chip = chip
                .cursor(Cursor::Pointer)
                .hover_motion(HOVER_IN, HOVER_OUT)
                .hover_fill(if selected {
                    t.accent.alpha(0.2)
                } else {
                    t.box_hover_bg
                })
                .on_press(move |s: &mut AppState, _tx: &mut Tx| {
                    if s.selected_repo().is_none_or(|r| r.missing) {
                        return;
                    }
                    s.compare_data = None;
                    if let Some(repo_path) = s.active_repo_path() {
                        s.send_bg(BgCommand::CompareBranch {
                            repo_path,
                            base_branch: name.clone(),
                        });
                    }
                });
        }
        chips.push(chip);
    }

    let (behind, ahead) = match s.compare_data.as_ref() {
        Some(data) => (Some(data.behind.len()), Some(data.ahead.len())),
        None => (None, None),
    };
    let behind_label = match behind {
        Some(count) => format!("Behind ({count})"),
        None => "Behind".to_string(),
    };
    let ahead_label = match ahead {
        Some(count) => format!("Ahead ({count})"),
        None => "Ahead".to_string(),
    };

    let mut bar = col()
        .key("history-compare-bar")
        .w_full()
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border);
    if !chips.is_empty() {
        bar = bar.child(
            row()
                .key("history-compare-branches")
                .w_full()
                .h(32.0)
                .scroll_x()
                .child(
                    row()
                        .h_full()
                        .items_center()
                        .gap(4.0)
                        .px(SPACING)
                        .children(chips),
                ),
        );
    }
    bar.child(
        row()
            .key("history-compare-tabs")
            .w_full()
            .h(TAB_BAR_HEIGHT)
            .border_sides([1.0, 0.0, 0.0, 0.0], t.border)
            .child(compare_tab(
                t,
                "history-compare-behind-tab",
                behind_label,
                CompareTab::Behind,
                s.compare_tab == CompareTab::Behind,
            ))
            .child(theme::v_divider(t))
            .child(compare_tab(
                t,
                "history-compare-ahead-tab",
                ahead_label,
                CompareTab::Ahead,
                s.compare_tab == CompareTab::Ahead,
            )),
    )
}

fn compare_tab(t: &GitTheme, key: &str, label: String, target: CompareTab, selected: bool) -> El {
    col()
        .key(key)
        .grow(1.0)
        .h(TAB_BAR_HEIGHT)
        .fill(t.tab_bg)
        .hover_fill(t.tab_hover_bg)
        .hover_motion(HOVER_IN, HOVER_OUT)
        .cursor(Cursor::Pointer)
        .on_press(move |s: &mut AppState| s.compare_tab = target)
        .child(
            row().grow(1.0).w_full().center().child(
                text(label)
                    .font(if selected { FONT_UI_SEMIBOLD } else { FONT_UI })
                    .color(if selected { t.text } else { t.text_secondary }),
            ),
        )
        .child(
            el().w_full()
                .h(if selected { 2.0 } else { 0.0 })
                .fill(t.tab_active_bar)
                .motion(SPRING_TAB),
        )
}

fn load_older_button(s: &AppState, t: &GitTheme) -> El {
    let loading = s.loading_more_commits;
    let enabled = !s.history_loading && !loading && s.selected_repo().is_some_and(|r| !r.missing);
    let mut btn = row()
        .key("history-load-older")
        .w_full()
        .h(36.0)
        .center()
        .fill(t.box_alt_bg)
        .border_sides([1.0, 0.0, 0.0, 0.0], t.border);
    if enabled {
        btn = btn
            .cursor(Cursor::Pointer)
            .hover_fill(t.box_hover_bg)
            .hover_motion(HOVER_IN, HOVER_OUT)
            .on_press(|s: &mut AppState, _tx: &mut Tx| {
                if s.history_loading
                    || s.loading_more_commits
                    || s.selected_repo().is_none_or(|r| r.missing)
                {
                    return;
                }
                if let Some(repo_path) = s.active_repo_path() {
                    s.loading_more_commits = true;
                    s.send_bg(BgCommand::LoadMoreCommits {
                        repo_path,
                        skip: s.commits.len(),
                        search_query: s.history_search_active.clone(),
                        all_branches: s.store.prefs.history_all_branches,
                    });
                }
            });
    }
    btn.child(
        text(if loading {
            "Loading older commits…"
        } else {
            "Load older commits"
        })
        .font(FONT_UI_MEDIUM)
        .color(if enabled { t.link } else { t.text_muted }),
    )
}

/// Behind commits are missing from the current branch, so the list ends with the merge that
/// brings them in.
fn merge_into_bar(s: &AppState, t: &GitTheme, base: &str) -> El {
    let current = s.current_branch_name().to_string();
    let source_branch = base.to_string();
    let enabled = can_mutate(s) && !s.status.is_detached;
    row()
        .key("history-compare-merge")
        .w_full()
        .padding(SPACING)
        .border_sides([1.0, 0.0, 0.0, 0.0], t.border)
        .child(
            secondary_button(
                t,
                "history-compare-merge-button",
                format!("Merge {base} into {current}"),
                enabled,
                move |s: &mut AppState, _tx: &mut Tx| {
                    if !can_mutate(s) || s.status.is_detached {
                        return;
                    }
                    s.merge_preview = None;
                    s.dialog = Dialog::MergeOrRebase {
                        mode: MergeDialogMode::Merge,
                        selected_branch: Some(source_branch.clone()),
                    };
                    if let Some(repo_path) = s.active_repo_path() {
                        s.send_bg(BgCommand::PreviewMerge {
                            repo_path,
                            source_branch: source_branch.clone(),
                        });
                    }
                },
            )
            .w_full(),
        )
}

fn commit_matches(commit: &Commit, query: &str) -> bool {
    if query.is_empty() {
        return true;
    }
    commit.summary.to_lowercase().contains(query)
        || commit.body.to_lowercase().contains(query)
        || commit.author_name.to_lowercase().contains(query)
        || commit.short_sha.starts_with(query)
        || commit.sha.starts_with(query)
}

/// Loads selected commits across the visible rows, branch log, and Compare slices when any lives
/// outside the branch log that `select_commit` searches.
fn load_visible_commit(s: &mut AppState, rows: &Rc<Vec<Commit>>) {
    if s.fixture_mode || s.selected_commit_shas.is_empty() {
        return;
    }
    let any_missing = s
        .selected_commit_shas
        .iter()
        .any(|sha| !s.commits.iter().any(|commit| &commit.sha == sha));
    if !any_missing {
        return;
    }
    let mut commits: Vec<Commit> = Vec::with_capacity(s.selected_commit_shas.len());
    {
        let (behind, ahead): (&[Commit], &[Commit]) = match s.compare_data.as_ref() {
            Some(data) => (&data.behind, &data.ahead),
            None => (&[], &[]),
        };
        for commit in rows
            .iter()
            .chain(s.commits.iter())
            .chain(behind.iter())
            .chain(ahead.iter())
        {
            if s.selected_commit_shas.iter().any(|sha| sha == &commit.sha)
                && !commits.iter().any(|existing| existing.sha == commit.sha)
            {
                commits.push(commit.clone());
                if commits.len() == s.selected_commit_shas.len() {
                    break;
                }
            }
        }
    }
    if commits.len() != s.selected_commit_shas.len() {
        s.selected_commit_shas = commits.iter().map(|commit| commit.sha.clone()).collect();
    }
    if !commits.is_empty()
        && let Some(repo_path) = s.active_repo_path()
    {
        s.send_bg(BgCommand::LoadCommitDetails { repo_path, commits });
    }
}

fn can_mutate(s: &AppState) -> bool {
    s.selected_repo().is_some_and(|r| !r.missing) && s.progress.is_none()
}

fn is_linear_branch_view(s: &AppState) -> bool {
    !s.compare_mode
        && !s.store.prefs.history_all_branches
        && s.history_search_active.is_none()
        && !s.status.is_detached
}

/// Squash rewrites one unbroken run of the log, so a cmd-clicked selection that skips commits
/// cannot be squashed.
fn selection_contiguous(s: &AppState) -> bool {
    if !is_linear_branch_view(s) {
        return false;
    }
    let mut positions: Vec<usize> = s
        .selected_commit_shas
        .iter()
        .filter_map(|sha| s.commits.iter().position(|commit| &commit.sha == sha))
        .collect();
    if positions.len() != s.selected_commit_shas.len() {
        return false;
    }
    positions.sort_unstable();
    positions.windows(2).all(|pair| pair[1] == pair[0] + 1)
}

fn reorder_is_noop(rows: &[Commit], shas: &[String], gap: usize) -> bool {
    let mut moved_positions: Vec<usize> = shas
        .iter()
        .filter_map(|ms| rows.iter().position(|c| &c.sha == ms))
        .collect();
    if moved_positions.is_empty() {
        return true;
    }
    moved_positions.sort_unstable();
    moved_positions.windows(2).all(|w| w[1] == w[0] + 1)
        && matches!(
            (moved_positions.first(), moved_positions.last()),
            (Some(&first), Some(&last)) if gap >= first && gap <= last + 1
        )
}

fn is_merge_sha(rows: &[Commit], sha: &str) -> bool {
    rows.iter()
        .any(|commit| commit.sha == sha && commit.parent_shas.len() > 1)
}

fn reorder_hits_merge(rows: &[Commit], shas: &[String], gap: usize) -> bool {
    let end = gap.min(rows.len());
    rows[..end]
        .iter()
        .any(|commit| commit.parent_shas.len() > 1)
        || shas.iter().any(|sha| {
            rows.iter()
                .position(|commit| &commit.sha == sha)
                .is_some_and(|pos| {
                    rows[..=pos]
                        .iter()
                        .any(|commit| commit.parent_shas.len() > 1)
                })
        })
}

fn graph_rail(t: &GitTheme, graph: &CommitGraphRow, highlighted: bool) -> El {
    let lanes = graph.width_lanes.clamp(1, MAX_GRAPH_LANES);
    let max_lane = lanes - 1;
    let rail_w = lanes as f32 * GRAPH_LANE_W + 8.0;
    let mut rail = el().w(rail_w).h_full().shrink_by(0.0).clip_rounded(0.0);

    let line_color = |color_idx: usize| {
        if highlighted {
            t.text_on_accent.alpha(0.55)
        } else {
            theme::graph_lane_color(t.dark, color_idx)
        }
    };

    let mid = COMMIT_ROW_HEIGHT * 0.5;
    let elbow_y = mid + 8.0;
    for &(lane, color_idx) in &graph.incoming {
        if lane > max_lane {
            continue;
        }
        let x = lane as f32 * GRAPH_LANE_W + 7.0;
        rail = rail.child(
            el().absolute(x, 0.0)
                .w(2.0)
                .h(mid)
                .fill(line_color(color_idx)),
        );
    }

    for &(from, to, color_idx) in &graph.outgoing {
        if from > max_lane && to > max_lane {
            continue;
        }
        let c = line_color(color_idx);
        let x1 = from as f32 * GRAPH_LANE_W + 7.0;
        if from == to {
            rail = rail.child(
                el().absolute(x1, mid)
                    .w(2.0)
                    .h(COMMIT_ROW_HEIGHT - mid)
                    .fill(c),
            );
        } else {
            let x2 = to as f32 * GRAPH_LANE_W + 7.0;
            let left = x1.min(x2);
            let right = (x1.max(x2) + 2.0).min(rail_w);
            if from <= max_lane {
                rail = rail.child(
                    el().absolute(x1, mid)
                        .w(2.0)
                        .h((elbow_y - mid) + 2.0)
                        .fill(c),
                );
            }
            if right > left {
                rail = rail.child(el().absolute(left, elbow_y).w(right - left).h(2.0).fill(c));
            }
            if to <= max_lane {
                rail = rail.child(
                    el().absolute(x2, elbow_y)
                        .w(2.0)
                        .h(COMMIT_ROW_HEIGHT - elbow_y)
                        .fill(c),
                );
            }
        }
    }

    let dot_color = if highlighted {
        t.text_on_accent
    } else {
        theme::graph_lane_color(t.dark, graph.color)
    };
    let dot_cx = graph.lane.min(max_lane) as f32 * GRAPH_LANE_W + 8.0;
    let dot = if graph.is_merge {
        let bg = if highlighted {
            t.box_selected_active_bg
        } else {
            t.box_bg
        };
        el().absolute(dot_cx - 4.5, mid - 4.5)
            .size(9.0, 9.0)
            .radius(4.5)
            .fill(bg)
            .border(2.0, dot_color)
    } else {
        el().absolute(dot_cx - 4.0, mid - 4.0)
            .size(8.0, 8.0)
            .radius(4.0)
            .fill(dot_color)
    };
    rail.child(dot)
}

fn ref_pill(t: &GitTheme, raw_ref: &str, on_accent: bool) -> El {
    let (label, is_head) = match raw_ref.strip_prefix("HEAD -> ") {
        Some(branch) => (branch, true),
        None => (raw_ref, raw_ref == "HEAD"),
    };
    let (fill, border_color, ink) = if on_accent {
        (
            t.text_on_accent.alpha(if is_head { 0.24 } else { 0.14 }),
            t.text_on_accent.alpha(if is_head { 0.55 } else { 0.28 }),
            t.text_on_accent,
        )
    } else if is_head {
        (t.accent.alpha(0.14), t.accent.alpha(0.45), t.link)
    } else {
        (t.box_alt_bg, t.border, t.text_secondary)
    };
    row()
        .h(16.0)
        .px(5.0)
        .max_w(TAG_PILL_MAX_W)
        .center()
        .gap(3.0)
        .radius(8.0)
        .fill(fill)
        .border(1.0, border_color)
        .shrink_by(0.0)
        .child(text(label.to_string()).font(FONT_XS).color(ink).truncate())
}

fn overflow_pill(t: &GitTheme, hidden: usize, on_accent: bool) -> El {
    let (fill, border_color, ink) = if on_accent {
        (
            t.text_on_accent.alpha(0.14),
            t.text_on_accent.alpha(0.28),
            t.text_on_accent.alpha(0.85),
        )
    } else {
        (t.box_alt_bg, t.border, t.text_muted)
    };
    row()
        .h(16.0)
        .px(5.0)
        .center()
        .radius(8.0)
        .fill(fill)
        .border(1.0, border_color)
        .shrink_by(0.0)
        .child(text(format!("+{hidden}")).font(FONT_XS).color(ink))
}

/// A 50px commit row: the summary line carries branch refs, tags and the unpushed arrow at its
/// end, so the attribution line under it (avatar, author, relative time) always reads in full.
fn commit_row(
    s: &AppState,
    t: &GitTheme,
    rows: &Rc<Vec<Commit>>,
    i: usize,
    reorderable: bool,
    show_graph: bool,
    branch_rect: Option<[f32; 4]>,
) -> El {
    let Some(commit) = rows.get(i) else {
        return el().w_full().h(COMMIT_ROW_HEIGHT);
    };
    let selected = s.selected_commit_shas.iter().any(|sha| sha == &commit.sha);
    let mut dragged = false;
    let mut squash_target = false;
    let mut insert_before = false;
    let mut insert_after = false;
    if let DragState::HistoryCommits {
        shas,
        hover_squash_index,
        hover_reorder_before,
        ..
    } = &s.drag
    {
        dragged = shas.iter().any(|sha| sha == &commit.sha);
        squash_target = *hover_squash_index == Some(i);
        insert_before = *hover_reorder_before == Some(i);
        insert_after = *hover_reorder_before == Some(rows.len()) && i + 1 == rows.len();
    }
    let highlighted = selected || dragged;
    let fg = if highlighted {
        t.text_on_accent
    } else {
        t.text
    };
    let muted = if highlighted {
        t.text_on_accent.alpha(0.8)
    } else {
        t.text_secondary
    };

    let mut summary = row().w_full().h(16.0).center_y().gap(5.0).child(
        text(&commit.summary)
            .font(FONT_UI_SEMIBOLD)
            .color(fg)
            .truncate()
            .grow(1.0)
            .min_w(0.0),
    );
    if squash_target {
        summary = summary.child(
            row()
                .h(16.0)
                .px(6.0)
                .center()
                .radius(8.0)
                .fill(t.accent)
                .shrink_by(0.0)
                .child(
                    text("Squash into this commit")
                        .font(FONT_XS)
                        .color(t.text_on_accent),
                ),
        );
    } else if commit.is_unpushed {
        summary = summary.child(
            row()
                .size(16.0, 16.0)
                .center()
                .shrink_by(0.0)
                .child(icon(&icons::ARROW_UP, 12.0).color(muted)),
        );
    }

    let badges_row = if !squash_target && (!commit.refs.is_empty() || !commit.tags.is_empty()) {
        const MAX_PILLS_PER_KIND: usize = 2;
        let mut pills = row()
            .w_full()
            .min_w(0.0)
            .h(16.0)
            .center_y()
            .gap(4.0)
            .clip_rounded(0.0);
        for r in commit.refs.iter().take(MAX_PILLS_PER_KIND) {
            pills = pills.child(ref_pill(t, r, highlighted));
        }
        for tag in commit.tags.iter().take(MAX_PILLS_PER_KIND) {
            pills = pills.child(tag_pill(t, tag, highlighted));
        }
        let hidden = commit.refs.len().saturating_sub(MAX_PILLS_PER_KIND)
            + commit.tags.len().saturating_sub(MAX_PILLS_PER_KIND);
        if hidden > 0 {
            pills = pills.child(overflow_pill(t, hidden, highlighted));
        }
        Some(pills)
    } else {
        None
    };

    let meta = row()
        .w_full()
        .h(16.0)
        .center_y()
        .gap(6.0)
        .child(theme::avatar_badge_themed(
            &commit.author_name,
            16.0,
            t.dark,
        ))
        .child(
            text(&commit.author_name)
                .font(FONT_SM_MEDIUM)
                .color(muted)
                .truncate()
                .shrink()
                .min_w(0.0),
        )
        .child(
            text(format_timestamp(
                commit.author_timestamp,
                s.store.prefs.prefer_absolute_dates,
            ))
            .font(FONT_SM_NUM)
            .color(muted)
            .shrink_by(0.0),
        );

    let graph = if show_graph {
        s.commit_graph.get(i)
    } else {
        None
    };
    let (pad_y, row_gap) = if badges_row.is_some() {
        (2.0, 1.0)
    } else {
        (4.0, 2.0)
    };
    let mut text_col = col()
        .grow(1.0)
        .min_w(0.0)
        .h_full()
        .py(pad_y)
        .gap(row_gap)
        .justify_center()
        .child(summary);
    if let Some(pills) = badges_row {
        text_col = text_col.child(pills);
    }
    text_col = text_col.child(meta);
    let inner = if let Some(g) = graph {
        row()
            .w_full()
            .h_full()
            .pl(4.0)
            .pr(SPACING)
            .child(graph_rail(t, g, highlighted))
            .child(text_col.pl(4.0))
    } else {
        row().w_full().h_full().px(SPACING).child(text_col)
    };

    let mut row_el = el()
        .w_full()
        .h(COMMIT_ROW_HEIGHT)
        .fill(if highlighted {
            t.box_selected_active_bg
        } else {
            t.box_bg
        })
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_muted)
        .hover_motion(HOVER_IN, HOVER_OUT)
        .cursor(if dragged {
            Cursor::Grab
        } else {
            Cursor::Pointer
        })
        .child(inner);
    if !highlighted {
        row_el = row_el.hover_fill(t.box_hover_bg);
    }
    if squash_target {
        row_el = row_el.border(1.0, t.accent);
    }
    if insert_before {
        row_el = row_el.child(el().absolute(0.0, 0.0).w_full().h(2.0).fill(t.accent));
    }
    if insert_after {
        row_el = row_el.child(
            el().absolute(0.0, COMMIT_ROW_HEIGHT - 2.0)
                .w_full()
                .h(2.0)
                .fill(t.accent),
        );
    }

    let sha = commit.sha.clone();
    let press_sha = sha.clone();
    let press_rows = rows.clone();
    row_el = row_el.on_press(move |s: &mut AppState, tx: &mut Tx| {
        let mods = tx.mods();
        let prev = s.selected_commit_shas.clone();
        s.select_commit(press_sha.clone(), mods.cmd || mods.ctrl, mods.shift);
        if s.selected_commit_shas != prev {
            s.commit_summary_expanded = false;
        }
        load_visible_commit(s, &press_rows);
    });

    if reorderable {
        let drag_sha = sha.clone();
        let drag_rows = rows.clone();
        row_el = row_el.on_drag(move |s: &mut AppState, drag: &mut Drag, _tx: &mut Tx| {
            let row_h = COMMIT_ROW_HEIGHT;
            let over_branch = |px: f32, py: f32| {
                branch_rect.is_some_and(|r| {
                    px >= r[0] && px <= r[0] + r[2] && py >= r[1] && py <= r[1] + r[3]
                })
            };
            match drag.phase {
                Phase::Down => {
                    if !can_mutate(s) || s.status.is_detached {
                        return;
                    }
                    let mut shas: Vec<String> = if s
                        .selected_commit_shas
                        .iter()
                        .any(|existing| existing == &drag_sha)
                    {
                        drag_rows
                            .iter()
                            .map(|commit| commit.sha.clone())
                            .filter(|sha| s.selected_commit_shas.contains(sha))
                            .collect()
                    } else {
                        Vec::new()
                    };
                    if shas.is_empty() {
                        shas.push(drag_sha.clone());
                    }
                    if shas.iter().any(|sha| is_merge_sha(&drag_rows, sha)) {
                        return;
                    }
                    let [pointer_x, pointer_y] = drag.window_point();
                    s.drag = DragState::HistoryCommits {
                        shas,
                        anchor_index: i,
                        pointer_x,
                        pointer_y,
                        hover_squash_index: None,
                        hover_reorder_before: None,
                        hover_branch_target: over_branch(pointer_x, pointer_y),
                    };
                }
                Phase::Move => {
                    let [pointer_x, pointer_y] = drag.window_point();
                    let Some((shas, anchor_index)) = (match &s.drag {
                        DragState::HistoryCommits {
                            shas, anchor_index, ..
                        } => Some((shas.clone(), *anchor_index)),
                        _ => None,
                    }) else {
                        return;
                    };
                    if !can_mutate(s)
                        || s.status.is_detached
                        || shas.iter().any(|sha| is_merge_sha(&drag_rows, sha))
                    {
                        s.drag = DragState::None;
                        return;
                    }
                    let content_y = i as f32 * row_h + drag.y;
                    let position = content_y / row_h;
                    let over = position.floor();
                    let fraction = position - over;
                    let over_idx = usize::try_from(over as isize).ok();
                    let over_commit = over_idx.and_then(|idx| drag_rows.get(idx));
                    let in_squash_zone = fraction > 0.25 && fraction < 0.75;
                    let over_merge = over_commit.is_some_and(|c| c.parent_shas.len() > 1);
                    let count = drag_rows.len();
                    let mut hover_squash_index = None;
                    let mut hover_reorder_before = None;
                    if let Some(target_commit) = over_commit
                        && in_squash_zone
                        && !over_merge
                        && !shas.iter().any(|sha| sha == &target_commit.sha)
                    {
                        hover_squash_index = over_idx;
                    }
                    if hover_squash_index.is_none() && !(in_squash_zone && over_merge) {
                        let gap = (position.round() as isize).clamp(0, count as isize) as usize;
                        let merges_into_block = (gap > 0
                            && drag_rows
                                .get(gap - 1)
                                .is_some_and(|c| shas.iter().any(|sha| sha == &c.sha)))
                            && (gap < count
                                && drag_rows
                                    .get(gap)
                                    .is_some_and(|c| shas.iter().any(|sha| sha == &c.sha)));
                        if !merges_into_block
                            && !reorder_is_noop(&drag_rows, &shas, gap)
                            && !reorder_hits_merge(&drag_rows, &shas, gap)
                        {
                            hover_reorder_before = Some(gap);
                        }
                    }
                    s.drag = DragState::HistoryCommits {
                        shas,
                        anchor_index,
                        pointer_x,
                        pointer_y,
                        hover_squash_index,
                        hover_reorder_before,
                        hover_branch_target: over_branch(pointer_x, pointer_y),
                    };
                }
                Phase::Up => {
                    let DragState::HistoryCommits {
                        shas,
                        hover_squash_index,
                        hover_reorder_before,
                        hover_branch_target,
                        ..
                    } = std::mem::replace(&mut s.drag, DragState::None)
                    else {
                        return;
                    };
                    if drag.cancelled()
                        || !can_mutate(s)
                        || s.status.is_detached
                        || shas.iter().any(|sha| is_merge_sha(&drag_rows, sha))
                    {
                        return;
                    }
                    if hover_branch_target {
                        s.dialog = Dialog::CherryPick {
                            shas,
                            target_branch: None,
                        };
                        return;
                    }
                    if let Some(index) = hover_squash_index {
                        if let Some(target) = drag_rows.get(index)
                            && target.parent_shas.len() <= 1
                            && !shas.iter().any(|sha| sha == &target.sha)
                        {
                            s.modal_field_1.replace_text(target.summary.clone());
                            s.modal_textarea.clear();
                            s.dialog = Dialog::SquashCommits {
                                target_sha: target.sha.clone(),
                                source_shas: shas.clone(),
                            };
                        }
                        return;
                    }
                    if let Some(gap) = hover_reorder_before {
                        if reorder_is_noop(&drag_rows, &shas, gap)
                            || reorder_hits_merge(&drag_rows, &shas, gap)
                        {
                            return;
                        }
                        if let Some(repo_path) = s.active_repo_path() {
                            // The move lands immediately older than `before_sha`: gap 0 is the
                            // newest commit (the end of the rebase todo), otherwise walk backward
                            // to the nearest unmoved row above the gap.
                            let before_sha = drag_rows[..gap.min(drag_rows.len())]
                                .iter()
                                .rev()
                                .find(|c| !shas.iter().any(|sha| sha == &c.sha))
                                .map(|c| c.sha.clone());
                            // `drag_rows` is newest-first, while `ReorderCommits` emits
                            // `moved_shas` verbatim into Git's oldest-first rebase todo.
                            let mut moved_shas = shas;
                            moved_shas.reverse();
                            s.send_bg(BgCommand::ReorderCommits {
                                repo_path,
                                moved_shas,
                                before_sha,
                            });
                        }
                    }
                }
            }
        });
    }

    let menu_sha = sha.clone();
    let menu_rows = rows.clone();
    row_el.on_secondary_press(move |s: &mut AppState, press: PointerPress, _tx: &mut Tx| {
        if !s
            .selected_commit_shas
            .iter()
            .any(|existing| existing == &menu_sha)
        {
            let prev = s.selected_commit_shas.clone();
            s.select_commit(menu_sha.clone(), false, false);
            if s.selected_commit_shas != prev {
                s.commit_summary_expanded = false;
            }
        }
        load_visible_commit(s, &menu_rows);
        let mutable = can_mutate(s);
        let linear_branch_view = is_linear_branch_view(s);
        let head_commit = s.commits.first();
        let head_matches = s
            .status
            .head_sha
            .as_deref()
            .is_none_or(|head_sha| head_sha == menu_sha);
        let head = linear_branch_view
            && head_matches
            && head_commit.is_some_and(|commit| commit.sha == menu_sha);
        let commit_pos = s.commits.iter().position(|c| c.sha == menu_sha);
        let target_commit = commit_pos
            .and_then(|pos| s.commits.get(pos))
            .or_else(|| menu_rows.iter().find(|c| c.sha == menu_sha));
        let can_amend = mutable && head;
        let can_undo = mutable
            && linear_branch_view
            && head
            && head_commit.is_some_and(|commit| commit.is_unpushed);
        let has_parent = target_commit.is_some_and(|c| !c.parent_shas.is_empty());
        let is_merge = target_commit.is_some_and(|c| c.parent_shas.len() > 1);
        let can_reword = mutable && linear_branch_view && (!is_merge || head);
        let can_drop = mutable && linear_branch_view && has_parent && (!is_merge || head);
        let can_reset = mutable && linear_branch_view;
        let can_revert = mutable;
        let fixup_target_sha = if linear_branch_view {
            commit_pos.and_then(|pos| {
                let c = s.commits.get(pos)?;
                if !c.is_unpushed || c.parent_shas.len() > 1 {
                    return None;
                }
                let prev = s.commits.get(pos + 1)?;
                c.parent_shas
                    .first()
                    .is_some_and(|p| p == &prev.sha)
                    .then(|| prev.sha.clone())
            })
        } else {
            None
        };
        let multi = mutable && s.selected_commit_shas.len() > 1 && selection_contiguous(s);
        let forge_name = s
            .selected_repo()
            .map(|repo| repo.forge_name())
            .unwrap_or("GitHub");
        let on_forge = s
            .selected_repo()
            .and_then(|repo| repo.github_owner_repo())
            .is_some();
        let selected = s.selected_commit_shas.clone();
        let sha = menu_sha.clone();
        let mut items = vec![
            menu_item("Amend commit", can_amend, ContextMenuAction::AmendCommit),
            menu_item(
                "Reword Commit…",
                can_reword,
                ContextMenuAction::RewordCommit(sha.clone()),
            ),
            menu_item("Undo commit", can_undo, ContextMenuAction::UndoCommit),
        ];
        if let Some(target_sha) = fixup_target_sha {
            items.push(menu_item(
                "Fixup into Previous Commit",
                mutable,
                ContextMenuAction::FixupCommit {
                    source_sha: sha.clone(),
                    target_sha,
                },
            ));
        }
        items.push(menu_item_danger(
            "Drop Commit…",
            can_drop,
            ContextMenuAction::DropCommit(sha.clone()),
        ));
        items.extend([
            ContextMenuItem::Separator,
            menu_item(
                "Reset to commit (mixed)",
                can_reset,
                ContextMenuAction::ResetCommit(sha.clone(), ResetMode::Mixed),
            ),
            menu_item(
                "Reset to commit (soft)",
                can_reset,
                ContextMenuAction::ResetCommit(sha.clone(), ResetMode::Soft),
            ),
            menu_item(
                "Checkout commit",
                mutable,
                ContextMenuAction::CheckoutCommit(sha.clone()),
            ),
            ContextMenuItem::Separator,
            menu_item(
                "Squash selected commits",
                multi,
                ContextMenuAction::SquashSelectedCommits,
            ),
            menu_item(
                "Cherry-pick commit",
                mutable,
                ContextMenuAction::CherryPickCommits(selected),
            ),
            menu_item(
                "Revert commit",
                can_revert,
                ContextMenuAction::RevertCommit(sha.clone()),
            ),
            ContextMenuItem::Separator,
            menu_item(
                "Create branch from commit",
                mutable,
                ContextMenuAction::CreateBranchFromCommit(sha.clone()),
            ),
            menu_item(
                "Create tag on commit",
                mutable,
                ContextMenuAction::CreateTagOnCommit(sha.clone()),
            ),
            ContextMenuItem::Separator,
            menu_item(
                "Copy SHA",
                true,
                ContextMenuAction::CopyCommitSha(sha.clone()),
            ),
            menu_item(
                &format!("View on {forge_name}"),
                on_forge,
                ContextMenuAction::ViewCommitOnGitHub(sha),
            ),
        ]);
        s.context_menu = Some(ContextMenuState {
            x: press.x,
            y: press.y,
            items,
        });
    })
}

fn menu_item(label: &str, enabled: bool, action: ContextMenuAction) -> ContextMenuItem {
    ContextMenuItem::Action {
        label: label.to_string(),
        shortcut: None,
        danger: false,
        enabled,
        action,
    }
}

fn menu_item_danger(label: &str, enabled: bool, action: ContextMenuAction) -> ContextMenuItem {
    ContextMenuItem::Action {
        label: label.to_string(),
        shortcut: None,
        danger: true,
        enabled,
        action,
    }
}

/// GitHub Desktop's commit summary: the title (with Expand when there is a body), a one-line
/// body preview or the full body, then one metadata line with the author and co-author
/// avatars, the copyable short SHA, the tags, the file count and the line stats.
fn commit_header(s: &AppState, t: &GitTheme, details: &CommitDetails) -> El {
    let commit = &details.commits[0];
    let expanded = s.commit_summary_expanded;
    let body = commit.body.trim();
    let has_body = !body.is_empty();

    let mut title = row().w_full().center_y().gap(8.0).child(
        text(&commit.summary)
            .font(FONT_MD)
            .color(t.text)
            .truncate()
            .grow(1.0)
            .min_w(0.0)
            .selectable(true),
    );
    if has_body {
        title = title.child(
            row()
                .key("history-expand-toggle")
                .h(22.0)
                .pl(4.0)
                .pr(7.0)
                .center()
                .gap(3.0)
                .radius(RADIUS_SM)
                .cursor(Cursor::Pointer)
                .hover_fill(t.hover_overlay)
                .hover_motion(HOVER_IN, HOVER_OUT)
                .on_press(move |s: &mut AppState| {
                    s.commit_summary_expanded = !s.commit_summary_expanded;
                })
                .child(
                    icon(
                        if expanded {
                            &icons::CHEVRON_DOWN
                        } else {
                            &icons::CHEVRON_RIGHT
                        },
                        12.0,
                    )
                    .color(t.text_secondary),
                )
                .child(
                    text(if expanded { "Collapse" } else { "Expand" })
                        .font(FONT_SM_MEDIUM)
                        .color(t.text_secondary),
                ),
        );
    }

    let mut header = col()
        .key("commit-summary")
        .w_full()
        .fill(t.box_alt_bg)
        .px(16.0)
        .pt(12.0)
        .pb(10.0)
        .gap(6.0)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border)
        .child(title);
    if has_body {
        header = header.child(if expanded {
            text(body)
                .font(FONT_UI)
                .color(t.text_secondary)
                .wrap()
                .selectable(true)
        } else {
            text(body.lines().next().unwrap_or_default().to_string())
                .font(FONT_UI)
                .color(t.text_secondary)
                .truncate()
        });
    }

    // Overlapping avatars for the author and every co-author, then the names.
    let mut avatars = row().center_y().shrink_by(0.0);
    for (index, name) in std::iter::once(commit.author_name.as_str())
        .chain(commit.co_authors.iter().map(|c| c.name.as_str()))
        .enumerate()
    {
        let mut badge = row()
            .size(18.0, 18.0)
            .radius(9.0)
            .center()
            .fill(t.box_alt_bg)
            .child(theme::avatar_badge_themed(name, 16.0, t.dark));
        if index > 0 {
            badge = badge.ml(-5.0);
        }
        avatars = avatars.child(badge);
    }
    let mut names = row().gap(4.0).center_y().min_w(0.0).shrink().child(
        text(&commit.author_name)
            .font(FONT_SM_MEDIUM)
            .color(t.text)
            .truncate(),
    );
    for co_author in &commit.co_authors {
        names = names
            .child(text("and").font(FONT_SM).color(t.text_muted))
            .child(
                text(&co_author.name)
                    .font(FONT_SM_MEDIUM)
                    .color(t.text)
                    .truncate(),
            );
    }
    let author_meta = row()
        .center_y()
        .gap(6.0)
        .min_w(0.0)
        .shrink()
        .child(avatars)
        .child(names)
        .child(
            text(format!(
                "committed {}",
                format_timestamp(commit.author_timestamp, s.store.prefs.prefer_absolute_dates)
            ))
            .font(FONT_SM)
            .color(t.text_secondary)
            .shrink_by(0.0),
        );
    let mut badges_meta = row().center_y().gap(6.0).flex_wrap().child(sha_pill(
        t,
        &commit.short_sha,
        commit.sha.clone(),
    ));
    for tag in &commit.tags {
        badges_meta = badges_meta.child(tag_pill(t, tag, false));
    }
    badges_meta = badges_meta.child(commit_stats(t, details));
    let meta = row()
        .w_full()
        .center_y()
        .flex_wrap()
        .gap(6.0)
        .child(author_meta)
        .child(row().grow(1.0).min_w(8.0))
        .child(badges_meta);
    header.child(meta)
}

fn multi_commit_header(s: &AppState, t: &GitTheme, details: &CommitDetails) -> El {
    let count = details.commits.len();
    let contiguous = selection_contiguous(s);
    let mutable = can_mutate(s);
    let can_squash = contiguous && mutable && !s.status.is_detached;
    let all_shas: Vec<String> = details
        .commits
        .iter()
        .map(|commit| commit.sha.clone())
        .collect();
    let target_sha = all_shas.last().cloned().unwrap_or_default();
    let target_summary = details
        .commits
        .last()
        .map(|commit| commit.summary.clone())
        .unwrap_or_default();
    let source_shas = all_shas[..all_shas.len().saturating_sub(1)].to_vec();
    let cherry_pick_shas = all_shas;

    let mut header = col()
        .key("commit-summary")
        .w_full()
        .fill(t.box_alt_bg)
        .px(16.0)
        .py(12.0)
        .gap(8.0)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border)
        .child(
            row()
                .w_full()
                .center_y()
                .gap(8.0)
                .child(
                    text(format!("{count} commits selected"))
                        .font(FONT_MD)
                        .color(t.text)
                        .grow(1.0)
                        .min_w(0.0),
                )
                .child(secondary_button(
                    t,
                    "history-squash-selected",
                    "Squash",
                    can_squash,
                    move |s: &mut AppState, _tx: &mut Tx| {
                        if !can_mutate(s) || s.status.is_detached || !selection_contiguous(s) {
                            return;
                        }
                        s.modal_field_1.replace_text(target_summary.clone());
                        s.modal_textarea.clear();
                        s.dialog = Dialog::SquashCommits {
                            target_sha: target_sha.clone(),
                            source_shas: source_shas.clone(),
                        };
                    },
                ))
                .child(secondary_button(
                    t,
                    "history-cherry-pick-selected",
                    "Cherry-pick",
                    mutable,
                    move |s: &mut AppState, _tx: &mut Tx| {
                        if !can_mutate(s) {
                            return;
                        }
                        s.dialog = Dialog::CherryPick {
                            shas: cherry_pick_shas.clone(),
                            target_branch: None,
                        };
                    },
                )),
        );
    if !contiguous {
        header = header.child(
            text("Squash needs a contiguous range of commits.")
                .font(FONT_SM)
                .color(t.text_secondary),
        );
    }
    header.child(row().w_full().child(commit_stats(t, details)))
}

/// File count and line stats with tabular numerals.
fn commit_stats(t: &GitTheme, details: &CommitDetails) -> El {
    let files = details.files.len();
    row()
        .center_y()
        .gap(8.0)
        .child(
            row()
                .gap(4.0)
                .center_y()
                .child(icon(&icons::FILE, 12.0).color(t.text_muted))
                .child(
                    text(format!("{files} file{}", if files == 1 { "" } else { "s" }))
                        .font(FONT_SM_NUM)
                        .color(t.text_secondary),
                ),
        )
        .child(
            text(format!("+{}", details.total_additions))
                .font(FONT_SM_NUM)
                .color(t.diff_add_text),
        )
        .child(
            text(format!("-{}", details.total_deletions))
                .font(FONT_SM_NUM)
                .color(t.diff_del_text),
        )
}

/// The short SHA as a copy button (Rune mono, copy glyph, quiet hover).
fn sha_pill(t: &GitTheme, short_sha: &str, sha: String) -> El {
    row()
        .key("history-sha")
        .h(20.0)
        .px(6.0)
        .center()
        .gap(4.0)
        .radius(RADIUS_SM)
        .fill(t.raised_bg)
        .border(1.0, t.border)
        .cursor(Cursor::Pointer)
        .hover_fill(t.secondary_btn_hover_bg)
        .hover_motion(HOVER_IN, HOVER_OUT)
        .press_scale(0.97)
        .on_press(move |s: &mut AppState| {
            s.copy_text(sha.clone(), "Copied commit SHA");
        })
        .child(icon(&icons::COPY, 11.0).color(t.text_muted))
        .child(text(short_sha).font(FONT_MONO_SM).color(t.text_secondary))
}

fn tag_pill(t: &GitTheme, tag: &str, on_accent: bool) -> El {
    let (fill, ink) = if on_accent {
        (t.text_on_accent.alpha(0.18), t.text_on_accent)
    } else {
        (t.badge_bg, t.text)
    };
    row()
        .h(16.0)
        .px(5.0)
        .max_w(TAG_PILL_MAX_W)
        .center()
        .gap(3.0)
        .radius(8.0)
        .fill(fill)
        .shrink_by(0.0)
        .child(icon(&icons::TAG, 10.0).color(if on_accent { ink } else { t.text_secondary }))
        .child(text(tag).font(FONT_XS).color(ink).truncate())
}

fn commit_files(s: &AppState, t: &GitTheme, details: &CommitDetails) -> El {
    let theme = *t;
    let files = Rc::new(details.files.clone());
    let shas = Rc::new(
        details
            .commits
            .iter()
            .map(|commit| commit.sha.clone())
            .collect::<Vec<String>>(),
    );
    let file_count = files.len();
    let tree_view = s.store.prefs.history_tree_view;
    let version = commit_files_version(s, details);
    let header_label = format!(
        "{file_count} changed file{}",
        if file_count == 1 { "" } else { "s" }
    );
    let header = row()
        .key("commit-files-header")
        .w_full()
        .h(FILE_ROW_HEIGHT)
        .pl(SPACING)
        .pr(6.0)
        .gap(6.0)
        .center_y()
        .fill(t.box_alt_bg)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border)
        .child(
            text(header_label)
                .font(FONT_UI_NUM)
                .color(t.text_secondary)
                .truncate()
                .grow(1.0)
                .min_w(0.0),
        )
        .child(
            theme::icon_button(
                t,
                "history-tree-toggle",
                if tree_view {
                    &icons::LIST_UNORDERED
                } else {
                    &icons::LIST_TREE
                },
                22.0,
                tree_view,
                |s: &mut AppState| {
                    s.store.prefs.history_tree_view = !s.store.prefs.history_tree_view;
                    s.history_revision = s.history_revision.wrapping_add(1);
                    s.save_prefs();
                },
            )
            .label("Toggle file tree view"),
        );

    let list = if tree_view {
        let all_indices: Vec<usize> = (0..files.len()).collect();
        let tree_rows = Rc::new(file_tree::build_tree_rows(
            &files,
            &all_indices,
            &s.collapsed_history_dirs,
        ));
        let keys: Rc<Vec<String>> = Rc::new(
            tree_rows
                .iter()
                .map(|r| match r {
                    TreeRow::Folder { key, .. } => format!("commit-dir:{key}"),
                    TreeRow::File { file_index, .. } => files
                        .get(*file_index)
                        .map(|f| format!("commit-file:{}", f.path))
                        .unwrap_or_else(|| format!("commit-file-idx:{file_index}")),
                })
                .collect(),
        );
        let count = tree_rows.len();
        let build_rows = tree_rows;
        col()
            .key("commit-file-rows")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                count,
                FILE_ROW_HEIGHT,
                move |_s: &AppState, i: usize| Cow::Owned(keys.get(i).cloned().unwrap_or_default()),
                move |s: &AppState, i: usize| match build_rows.get(i) {
                    Some(TreeRow::Folder {
                        key,
                        display,
                        depth,
                        collapsed,
                        file_indices,
                    }) => commit_folder_row(
                        &theme,
                        key,
                        display,
                        *depth,
                        *collapsed,
                        file_indices.len(),
                    ),
                    Some(TreeRow::File {
                        file_index,
                        name,
                        depth,
                    }) => {
                        let Some(file) = files.get(*file_index) else {
                            return el().w_full().h(FILE_ROW_HEIGHT);
                        };
                        let active = s.active_commit_file.as_deref() == Some(file.path.as_str());
                        commit_file_row(&theme, file, &shas, active, Some((name.as_str(), *depth)))
                    }
                    None => el().w_full().h(FILE_ROW_HEIGHT),
                },
            )
            .virtual_rows_version(version)
    } else {
        let keys: Rc<Vec<String>> = Rc::new(
            files
                .iter()
                .map(|f| format!("commit-file-{}", f.path))
                .collect(),
        );
        let count = files.len();
        let build_files = files;
        col()
            .key("commit-file-rows")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                count,
                FILE_ROW_HEIGHT,
                move |_s: &AppState, i: usize| Cow::Owned(keys.get(i).cloned().unwrap_or_default()),
                move |s: &AppState, i: usize| {
                    let Some(file) = build_files.get(i) else {
                        return el().w_full().h(FILE_ROW_HEIGHT);
                    };
                    let active = s.active_commit_file.as_deref() == Some(file.path.as_str());
                    commit_file_row(&theme, file, &shas, active, None)
                },
            )
            .virtual_rows_version(version)
    };

    col()
        .key("commit-files")
        .w(s.commit_files_width)
        .h_full()
        .fill(t.bg)
        .border_sides([0.0, 1.0, 0.0, 0.0], t.border)
        .child(header)
        .child(
            col()
                .key("commit-files-scroll")
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .child(list),
        )
}

fn commit_folder_row(
    t: &GitTheme,
    folder_key: &str,
    display: &str,
    depth: usize,
    collapsed: bool,
    descendants: usize,
) -> El {
    let toggle_key = folder_key.to_string();
    let indent = SPACING + depth as f32 * 14.0;
    row()
        .w_full()
        .h(FILE_ROW_HEIGHT)
        .pl(indent)
        .pr(SPACING)
        .gap(6.0)
        .center_y()
        .cursor(Cursor::Pointer)
        .hover_fill(t.box_hover_bg)
        .hover_motion(HOVER_IN, HOVER_OUT)
        .on_press(move |s: &mut AppState| {
            if !s.collapsed_history_dirs.remove(&toggle_key) {
                s.collapsed_history_dirs.insert(toggle_key.clone());
            }
            s.history_revision = s.history_revision.wrapping_add(1);
        })
        .child(
            icon(
                if collapsed {
                    &icons::CHEVRON_RIGHT
                } else {
                    &icons::CHEVRON_DOWN
                },
                12.0,
            )
            .color(t.text_secondary),
        )
        .child(icon(&icons::FOLDER, 14.0).color(t.text_secondary))
        .child(
            text(display.to_string())
                .font(FONT_UI_MEDIUM)
                .color(t.text)
                .truncate()
                .grow(1.0)
                .min_w(0.0),
        )
        .child(
            text(descendants.to_string())
                .font(FONT_XS)
                .color(t.text_muted)
                .shrink_by(0.0),
        )
}

fn commit_file_row(
    t: &GitTheme,
    file: &FileChange,
    shas: &Rc<Vec<String>>,
    active: bool,
    tree: Option<(&str, usize)>,
) -> El {
    let path = file.path.clone();
    let menu_path = file.path.clone();
    let file_deleted = file.status == FileStatusKind::Deleted;
    let change = file.clone();
    let commit_shas = shas.clone();

    let (label, left_pad) = match tree {
        Some((name, depth)) => (
            text(name.to_string())
                .font(FONT_UI_MEDIUM)
                .color(t.text)
                .truncate()
                .grow(1.0)
                .min_w(0.0),
            SPACING + depth as f32 * 14.0,
        ),
        None => (
            match file.old_path.as_deref() {
                Some(old) => row()
                    .grow(1.0)
                    .min_w(0.0)
                    .gap(4.0)
                    .center_y()
                    .child(theme::path_text(old, t.text_muted, t.text_muted, 530.0).shrink())
                    .child(text("→").font(FONT_UI).color(t.text_muted))
                    .child(theme::path_text(&file.path, t.text_secondary, t.text, 530.0).grow(1.0)),
                None => theme::path_text(&file.path, t.text_secondary, t.text, 530.0).grow(1.0),
            },
            SPACING,
        ),
    };

    let mut meta = row()
        .w_full()
        .h_full()
        .pl(left_pad)
        .pr(SPACING)
        .center_y()
        .gap(6.0)
        .child(label);
    if file.additions > 0 {
        meta = meta.child(
            text(format!("+{}", file.additions))
                .font(FONT_SM_NUM)
                .color(t.diff_add_text)
                .shrink_by(0.0),
        );
    }
    if file.deletions > 0 {
        meta = meta.child(
            text(format!("-{}", file.deletions))
                .font(FONT_SM_NUM)
                .color(t.diff_del_text)
                .shrink_by(0.0),
        );
    }
    meta = meta.child(
        icon(t.status_icon(file.status), 16.0)
            .color(t.status_color(file.status))
            .shrink_by(0.0),
    );

    el().w_full()
        .h(FILE_ROW_HEIGHT)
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
        .on_press(move |s: &mut AppState, _tx: &mut Tx| {
            s.active_commit_file = Some(path.clone());
            if s.fixture_mode {
                return;
            }
            s.commit_file_diff = None;
            if let Some(repo_path) = s.active_repo_path() {
                let context_lines = s.context_lines_for(&change.path);
                let seq = s.send_bg_tracked(BgCommand::LoadCommitFileDiff {
                    repo_path,
                    commit_shas: (*commit_shas).clone(),
                    file: change.clone(),
                    hide_whitespace: s.store.prefs.hide_whitespace_history,
                    context_lines,
                    force_large: false,
                });
                s.pending_commit_diff_seq.set(seq);
            }
        })
        .on_secondary_press(move |s: &mut AppState, press: PointerPress, _tx: &mut Tx| {
            let file_manager = theme::os_file_manager_name();
            let p = menu_path.clone();
            let missing = s.selected_repo().is_none_or(|r| r.missing);
            let can_open = !missing && !file_deleted;
            s.context_menu = Some(ContextMenuState {
                x: press.x,
                y: press.y,
                items: vec![
                    menu_item(
                        "Open in External Editor",
                        can_open,
                        ContextMenuAction::OpenFileInEditor(p.clone()),
                    ),
                    menu_item(
                        &format!("Show in {file_manager}"),
                        can_open,
                        ContextMenuAction::RevealFile(p.clone()),
                    ),
                    ContextMenuItem::Separator,
                    menu_item(
                        "Copy Full Path",
                        true,
                        ContextMenuAction::CopyFilePath(p.clone()),
                    ),
                    menu_item(
                        "Copy Relative Path",
                        true,
                        ContextMenuAction::CopyRelativePath(p.clone()),
                    ),
                    ContextMenuItem::Separator,
                    menu_item(
                        "View File History…",
                        !missing,
                        ContextMenuAction::ViewFileHistory(p),
                    ),
                ],
            });
        })
        .child(meta)
}

/// A 5px grip centred on the file list's hairline, laid over both panes so there is no gap
/// between them; it lights the hairline in the accent on hover.
fn resize_grip(t: &GitTheme, files_w: f32) -> El {
    el().key("commit-files-resize-grip")
        .absolute(files_w - 3.0, 0.0)
        .w(5.0)
        .h_full()
        .cursor(Cursor::ResizeColumn)
        .hover_fill(t.accent.alpha(0.45))
        .hover_motion(HOVER_IN, HOVER_OUT)
        .on_drag(
            |s: &mut AppState, drag: &mut Drag, tx: &mut Tx| match drag.phase {
                Phase::Down => {
                    s.dragging_commit_files_resize = true;
                    drag.data = s.commit_files_width;
                }
                Phase::Move => {
                    tx.instant();
                    let next = (drag.data + drag.dx).clamp(COMMIT_FILES_MIN_W, COMMIT_FILES_MAX_W);
                    if (next - s.commit_files_width).abs() > 0.5 {
                        s.commit_files_width = next;
                    }
                }
                Phase::Up => {
                    s.dragging_commit_files_resize = false;
                    if drag.cancelled() {
                        s.commit_files_width = drag.data;
                        return;
                    }
                    s.store.prefs.commit_files_width = s.commit_files_width.round() as u32;
                    s.save_prefs();
                }
            },
        )
}
