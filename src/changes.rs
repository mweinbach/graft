//! Changes sidebar tab (filter, tri-state header, virtualized changed files, stash drawer,
//! GitHub Desktop's commit composer with co-authors, amend and autocomplete, Undo Commit
//! banner) plus the right-pane No Local Changes view with its suggested next actions.

use std::borrow::Cow;
use std::collections::BTreeSet;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use crate::git::{
    AutocompleteItem, CoAuthor, FileChange, FileStatusKind, LineSelection, UndoCommitInfo, github,
    persist,
};
use rune::{
    Color, Cursor, El, GrowthSpec, Icon, Key, KeyEvent, Mods, PointerPress, ScrollSpec, Transition,
    Tx, col, el, icon, row, spacer, text,
};

use crate::file_tree::{self, TreeRow};
use crate::icons;
use crate::state::{
    AppState, BgCommand, ContextMenuAction, ContextMenuItem, ContextMenuState, open_external_url,
};
use crate::theme::{
    self, CONTROL_HEIGHT, FILE_ROW_HEIGHT, FONT_SM, FONT_SM_MEDIUM, FONT_SM_SEMIBOLD, FONT_UI,
    FONT_UI_MEDIUM, FONT_UI_NUM, FONT_UI_SEMIBOLD, FONT_XL, FONT_XS, GitTheme, HOVER_IN, HOVER_OUT,
    RADIUS, RADIUS_SM, SPACING, SPACING_HALF, SPRING_PANEL, SPRING_UNDO,
};

/// GitHub Desktop's 50-character summary guideline and 72-character hard wrap guideline.
const SUMMARY_SOFT_LIMIT: usize = 50;
const SUMMARY_HARD_LIMIT: usize = 72;
const AVATAR_SIZE: f32 = 26.0;

pub fn sidebar(s: &AppState, t: &GitTheme) -> El {
    let mut root = col()
        .key("changes-sidebar")
        .w_full()
        .fill(t.box_bg)
        .child(changed_files_header(s, t));

    if s.show_changes_filter {
        root = root.child(filter_bar(s, t));
    }

    root = root.child(changed_files_list(s, t));

    if !s.status.stashes.is_empty() {
        root = root.child(stash_bar(s, t));
    }

    let hidden = hidden_included_count(s);
    if hidden > 0 {
        root = root.child(hidden_changes_notice(t, hidden));
    }

    root = root.child(commit_box(s, t));

    if let Some(info) = &s.undo_commit {
        root = root.child(undo_commit_banner(s, info, t));
    }

    root.child(theme::sidebar_divider(t))
}

/// One suggested next action, as GitHub Desktop's blank slate lists them.
struct Suggestion {
    key: &'static str,
    title: String,
    description: Option<String>,
    settings_link: Option<&'static str>,
    menu: &'static str,
    shortcut: &'static [&'static str],
    button: String,
    primary: bool,
    enabled: bool,
    action: Box<dyn Fn(&mut AppState)>,
}

/// GitHub Desktop's No Local Changes view: a light 26px headline, then the suggested actions in
/// one bordered group (the primary one, tinted, in its own group above).
pub fn no_changes_view(s: &AppState, t: &GitTheme) -> El {
    let mut suggestions: Vec<Suggestion> = Vec::new();
    let ahead = s.status.ahead_behind.ahead;
    let branch = s.current_branch_name().to_string();
    let mac = theme::mac_keys();
    let file_manager = theme::os_file_manager_name();
    let has_local_repo =
        s.active_repo_path().is_some() && s.selected_repo().is_some_and(|r| !r.missing);
    let forge_name = s
        .selected_repo()
        .map(|r| r.forge_name())
        .unwrap_or("GitHub");

    if ahead > 0 {
        suggestions.push(Suggestion {
            key: "suggested-push",
            title: "Push commits to the origin remote".into(),
            description: Some(format!(
                "You have {ahead} local commit{} waiting to be pushed to {forge_name}.",
                if ahead == 1 { "" } else { "s" }
            )),
            settings_link: None,
            menu: "Always available in the toolbar for local commits or",
            shortcut: if mac { &["⌘", "P"] } else { &["Ctrl", "P"] },
            button: "Push origin".into(),
            primary: true,
            enabled: has_local_repo
                && s.progress.is_none()
                && !s.status.is_detached
                && !s.status.is_unborn,
            action: Box::new(|s: &mut AppState| {
                if s.progress.is_some()
                    || s.selected_repo().is_none_or(|r| r.missing)
                    || s.status.is_detached
                    || s.status.is_unborn
                    || s.status.current_branch.is_none()
                {
                    return;
                }
                crate::toolbar::push_or_publish(s);
            }),
        });
    }

    if !s.status.stashes.is_empty() {
        suggestions.push(Suggestion {
            key: "suggested-view-stash",
            title: "View your stashed changes".into(),
            description: Some("Restore them, or discard them once you no longer need them.".into()),
            settings_link: None,
            menu: "Find them at the bottom of the Changes tab",
            shortcut: &[],
            button: "View stash".into(),
            primary: ahead == 0,
            enabled: true,
            action: Box::new(open_stash),
        });
    }

    if let Some(pr) = s.active_pr() {
        let url = pr.html_url.clone();
        suggestions.push(Suggestion {
            key: "suggested-view-pr",
            title: format!("Pull request #{} is open for {branch}", pr.number),
            description: Some(pr.title.clone()),
            settings_link: None,
            menu: "Branch menu",
            shortcut: &[],
            button: "View Pull Request".into(),
            primary: false,
            enabled: true,
            action: Box::new(move |_s: &mut AppState| open_external_url(&url)),
        });
    } else if create_pull_request_url(s).is_some() {
        suggestions.push(Suggestion {
            key: "suggested-create-pr",
            title: "Create a Pull Request from your current branch".into(),
            description: Some(format!(
                "The {branch} branch is ready to be reviewed on {forge_name}."
            )),
            settings_link: None,
            menu: "Branch menu or",
            shortcut: if mac { &["⌘", "R"] } else { &["Ctrl", "R"] },
            button: "Create Pull Request".into(),
            primary: false,
            enabled: true,
            action: Box::new(|s: &mut AppState| {
                s.execute_context_action(ContextMenuAction::OpenCreatePrDialog)
            }),
        });
    }

    let editor = s.selected_editor().map(|e| e.name.clone());
    suggestions.push(Suggestion {
        key: "suggested-editor",
        title: "Open the repository in your external editor".into(),
        description: Some("Select your editor in ".into()),
        settings_link: Some("Settings"),
        menu: "Repository menu or",
        shortcut: if mac {
            &["⌘", "⇧", "A"]
        } else {
            &["Ctrl", "Shift", "A"]
        },
        button: editor
            .map(|name| format!("Open in {name}"))
            .unwrap_or_else(|| "Open in Editor".into()),
        primary: false,
        enabled: has_local_repo,
        action: Box::new(|s: &mut AppState| {
            if s.selected_repo().is_some_and(|r| !r.missing)
                && let Some(path) = s.active_repo_path()
            {
                s.open_path_in_editor(&path);
            }
        }),
    });

    suggestions.push(Suggestion {
        key: "suggested-reveal",
        title: format!("View the files of your repository in {file_manager}"),
        description: None,
        settings_link: None,
        menu: "Repository menu",
        shortcut: &[],
        button: format!("Show in {file_manager}"),
        primary: false,
        enabled: has_local_repo,
        action: Box::new(|s: &mut AppState| {
            if s.selected_repo().is_some_and(|r| !r.missing)
                && let Some(path) = s.active_repo_path()
                && let Err(err) = persist::reveal_in_file_manager(&path)
            {
                s.push_toast(format!("Couldn't reveal the repository: {err}"), true);
            }
        }),
    });

    if s.selected_repo()
        .and_then(|repo| github::web_repo_url_for_host(&repo.host))
        .is_some()
    {
        suggestions.push(Suggestion {
            key: "suggested-github",
            title: format!("Open the repository page on {forge_name} in your browser"),
            description: None,
            settings_link: None,
            menu: "Repository menu or",
            shortcut: if mac {
                &["⌘", "⇧", "G"]
            } else {
                &["Ctrl", "Shift", "G"]
            },
            button: format!("View on {forge_name}"),
            primary: false,
            enabled: true,
            action: Box::new(|s: &mut AppState| {
                s.execute_context_action(ContextMenuAction::ViewRepoOnGitHub)
            }),
        });
    }

    suggestions.push(Suggestion {
        key: "suggested-shell",
        title: "Open the repository in your terminal".into(),
        description: Some("Select your shell in ".into()),
        settings_link: Some("Settings"),
        menu: "Repository menu or",
        shortcut: if mac { &["⌃", "`"] } else { &["Ctrl", "`"] },
        button: "Open in Terminal".into(),
        primary: false,
        enabled: has_local_repo,
        action: Box::new(crate::toolbar::open_in_terminal),
    });

    let (primary, rest): (Vec<Suggestion>, Vec<Suggestion>) =
        suggestions.into_iter().partition(|item| item.primary);

    let header = row()
        .key("no-changes-header")
        .w_full()
        .gap(20.0)
        .items_end()
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(6.0)
                .child(text("No local changes").font(FONT_XL).color(t.text))
                .child(
                    text(
                        "There are no uncommitted changes in this repository. Here are some \
                         friendly suggestions for what to do next.",
                    )
                    .font(FONT_UI)
                    .color(t.text_secondary)
                    .wrap(),
                ),
        )
        .child(icon(&icons::EMPTY_CHANGES, 76.0).color(if t.dark {
            t.text_muted.alpha(0.55)
        } else {
            t.accent.alpha(0.38)
        }));

    let mut content = col()
        .key("suggested-next-actions")
        .w_full()
        .max_w(580.0)
        .gap(12.0)
        .child(header.mb(12.0));
    if !primary.is_empty() {
        content = content.child(suggestion_group(t, "suggested-primary", primary));
    }
    if !rest.is_empty() {
        content = content.child(suggestion_group(t, "suggested-others", rest));
    }

    col()
        .key("no-local-changes")
        .w_full()
        .h_full()
        .fill(t.bg)
        .pt(52.0)
        .px(44.0)
        .pb(40.0)
        .items_center()
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(content)
}

fn suggestion_group(t: &GitTheme, key: &str, items: Vec<Suggestion>) -> El {
    let count = items.len();
    // An outer 1px ring rather than a border: the rows' own fills would paint over a border.
    let mut group = col()
        .key(key)
        .w_full()
        .radius(RADIUS)
        .fill(t.bg)
        .box_shadow(rune::Shadow {
            spread: 1.0,
            color: t.border,
            ..Default::default()
        });
    for (index, item) in items.into_iter().enumerate() {
        group = group.child(suggestion_row(t, item, index + 1 < count));
    }
    group
}

fn suggestion_row(t: &GitTheme, item: Suggestion, divider: bool) -> El {
    let mut text_col = col()
        .grow(1.0)
        .min_w(0.0)
        .gap(3.0)
        .child(text(item.title).font(FONT_UI_SEMIBOLD).color(t.text).wrap());
    if let Some(description) = item.description {
        if let Some(link_label) = item.settings_link {
            let desc_row = row()
                .center_y()
                .child(text(description).font(FONT_UI).color(t.text_secondary))
                .child(
                    text(link_label)
                        .font(FONT_UI)
                        .color(t.link)
                        .border_sides([0.0, 0.0, 1.0, 0.0], t.link)
                        .cursor(Cursor::Pointer)
                        .on_press(|s: &mut AppState| {
                            s.open_preferences(crate::state::SettingsTab::Integrations);
                        }),
                );
            text_col = text_col.child(desc_row);
        } else {
            text_col = text_col.child(
                text(description)
                    .font(FONT_UI)
                    .color(t.text_secondary)
                    .wrap(),
            );
        }
    }
    let mut discover = row()
        .gap(6.0)
        .center_y()
        .child(text(item.menu).font(FONT_UI).color(t.text_muted));
    if !item.shortcut.is_empty() {
        discover = discover.child(theme::kbd_chord(t, item.shortcut));
    }
    text_col = text_col.child(discover.mt(4.0));

    let action = item.action;
    let button = if item.primary {
        theme::primary_button(
            t,
            format!("{}-button", item.key),
            item.button,
            item.enabled,
            move |s: &mut AppState, _tx: &mut Tx| action(s),
        )
    } else {
        theme::secondary_button(
            t,
            format!("{}-button", item.key),
            item.button,
            item.enabled,
            move |s: &mut AppState, _tx: &mut Tx| action(s),
        )
    };

    let mut row_el = row()
        .key(item.key)
        .w_full()
        .px(22.0)
        .py(18.0)
        .gap(20.0)
        .center_y()
        .radius(if item.primary { RADIUS } else { 0.0 })
        .fill(if item.primary {
            t.suggested_bg
        } else {
            Color::TRANSPARENT
        })
        .child(text_col)
        .child(button.min_w(116.0));
    if divider {
        row_el = row_el.border_sides([0.0, 0.0, 1.0, 0.0], t.border_muted);
    }
    row_el
}

fn changed_files_header(s: &AppState, t: &GitTheme) -> El {
    let total = s.status.files.len();
    let indices = filtered_file_indices(s);
    let files: Vec<&FileChange> = indices
        .iter()
        .filter_map(|&i| s.status.files.get(i))
        .collect();
    let visible = files.len();
    let all_selected = visible > 0 && files.iter().all(|file| file.selection.is_all());
    let mixed = !all_selected && files.iter().any(|file| !file.selection.is_none());
    let label = if visible < total {
        format!("{visible} of {total} changed files")
    } else {
        format!("{total} changed file{}", if total == 1 { "" } else { "s" })
    };
    let tree_view = s.store.prefs.changes_tree_view;

    row()
        .key("changed-files-header")
        .w_full()
        .h(FILE_ROW_HEIGHT + 1.0)
        .pl(SPACING)
        .pr(6.0)
        .gap(6.0)
        .center_y()
        .fill(t.box_alt_bg)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border)
        .on_secondary_press(|s: &mut AppState, press: PointerPress, _tx: &mut Tx| {
            let items = header_menu(s);
            s.context_menu = Some(ContextMenuState {
                x: press.x,
                y: press.y,
                items,
            });
        })
        .child(if total == 0 {
            el().key("changes-select-all")
                .size(14.0, 14.0)
                .radius(RADIUS_SM)
                .center()
                .fill(t.border)
                .opacity(0.75)
                .child(icon(&icons::CHECK, 10.0).color(Color::WHITE))
        } else if visible == 0 {
            el().key("changes-select-all")
                .size(20.0, 20.0)
                .center()
                .opacity(0.5)
                .disabled(true)
                .child(
                    el().size(14.0, 14.0)
                        .radius(RADIUS_SM)
                        .fill(t.raised_bg)
                        .border(1.0, t.border_contrast),
                )
        } else {
            theme::checkbox(
                t,
                "changes-select-all",
                all_selected,
                mixed,
                |s: &mut AppState, _tx: &mut Tx| include_filtered_files(s),
            )
            .label("Include all changed files")
        })
        .child(
            text(label)
                .font(FONT_UI_NUM)
                .color(if total == 0 { t.text } else { t.text_secondary })
                .truncate()
                .grow(1.0)
                .min_w(0.0),
        )
        .child(
            theme::icon_button(
                t,
                "changes-tree-toggle",
                if tree_view {
                    &icons::LIST_UNORDERED
                } else {
                    &icons::LIST_TREE
                },
                24.0,
                tree_view,
                |_: &mut AppState| {},
            )
            .on_press(|s: &mut AppState, tx: &mut Tx| {
                s.store.prefs.changes_tree_view = !s.store.prefs.changes_tree_view;
                s.status_revision = s.status_revision.wrapping_add(1);
                s.save_prefs();
                tx.instant();
            })
            .label("Toggle file tree view"),
        )
        .child(
            theme::icon_button(
                t,
                "changes-filter-toggle",
                &icons::FILTER,
                24.0,
                s.show_changes_filter,
                |s: &mut AppState| {
                    s.show_changes_filter = !s.show_changes_filter;
                    if !s.show_changes_filter {
                        s.changes_filter.clear();
                    }
                },
            )
            .label("Filter changed files"),
        )
}

fn filter_bar(s: &AppState, t: &GitTheme) -> El {
    let clear = (!s.changes_filter.text.is_empty()).then(|| {
        row()
            .key("changes-filter-clear")
            .label("Clear filter")
            .size(18.0, 18.0)
            .center()
            .radius(9.0)
            .cursor(Cursor::Pointer)
            .hover_fill(t.hover_overlay)
            .hover_motion(HOVER_IN, HOVER_OUT)
            .on_press(|s: &mut AppState| s.changes_filter.clear())
            .child(icon(&icons::X, 11.0).color(t.text_muted))
    });

    row()
        .key("changes-filter-bar")
        .w_full()
        .px(SPACING)
        .py(6.0)
        .center_y()
        .fill(t.box_alt_bg)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border)
        .transition(Transition::offset(0.0, -4.0).combined(Transition::opacity()))
        .transition_motion(SPRING_PANEL, SPRING_PANEL)
        .child(theme::input_with_trailing(
            t,
            "changes-filter-input",
            &s.changes_filter,
            "Filter changed files",
            |s: &mut AppState| &mut s.changes_filter,
            clear,
            None::<fn(&mut AppState)>,
        ))
}

fn changed_files_version(s: &AppState) -> u64 {
    let mut hasher = DefaultHasher::new();
    s.status_revision.hash(&mut hasher);
    s.changes_filter.text.hash(&mut hasher);
    s.store.prefs.changes_tree_view.hash(&mut hasher);
    s.collapsed_changes_dirs.hash(&mut hasher);
    s.viewing_stash.hash(&mut hasher);
    s.active_change_path.hash(&mut hasher);
    s.selected_change_paths.hash(&mut hasher);
    hasher.finish()
}

fn changed_files_list(s: &AppState, t: &GitTheme) -> El {
    let indices = filtered_file_indices(s);
    let version = changed_files_version(s);
    let theme = *t;

    let list = if s.store.prefs.changes_tree_view {
        let tree_rows = Rc::new(file_tree::build_tree_rows(
            &s.status.files,
            &indices,
            &s.collapsed_changes_dirs,
        ));
        let keys: Rc<Vec<String>> = Rc::new(
            tree_rows
                .iter()
                .map(|r| match r {
                    TreeRow::Folder { key, .. } => format!("dir:{key}"),
                    TreeRow::File { file_index, .. } => s
                        .status
                        .files
                        .get(*file_index)
                        .map(|f| format!("file:{file_index}:{}", f.path))
                        .unwrap_or_else(|| format!("file-idx:{file_index}")),
                })
                .collect(),
        );
        let count = tree_rows.len();
        let build_rows = tree_rows;
        col()
            .key("changed-files-rows")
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
                    }) => folder_row(s, &theme, key, display, *depth, *collapsed, file_indices),
                    Some(TreeRow::File {
                        file_index,
                        name,
                        depth,
                    }) => change_row(s, &theme, *file_index, Some((name.as_str(), *depth))),
                    None => row().h(FILE_ROW_HEIGHT),
                },
            )
            .virtual_rows_version(version)
    } else {
        let keys: Rc<Vec<String>> = Rc::new(
            indices
                .iter()
                .map(|&idx| {
                    s.status
                        .files
                        .get(idx)
                        .map(|f| format!("file:{idx}:{}", f.path))
                        .unwrap_or_else(|| format!("file-idx:{idx}"))
                })
                .collect(),
        );
        let row_indices = Rc::new(indices);
        let count = row_indices.len();
        col()
            .key("changed-files-rows")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                count,
                FILE_ROW_HEIGHT,
                move |_s: &AppState, i: usize| Cow::Owned(keys.get(i).cloned().unwrap_or_default()),
                move |s: &AppState, i: usize| {
                    let Some(&file_index) = row_indices.get(i) else {
                        return row().h(FILE_ROW_HEIGHT);
                    };
                    change_row(s, &theme, file_index, None)
                },
            )
            .virtual_rows_version(version)
    };

    col()
        .key("changed-files-scroll")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(list)
}

fn filtered_file_indices(s: &AppState) -> Vec<usize> {
    let query = s.changes_filter.text.trim().to_lowercase();
    s.status
        .files
        .iter()
        .enumerate()
        .filter(|(_, file)| query.is_empty() || file.path.to_lowercase().contains(&query))
        .map(|(index, _)| index)
        .collect()
}

fn visible_file_indices(s: &AppState) -> Vec<usize> {
    let indices = filtered_file_indices(s);
    if s.store.prefs.changes_tree_view {
        file_tree::build_tree_rows(&s.status.files, &indices, &s.collapsed_changes_dirs)
            .into_iter()
            .filter_map(|row| match row {
                TreeRow::File { file_index, .. } => Some(file_index),
                TreeRow::Folder { .. } => None,
            })
            .collect()
    } else {
        indices
    }
}

/// The header checkbox selects the rows the filter shows; the rest keep their inclusion.
fn include_filtered_files(s: &mut AppState) {
    let indices = filtered_file_indices(s);
    let include = indices
        .iter()
        .filter_map(|&i| s.status.files.get(i))
        .any(|f| !f.selection.is_all());
    for &i in &indices {
        if let Some(file) = s.status.files.get_mut(i) {
            file.selection = if include {
                LineSelection::All
            } else {
                LineSelection::None
            };
        }
    }
    s.status_revision = s.status_revision.wrapping_add(1);
}

/// Included files the active filter hides: they are still committed.
fn hidden_included_count(s: &AppState) -> usize {
    let indices = filtered_file_indices(s);
    s.status
        .files
        .iter()
        .enumerate()
        .filter(|(index, file)| !file.selection.is_none() && !indices.contains(index))
        .count()
}

fn folder_row(
    s: &AppState,
    t: &GitTheme,
    folder_key: &str,
    display: &str,
    depth: usize,
    collapsed: bool,
    file_indices: &[usize],
) -> El {
    let present: Vec<&FileChange> = file_indices
        .iter()
        .filter_map(|&i| s.status.files.get(i))
        .collect();
    let all_checked = !present.is_empty() && present.iter().all(|f| f.selection.is_all());
    let mixed = !all_checked && present.iter().any(|f| !f.selection.is_none());
    let check_paths: Vec<String> = present.iter().map(|f| f.path.clone()).collect();
    let toggle_key = folder_key.to_string();
    let indent = SPACING + depth.min(12) as f32 * 14.0;
    let check_label = format!("Include folder {display}");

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
        .on_press(move |s: &mut AppState, tx: &mut Tx| {
            if !s.collapsed_changes_dirs.remove(&toggle_key) {
                s.collapsed_changes_dirs.insert(toggle_key.clone());
            }
            s.status_revision = s.status_revision.wrapping_add(1);
            tx.instant();
        })
        .child(
            theme::checkbox(
                t,
                format!("folder-check-{folder_key}"),
                all_checked,
                mixed,
                move |s: &mut AppState, _tx: &mut Tx| {
                    let include = check_paths.iter().any(|p| {
                        s.status
                            .files
                            .iter()
                            .find(|f| &f.path == p)
                            .is_some_and(|f| !f.selection.is_all())
                    });
                    for file in &mut s.status.files {
                        if check_paths.iter().any(|p| p == &file.path) {
                            file.selection = if include {
                                LineSelection::All
                            } else {
                                LineSelection::None
                            };
                        }
                    }
                    s.status_revision = s.status_revision.wrapping_add(1);
                },
            )
            .label(check_label),
        )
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
            text(file_indices.len().to_string())
                .font(FONT_XS)
                .color(t.text_muted)
                .shrink_by(0.0),
        )
}

/// A file row's include checkbox; on the accent-filled active row it turns to a white outline
/// so it never disappears into the selection.
fn row_checkbox(
    t: &GitTheme,
    key: String,
    label: String,
    checked: bool,
    mixed: bool,
    on_accent: bool,
    on_press: impl Fn(&mut AppState, &mut Tx) + 'static,
) -> El {
    if !on_accent {
        return theme::checkbox(t, key, checked, mixed, on_press).label(label);
    }
    let ink = t.text_on_accent;
    let mut mark = el()
        .key(key)
        .role("checkbox")
        .label(label)
        .size(14.0, 14.0)
        .radius(RADIUS_SM)
        .center()
        .cursor(Cursor::Pointer)
        .fill(if checked || mixed {
            ink.alpha(0.18)
        } else {
            Color::TRANSPARENT
        })
        .border(1.0, ink.alpha(0.85))
        .press_scale(0.94)
        .on_press(on_press);
    if mixed {
        mark = mark
            .checked_mixed()
            .child(el().w(8.0).h(2.0).radius(1.0).fill(ink));
    } else if checked {
        mark = mark
            .checked(true)
            .child(icon(&icons::CHECK, 10.0).color(ink));
    } else {
        mark = mark.checked(false);
    }
    mark
}

fn change_row(s: &AppState, t: &GitTheme, index: usize, tree: Option<(&str, usize)>) -> El {
    let Some(file) = s.status.files.get(index) else {
        return row().h(FILE_ROW_HEIGHT);
    };

    let select_path = file.path.clone();
    let menu_path = file.path.clone();
    let check_path = file.path.clone();
    let check_label = format!("Include {}", file.path);
    let active = !s.viewing_stash && s.active_change_path.as_deref() == Some(file.path.as_str());
    let selected = !s.viewing_stash && s.selected_change_paths.contains(file.path.as_str());
    let checked = file.selection.is_all();
    let mixed = !checked && !file.selection.is_none();

    let text_color = if active { t.text_on_accent } else { t.text };
    let dir_color = if active {
        t.text_on_accent.alpha(0.72)
    } else {
        t.text_secondary
    };

    let (label, left_pad) = match tree {
        Some((name, depth)) => (
            text(name.to_string())
                .font(FONT_UI_MEDIUM)
                .color(text_color)
                .truncate()
                .grow(1.0)
                .min_w(0.0),
            SPACING + depth.min(12) as f32 * 14.0,
        ),
        None => (
            theme::path_text(&file.path, dir_color, text_color, 530.0).grow(1.0),
            SPACING,
        ),
    };

    let mut row_el = row()
        .w_full()
        .h(FILE_ROW_HEIGHT)
        .pl(left_pad)
        .pr(SPACING)
        .gap(8.0)
        .center_y()
        .cursor(Cursor::Pointer)
        .on_press(move |s: &mut AppState, tx: &mut Tx| {
            let mods = tx.mods();
            press_change_row(s, select_path.clone(), mods);
        })
        .on_secondary_press(move |s: &mut AppState, press: PointerPress, _tx: &mut Tx| {
            let items = if !s.viewing_stash
                && s.selected_change_paths.contains(menu_path.as_str())
                && s.selected_change_paths.len() > 1
            {
                multi_file_menu(s)
            } else {
                s.select_change_file(menu_path.clone());
                file_menu(s, &menu_path)
            };
            s.context_menu = Some(ContextMenuState {
                x: press.x,
                y: press.y,
                items,
            });
        });

    if active {
        row_el = row_el.fill(t.box_selected_active_bg);
    } else if selected {
        row_el = row_el
            .fill(t.box_selected_bg)
            .hover_fill(t.box_selected_bg)
            .hover_motion(HOVER_IN, HOVER_OUT);
    } else {
        row_el = row_el
            .hover_fill(t.box_hover_bg)
            .hover_motion(HOVER_IN, HOVER_OUT);
    }

    let status_color = if active {
        t.text_on_accent
    } else {
        t.status_color(file.status)
    };
    row_el
        .child(row_checkbox(
            t,
            format!("change-check-{index}-{}", file.path),
            check_label,
            checked,
            mixed,
            active,
            move |s: &mut AppState, _tx: &mut Tx| toggle_file_selection(s, &check_path),
        ))
        .child(label)
        .child(icon(t.status_icon(file.status), 16.0).color(status_color))
}

/// A changed-file press: Shift extends the selection from the active file through the visible
/// rows, Cmd toggles one path (never emptying the selection), a plain press selects it alone.
fn press_change_row(s: &mut AppState, path: String, mods: Mods) {
    let was_stash = s.viewing_stash;
    if was_stash {
        s.viewing_stash = false;
        s.active_stash_file = None;
        s.active_diff = None;
        s.diff_revision = s.diff_revision.wrapping_add(1);
    }
    if mods.shift {
        let visible = visible_file_indices(s);
        if let Some(clicked_pos) = visible
            .iter()
            .position(|&index| s.status.files.get(index).is_some_and(|f| f.path == path))
        {
            let anchor_pos = s
                .active_change_path
                .as_deref()
                .and_then(|active| {
                    visible.iter().position(|&index| {
                        s.status.files.get(index).is_some_and(|f| f.path == active)
                    })
                })
                .unwrap_or(clicked_pos);
            let (lo, hi) = if anchor_pos <= clicked_pos {
                (anchor_pos, clicked_pos)
            } else {
                (clicked_pos, anchor_pos)
            };
            s.selected_change_paths = visible[lo..=hi]
                .iter()
                .filter_map(|&index| s.status.files.get(index).map(|f| f.path.clone()))
                .collect();
            s.active_change_path = Some(path);
        } else {
            s.select_change_file(path);
            return;
        }
    } else if mods.cmd || mods.ctrl {
        if s.selected_change_paths.contains(&path) {
            if s.selected_change_paths.len() > 1 {
                s.selected_change_paths.remove(&path);
                if s.active_change_path.as_deref() == Some(path.as_str()) {
                    let next = s.selected_change_paths.first().cloned();
                    if s.selected_change_paths.len() == 1
                        && let Some(only) = next
                    {
                        // Leave `active_change_path` unchanged until `select_change_file` runs so
                        // it treats the transition as a switch and clears the previous diff.
                        s.select_change_file(only);
                        return;
                    }
                    s.active_change_path = next;
                }
            } else {
                s.active_change_path = Some(path);
            }
        } else {
            s.selected_change_paths.insert(path.clone());
            s.active_change_path = Some(path);
        }
    } else {
        s.select_change_file(path);
        return;
    }
    // One file left shows its diff; several show the multi-file summary.
    if s.selected_change_paths.len() == 1
        && let Some(only) = s.selected_change_paths.first().cloned()
    {
        s.select_change_file(only);
    }
}

fn toggle_file_selection(s: &mut AppState, path: &str) {
    if let Some(file) = s.status.files.iter_mut().find(|f| f.path == path) {
        file.selection = if file.selection.is_all() {
            LineSelection::None
        } else {
            LineSelection::All
        };
        s.status_revision = s.status_revision.wrapping_add(1);
    }
}

fn stash_bar(s: &AppState, t: &GitTheme) -> El {
    let open = s.viewing_stash;
    row()
        .key("stashed-changes-bar")
        .w_full()
        .h(FILE_ROW_HEIGHT + 4.0)
        .px(SPACING)
        .gap(8.0)
        .center_y()
        .fill(if open {
            t.box_selected_bg
        } else {
            t.box_alt_bg
        })
        .border_sides([1.0, 0.0, 0.0, 0.0], t.border)
        .cursor(Cursor::Pointer)
        .hover_fill(if open {
            t.box_selected_bg
        } else {
            t.box_hover_bg
        })
        .hover_motion(HOVER_IN, HOVER_OUT)
        .on_press(toggle_stash)
        .child(icon(&icons::ARCHIVE, 16.0).color(t.text_secondary))
        .child(
            text("Stashed Changes")
                .font(FONT_UI_SEMIBOLD)
                .color(t.text)
                .truncate(),
        )
        .child(theme::count_badge(
            t,
            s.status.stashes.len().to_string(),
            if open { t.raised_bg } else { t.badge_bg },
            t.badge_text,
        ))
        .child(spacer())
        .child(
            icon(
                if open {
                    &icons::CHEVRON_DOWN
                } else {
                    &icons::CHEVRON_RIGHT
                },
                12.0,
            )
            .color(t.text_secondary),
        )
}

/// Compact ghost toggle for the description's action bar (Co-Authors, Amend).
fn bar_toggle(
    t: &GitTheme,
    key: &str,
    glyph: &'static Icon,
    label: &str,
    on: bool,
    enabled: bool,
    on_press: impl Fn(&mut AppState) + 'static,
) -> El {
    let ink = if on { t.link } else { t.text_secondary };
    let mut btn = row()
        .key(key)
        .h(22.0)
        .px(6.0)
        .gap(5.0)
        .center_y()
        .radius(RADIUS_SM)
        .fill(if on {
            t.accent.alpha(0.14)
        } else {
            Color::TRANSPARENT
        })
        .child(icon(glyph, 14.0).color(ink))
        .child(text(label.to_string()).font(FONT_SM_MEDIUM).color(ink));
    if enabled {
        btn = btn
            .hover_fill(if on {
                t.accent.alpha(0.2)
            } else {
                t.hover_overlay
            })
            .hover_motion(HOVER_IN, HOVER_OUT)
            .cursor(Cursor::Pointer)
            .press_scale(0.97)
            .on_press(on_press);
    } else {
        btn = btn.opacity(0.45);
    }
    btn
}

/// Commit from the composer once it is ready (Enter in the Summary, Cmd/Ctrl+Enter anywhere).
fn submit_commit(s: &mut AppState) {
    if s.can_commit() && !s.commit_in_flight && s.selected_repo().is_some_and(|r| !r.missing) {
        s.trigger_commit();
    }
}

fn head_commit_for_amend(s: &AppState) -> Option<(String, String)> {
    let head_sha = s.status.head_sha.as_deref()?;
    if let Some(commit) = s.commits.iter().find(|c| c.sha == head_sha) {
        return Some((commit.summary.clone(), commit.body.clone()));
    }
    s.undo_commit
        .as_ref()
        .filter(|u| u.sha == head_sha)
        .map(|u| (u.summary.clone(), u.body.clone()))
}

fn disable_amend(s: &mut AppState) {
    if s.commit_in_flight || s.undo_in_flight || s.selected_repo().is_none_or(|r| r.missing) {
        return;
    }
    s.amend_mode = false;
    s.commit_error = None;
    s.generating_commit_message = false;
    s.commit_msg_snapshot = None;
    s.pending_commit_msg_seq.set(0);
    if let Some((summary, body)) = head_commit_for_amend(s)
        && s.commit_summary.text == summary
        && s.commit_description.text == body
    {
        s.commit_summary.clear();
        s.commit_description.clear();
    }
}

/// Flip Amend, first filling an empty composer from `HEAD`, and clearing the composer when
/// toggled back off only if it still matches the prefilled `HEAD` commit message.
pub(crate) fn toggle_amend(s: &mut AppState) {
    if s.commit_in_flight || s.undo_in_flight || s.selected_repo().is_none_or(|r| r.missing) {
        return;
    }
    if s.amend_mode {
        disable_amend(s);
        return;
    }
    if s.status.is_unborn || s.status.head_sha.is_none() {
        return;
    }
    s.amend_mode = true;
    s.commit_error = None;
    s.generating_commit_message = false;
    s.commit_msg_snapshot = None;
    s.pending_commit_msg_seq.set(0);
    if s.commit_summary.text.trim().is_empty()
        && s.commit_description.text.trim().is_empty()
        && let Some((summary, body)) = head_commit_for_amend(s)
    {
        s.commit_summary.replace_text(summary);
        s.commit_description.replace_text(body);
    }
}

/// Amber bar above the composer: files included for the commit but hidden by the filter.
fn hidden_changes_notice(t: &GitTheme, hidden: usize) -> El {
    let label = format!("Hidden changes will be committed ({hidden} hidden)");
    row()
        .key("hidden-changes-notice")
        .w_full()
        .h(24.0)
        .px(SPACING)
        .gap(6.0)
        .center_y()
        .fill(t.warning_bg)
        .child(icon(&icons::ALERT, 12.0).color(t.warning))
        .child(text(label).font(FONT_SM_SEMIBOLD).color(t.text).truncate())
}

fn commit_box(s: &AppState, t: &GitTheme) -> El {
    let mut composer = col()
        .key("commit-message")
        .w_full()
        .padding(SPACING)
        .gap(8.0)
        .fill(t.box_alt_bg)
        .border_sides([1.0, 0.0, 0.0, 0.0], t.border);

    let (ac_in_desc, matches) = autocomplete_matches(s);
    if !matches.is_empty() {
        let mut suggestions = col()
            .key("commit-autocomplete")
            .w_full()
            .padding(4.0)
            .radius(RADIUS)
            .fill(t.raised_bg)
            .clip_rounded(RADIUS);
        for entry in matches {
            let insert = entry.insert_text.clone();
            let mut suggestion = row()
                .w_full()
                .h(24.0)
                .px(6.0)
                .gap(8.0)
                .center_y()
                .radius(RADIUS_SM)
                .cursor(Cursor::Pointer)
                .hover_fill(t.hover_overlay)
                .hover_motion(HOVER_IN, HOVER_OUT)
                .on_press(move |s: &mut AppState| insert_autocomplete(s, ac_in_desc, &insert))
                .child(
                    text(entry.label.as_str())
                        .font(FONT_UI)
                        .color(t.text)
                        .truncate(),
                );
            if !entry.subtitle.is_empty() {
                suggestion = suggestion.child(spacer()).child(
                    text(entry.subtitle.as_str())
                        .font(FONT_SM)
                        .color(t.text_muted)
                        .truncate(),
                );
            }
            suggestions = suggestions.child(suggestion);
        }
        composer = composer.child(theme::floating(t, suggestions));
    }

    let has_local = s.selected_repo().is_some_and(|r| !r.missing);
    let can_change_amend = !s.commit_in_flight && !s.undo_in_flight && has_local;
    if s.amend_mode {
        let mut cancel = text("Cancel").font(FONT_SM_SEMIBOLD).color(t.link);
        if can_change_amend {
            cancel = cancel.cursor(Cursor::Pointer).on_press(disable_amend);
        } else {
            cancel = cancel.opacity(0.45);
        }
        composer = composer.child(
            row()
                .key("amend-notice")
                .w_full()
                .h(24.0)
                .px(8.0)
                .gap(6.0)
                .center_y()
                .radius(RADIUS_SM)
                .fill(t.warning_bg)
                .border(1.0, t.warning_border)
                .child(icon(&icons::ALERT, 12.0).color(t.warning))
                .child(
                    text("Amending the last commit")
                        .font(FONT_SM_SEMIBOLD)
                        .color(t.text)
                        .truncate()
                        .grow(1.0)
                        .min_w(0.0),
                )
                .child(cancel),
        );
    }

    let user = if !s.repo_user_name_cache.trim().is_empty() {
        s.repo_user_name_cache.clone()
    } else if !s.store.prefs.git_user_name.trim().is_empty() {
        s.store.prefs.git_user_name.clone()
    } else {
        s.active_account()
            .map(|a| a.name.clone())
            .unwrap_or_default()
    };

    let summary_len = s.commit_summary.text.chars().count();
    let counter = (summary_len > 0).then(|| {
        let (fg, bg, border_color, show_alert) = if summary_len > SUMMARY_HARD_LIMIT {
            (t.danger, t.danger_bg, Some(t.danger_border), true)
        } else if summary_len > SUMMARY_SOFT_LIMIT {
            (t.warning, t.warning_bg, Some(t.warning_border), true)
        } else {
            (t.text_muted, t.box_alt_bg, None, false)
        };
        let mut chip = row()
            .key("commit-summary-length")
            .h(16.0)
            .px(5.0)
            .gap(3.0)
            .center()
            .radius(8.0)
            .fill(bg);
        if let Some(bc) = border_color {
            chip = chip.border(1.0, bc);
        }
        if show_alert {
            chip = chip.child(icon(&icons::ALERT, 10.0).color(fg));
        }
        chip.child(text(summary_len.to_string()).font(FONT_XS).color(fg))
    });
    composer = composer.child(
        row()
            .key("commit-summary-row")
            .w_full()
            .gap(8.0)
            .center_y()
            .child(theme::avatar_badge_themed(&user, AVATAR_SIZE, t.dark))
            .child(
                theme::input_with_trailing(
                    t,
                    "commit-summary",
                    &s.commit_summary,
                    "Summary (required)",
                    |s: &mut AppState| &mut s.commit_summary,
                    counter,
                    Some(submit_commit),
                )
                .on_key_preview(|s: &mut AppState, _key: &KeyEvent, _tx: &mut Tx| {
                    s.autocomplete_in_description = false;
                    false
                })
                .grow(1.0)
                .min_w(0.0),
            ),
    );
    if summary_len > SUMMARY_HARD_LIMIT {
        composer = composer.child(
            row().pl(AVATAR_SIZE + 8.0).child(
                text("Keep summary under 72 chars")
                    .font(FONT_XS)
                    .color(t.danger),
            ),
        );
    }

    let co_count = s.co_authors.len();
    let co_label = if co_count > 0 {
        format!("Co-Authors ({co_count})")
    } else {
        "Co-Authors".to_string()
    };
    let generate_btn = if s.generating_commit_message {
        row()
            .key("generate-commit-message")
            .h(22.0)
            .px(6.0)
            .gap(4.0)
            .center_y()
            .radius(RADIUS_SM)
            .fill(t.box_alt_bg)
            .child(icon(&icons::SYNC, 12.0).color(t.text_muted))
            .child(text("Generating…").font(FONT_XS).color(t.text_muted))
    } else if s.selected_file_count() > 0 && !s.commit_in_flight && has_local {
        row()
            .key("generate-commit-message")
            .role("button")
            .label("Generate commit message")
            .size(24.0, 24.0)
            .center()
            .radius(RADIUS_SM)
            .cursor(Cursor::Pointer)
            .hover_fill(t.hover_overlay)
            .press_fill(t.hover_overlay.mix(t.text, 0.08))
            .hover_motion(HOVER_IN, HOVER_OUT)
            .hover_group()
            .on_press(|s: &mut AppState| {
                if !s.commit_in_flight && s.selected_repo().is_some_and(|r| !r.missing) {
                    s.trigger_generate_commit_message();
                }
            })
            .child(
                icon(&icons::SPARKLE, 13.0)
                    .color(t.text_secondary)
                    .group_color(t.accent),
            )
    } else {
        row()
            .key("generate-commit-message")
            .role("button")
            .label("Generate commit message")
            .size(24.0, 24.0)
            .center()
            .radius(RADIUS_SM)
            .opacity(0.4)
            .child(icon(&icons::SPARKLE, 13.0).color(t.text_secondary))
    };
    let can_amend = !s.status.is_unborn && s.status.head_sha.is_some() && can_change_amend;
    let action_bar = row()
        .w_full()
        .gap(2.0)
        .center_y()
        .child(bar_toggle(
            t,
            "co-authors-toggle",
            &icons::PEOPLE,
            &co_label,
            s.show_co_authors,
            true,
            |s: &mut AppState| s.show_co_authors = !s.show_co_authors,
        ))
        .child(el().w(1.0).h(14.0).mx(2.0).fill(t.border))
        .child(bar_toggle(
            t,
            "amend-toggle",
            &icons::HISTORY,
            "Amend",
            s.amend_mode,
            can_amend,
            toggle_amend,
        ))
        .child(spacer())
        .child(generate_btn);
    composer = composer.child(
        theme::textarea_with_footer(
            t,
            "commit-description",
            &s.commit_description,
            "Description",
            64.0,
            |s: &mut AppState| &mut s.commit_description,
            Some(action_bar),
        )
        // Cmd/Ctrl+Enter in the description commits instead of breaking the line.
        .on_key_preview(|s: &mut AppState, key: &KeyEvent, _tx: &mut Tx| {
            s.autocomplete_in_description = true;
            let primary = key.mods.cmd || (!cfg!(target_os = "macos") && key.mods.ctrl);
            let foreign = if cfg!(target_os = "macos") {
                key.mods.ctrl || key.mods.alt
            } else {
                key.mods.cmd || key.mods.alt
            };
            if key.key == Key::Enter && primary && !foreign && !key.mods.shift {
                submit_commit(s);
                return true;
            }
            false
        }),
    );

    if s.show_co_authors {
        let mut panel = col()
            .key("co-authors-panel")
            .w_full()
            .gap(6.0)
            .transition(Transition::offset(0.0, -4.0).combined(Transition::opacity()))
            .transition_motion(SPRING_PANEL, SPRING_PANEL);
        if !s.co_authors.is_empty() {
            let mut chips = row().w_full().gap(4.0).flex_wrap();
            for (idx, co_author) in s.co_authors.iter().enumerate() {
                chips = chips.child(co_author_chip(t, idx, co_author));
            }
            panel = panel.child(chips);
        }
        let can_add = normalize_co_author_username(&s.co_authors_input.text).is_some();
        let mut add = row()
            .key("co-author-add")
            .label("Add co-author")
            .size(CONTROL_HEIGHT, CONTROL_HEIGHT)
            .center()
            .radius(RADIUS)
            .fill(t.secondary_btn_bg)
            .border(1.0, t.border);
        if can_add {
            add = add
                .cursor(Cursor::Pointer)
                .hover_fill(t.secondary_btn_hover_bg)
                .hover_motion(HOVER_IN, HOVER_OUT)
                .on_press(add_co_author);
        } else {
            add = add.opacity(0.5);
        }
        panel = panel.child(
            row()
                .key("co-author-row")
                .w_full()
                .gap(6.0)
                .center_y()
                .child(
                    theme::submit_input(
                        t,
                        "co-author-input",
                        &s.co_authors_input,
                        "@username",
                        |s: &mut AppState| &mut s.co_authors_input,
                        add_co_author,
                    )
                    .grow(1.0)
                    .min_w(0.0),
                )
                .child(add.child(icon(&icons::PLUS, 12.0).color(t.text))),
        );
        let co_matches = co_author_suggestions(s);
        if !co_matches.is_empty() {
            let mut list = col()
                .key("co-author-suggestions")
                .w_full()
                .padding(4.0)
                .radius(RADIUS)
                .fill(t.raised_bg)
                .clip_rounded(RADIUS);
            for entry in co_matches {
                let handle = entry
                    .insert_text
                    .trim()
                    .trim_start_matches('@')
                    .trim()
                    .to_string();
                let mut item = row()
                    .w_full()
                    .h(24.0)
                    .px(6.0)
                    .gap(8.0)
                    .center_y()
                    .radius(RADIUS_SM)
                    .cursor(Cursor::Pointer)
                    .hover_fill(t.hover_overlay)
                    .hover_motion(HOVER_IN, HOVER_OUT)
                    .on_press(move |s: &mut AppState| {
                        add_co_author_username(s, &handle);
                    })
                    .child(
                        text(entry.label.as_str())
                            .font(FONT_UI)
                            .color(t.text)
                            .truncate(),
                    );
                if !entry.subtitle.is_empty() {
                    item = item.child(spacer()).child(
                        text(entry.subtitle.as_str())
                            .font(FONT_SM)
                            .color(t.text_muted)
                            .truncate(),
                    );
                }
                list = list.child(item);
            }
            panel = panel.child(theme::floating(t, list));
        }
        composer = composer.child(panel);
    }

    if let Some(err) = &s.commit_error {
        let trimmed: String = err
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .take(2)
            .collect::<Vec<_>>()
            .join(" ");
        composer = composer.child(
            row()
                .key("commit-error-banner")
                .w_full()
                .px(8.0)
                .py(6.0)
                .gap(6.0)
                .center_y()
                .radius(RADIUS_SM)
                .fill(t.danger_bg)
                .border(1.0, t.danger_border)
                .child(icon(&icons::ALERT, 12.0).color(t.danger))
                .child(
                    text(trimmed)
                        .font(FONT_SM)
                        .color(t.text)
                        .truncate()
                        .grow(1.0)
                        .min_w(0.0),
                )
                .child(
                    text("Log")
                        .font(FONT_SM_SEMIBOLD)
                        .color(t.link)
                        .cursor(Cursor::Pointer)
                        .shrink_by(0.0)
                        .on_press(|s: &mut AppState| {
                            s.execute_context_action(ContextMenuAction::OpenCommandLog);
                        }),
                )
                .child(
                    row()
                        .key("commit-error-dismiss")
                        .label("Dismiss commit error")
                        .size(16.0, 16.0)
                        .center()
                        .radius(8.0)
                        .cursor(Cursor::Pointer)
                        .hover_fill(t.hover_overlay)
                        .shrink_by(0.0)
                        .on_press(|s: &mut AppState| s.commit_error = None)
                        .child(icon(&icons::X, 10.0).color(t.text_secondary)),
                ),
        );
    }

    let total = s.status.files.len();
    let selected = s.selected_file_count();
    let label = if s.commit_in_flight {
        "Committing…".to_string()
    } else if s.amend_mode {
        "Amend last commit".to_string()
    } else if selected > 0 && selected < total {
        format!(
            "Commit {selected} of {total} files to {}",
            s.current_branch_name()
        )
    } else {
        format!("Commit to {}", s.current_branch_name())
    };

    composer.child(
        theme::primary_button(
            t,
            "commit-button",
            label,
            s.can_commit() && !s.commit_in_flight && has_local,
            |s: &mut AppState, _tx: &mut Tx| {
                submit_commit(s);
            },
        )
        .w_full()
        .h(30.0)
        .mt(2.0),
    )
}

fn co_author_chip(t: &GitTheme, idx: usize, co_author: &CoAuthor) -> El {
    let label = co_author
        .username
        .as_deref()
        .map(|username| format!("@{username}"))
        .unwrap_or_else(|| co_author.name.clone());
    let remove_label = format!("Remove co-author {label}");
    let name = co_author.name.clone();
    let email = co_author.email.clone();

    row()
        .key(format!("co-author-{idx}-{}", co_author.email))
        .h(20.0)
        .pl(6.0)
        .pr(2.0)
        .gap(3.0)
        .center_y()
        .radius(10.0)
        .fill(t.co_author_bg)
        .border(1.0, t.co_author_border)
        .child(text(label).font(FONT_SM_MEDIUM).color(t.text).truncate())
        .child(
            row()
                .label(remove_label)
                .size(16.0, 16.0)
                .center()
                .radius(8.0)
                .cursor(Cursor::Pointer)
                .hover_fill(t.hover_overlay)
                .on_press(move |s: &mut AppState| {
                    s.co_authors
                        .retain(|c| !(c.name == name && c.email == email));
                })
                .child(icon(&icons::X, 9.0).color(t.text_secondary)),
        )
}

fn undo_commit_banner(s: &AppState, info: &UndoCommitInfo, t: &GitTheme) -> El {
    row()
        .key("undo-commit-banner")
        .w_full()
        .padding(SPACING)
        .gap(SPACING)
        .center_y()
        .fill(t.box_alt_bg)
        .border_sides([1.0, 0.0, 0.0, 0.0], t.border)
        .transition(Transition::offset(0.0, 12.0).combined(Transition::opacity()))
        .transition_motion(SPRING_UNDO, SPRING_UNDO)
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(1.0)
                .child(
                    text("Committed just now")
                        .font(FONT_UI_SEMIBOLD)
                        .color(t.text)
                        .truncate(),
                )
                .child(
                    row()
                        .gap(SPACING_HALF)
                        .center_y()
                        .child(
                            text(info.short_sha.as_str())
                                .font(theme::FONT_MONO_SM)
                                .color(t.text_muted),
                        )
                        .child(
                            text(info.summary.as_str())
                                .font(FONT_SM)
                                .color(t.text_secondary)
                                .truncate()
                                .grow(1.0)
                                .min_w(0.0),
                        ),
                ),
        )
        .child(theme::secondary_button(
            t,
            "undo-commit",
            "Undo",
            !s.undo_in_flight
                && !s.commit_in_flight
                && s.progress.is_none()
                && s.selected_repo().is_some_and(|r| !r.missing),
            |s: &mut AppState, _tx: &mut Tx| {
                s.execute_context_action(ContextMenuAction::UndoCommit);
            },
        ))
}

fn header_menu(s: &AppState) -> Vec<ContextMenuItem> {
    let any = !s.status.files.is_empty();
    let has_local = s.selected_repo().is_some_and(|r| !r.missing);
    let idle = s.progress.is_none();
    vec![
        menu_item(
            "Stash All Changes",
            false,
            has_local && idle && !s.stash_in_flight && any,
            ContextMenuAction::StashAllChanges,
        ),
        menu_item(
            "Discard All Changes…",
            true,
            has_local && idle && any,
            ContextMenuAction::DiscardAllChanges,
        ),
        ContextMenuItem::Separator,
        menu_item(
            "Include All Files",
            false,
            any,
            ContextMenuAction::IncludeAllFiles,
        ),
        menu_item(
            "Exclude All Files",
            false,
            any,
            ContextMenuAction::ExcludeAllFiles,
        ),
    ]
}

fn multi_file_menu(s: &AppState) -> Vec<ContextMenuItem> {
    let visible: BTreeSet<&str> = filtered_file_indices(s)
        .into_iter()
        .filter_map(|i| s.status.files.get(i).map(|f| f.path.as_str()))
        .collect();
    let paths: Vec<String> = s
        .selected_change_paths
        .iter()
        .filter(|path| visible.contains(path.as_str()))
        .cloned()
        .collect();
    let count = paths.len();
    let any = !s.status.files.is_empty();
    let has_local = s.selected_repo().is_some_and(|r| !r.missing);
    let idle = s.progress.is_none();
    let enabled = has_local && idle && !paths.is_empty();
    vec![
        menu_item(
            &format!(
                "Discard {count} selected file{}…",
                if count == 1 { "" } else { "s" }
            ),
            true,
            enabled,
            ContextMenuAction::DiscardFiles(paths),
        ),
        ContextMenuItem::Separator,
        menu_item(
            "Stash All Changes",
            false,
            has_local && idle && !s.stash_in_flight && any,
            ContextMenuAction::StashAllChanges,
        ),
        ContextMenuItem::Separator,
        menu_item(
            "Include All Files",
            false,
            any,
            ContextMenuAction::IncludeAllFiles,
        ),
        menu_item(
            "Exclude All Files",
            false,
            any,
            ContextMenuAction::ExcludeAllFiles,
        ),
    ]
}

fn file_menu(s: &AppState, path: &str) -> Vec<ContextMenuItem> {
    let status = s
        .status
        .files
        .iter()
        .find(|f| f.path == path)
        .map(|f| f.status);
    let has_local = s.selected_repo().is_some_and(|r| !r.missing);
    let idle = s.progress.is_none();
    let exists_on_disk = has_local && status.is_some_and(|st| st != FileStatusKind::Deleted);
    let mut items = vec![
        menu_item(
            "Open in External Editor",
            false,
            exists_on_disk,
            ContextMenuAction::OpenFileInEditor(path.to_string()),
        ),
        menu_item(
            &format!("Show in {}", theme::os_file_manager_name()),
            false,
            exists_on_disk,
            ContextMenuAction::RevealFile(path.to_string()),
        ),
        ContextMenuItem::Separator,
        menu_item(
            "Copy File Path",
            false,
            true,
            ContextMenuAction::CopyFilePath(path.to_string()),
        ),
        menu_item(
            "Copy Relative File Path",
            false,
            true,
            ContextMenuAction::CopyRelativePath(path.to_string()),
        ),
        ContextMenuItem::Separator,
        menu_item(
            "View File History…",
            false,
            has_local,
            ContextMenuAction::ViewFileHistory(path.to_string()),
        ),
    ];
    if matches!(status, Some(FileStatusKind::Untracked)) {
        items.push(ContextMenuItem::Separator);
        items.push(menu_item(
            "Ignore File",
            false,
            has_local && idle,
            ContextMenuAction::IgnoreFile(path.to_string()),
        ));
        if let Some(extension) = file_extension(path) {
            items.push(menu_item(
                "Ignore Extension",
                false,
                has_local && idle,
                ContextMenuAction::IgnoreExtension(extension),
            ));
        }
    }
    items.push(ContextMenuItem::Separator);
    items.push(menu_item(
        "Discard Changes…",
        true,
        has_local && idle,
        ContextMenuAction::DiscardFile(path.to_string()),
    ));
    items
}

fn menu_item(
    label: &str,
    danger: bool,
    enabled: bool,
    action: ContextMenuAction,
) -> ContextMenuItem {
    ContextMenuItem::Action {
        label: label.to_string(),
        shortcut: None,
        danger,
        enabled,
        action,
    }
}

fn file_extension(path: &str) -> Option<String> {
    let name = path.rsplit('/').next()?;
    let (stem, extension) = name.rsplit_once('.')?;
    if stem.is_empty() || extension.is_empty() {
        return None;
    }
    Some(extension.to_string())
}

fn trailing_token(text: &str) -> Option<&str> {
    let token = text.rsplit(char::is_whitespace).next().unwrap_or("");
    if token.starts_with('#') || token.starts_with('@') {
        Some(token)
    } else {
        None
    }
}

fn autocomplete_target(s: &AppState) -> Option<(bool, &str)> {
    if s.autocomplete_in_description {
        if let Some(tok) = trailing_token(&s.commit_description.text) {
            return Some((true, tok));
        }
        if let Some(tok) = trailing_token(&s.commit_summary.text) {
            return Some((false, tok));
        }
    } else {
        if let Some(tok) = trailing_token(&s.commit_summary.text) {
            return Some((false, tok));
        }
        if let Some(tok) = trailing_token(&s.commit_description.text) {
            return Some((true, tok));
        }
    }
    None
}

fn autocomplete_matches(s: &AppState) -> (bool, Vec<&AutocompleteItem>) {
    let Some((in_desc, token)) = autocomplete_target(s) else {
        return (false, Vec::new());
    };
    let wants_issue = match token.chars().next() {
        Some('#') => true,
        Some('@') => false,
        _ => return (in_desc, Vec::new()),
    };
    let prefix = token.to_lowercase();
    let items = s
        .autocomplete_items
        .iter()
        .filter(|item| item.is_issue == wants_issue && item.key.to_lowercase().starts_with(&prefix))
        .take(6)
        .collect();
    (in_desc, items)
}

fn insert_autocomplete(s: &mut AppState, in_desc: bool, insert: &str) {
    let field = if in_desc {
        &mut s.commit_description
    } else {
        &mut s.commit_summary
    };
    let text = field.text.clone();
    let cut = text
        .char_indices()
        .rev()
        .find(|(_, c)| c.is_whitespace())
        .map(|(i, c)| i + c.len_utf8())
        .unwrap_or(0);
    let mut next = String::with_capacity(text.len() + insert.len() + 1);
    next.push_str(&text[..cut]);
    next.push_str(insert);
    next.push(' ');
    field.replace_text(next);
}

fn co_author_suggestions(s: &AppState) -> Vec<&AutocompleteItem> {
    let query = s.co_authors_input.text.trim();
    if !query.starts_with('@') {
        return Vec::new();
    }
    let prefix = query.to_lowercase();
    s.autocomplete_items
        .iter()
        .filter(|item| !item.is_issue && item.key.to_lowercase().starts_with(&prefix))
        .take(5)
        .collect()
}

fn normalize_co_author_username(raw: &str) -> Option<&str> {
    let username = raw.trim().trim_start_matches('@').trim();
    if username.is_empty() || username.chars().any(char::is_whitespace) {
        None
    } else {
        Some(username)
    }
}

fn add_co_author_username(s: &mut AppState, raw: &str) {
    let Some(username) = normalize_co_author_username(raw) else {
        return;
    };
    if !s.co_authors.iter().any(|c| {
        c.username
            .as_deref()
            .is_some_and(|existing| existing.eq_ignore_ascii_case(username))
    }) {
        // Collaborators carry no public email, so the trailer uses GitHub's noreply address.
        let username = username.to_string();
        s.co_authors.push(CoAuthor {
            name: username.clone(),
            email: format!("{username}@users.noreply.github.com"),
            username: Some(username),
        });
    }
    s.co_authors_input.clear();
}

fn add_co_author(s: &mut AppState) {
    let raw = s.co_authors_input.text.clone();
    add_co_author_username(s, &raw);
}

fn open_stash(s: &mut AppState) {
    if s.stash_in_flight || s.selected_repo().is_none_or(|r| r.missing) {
        return;
    }
    let Some(stash) = crate::diff_view::viewed_stash(s).cloned() else {
        return;
    };
    s.viewing_stash = true;
    if let Some(pos) = s
        .status
        .stashes
        .iter()
        .position(|st| st.ref_name == stash.ref_name)
    {
        s.active_stash_index = pos;
    }
    s.active_diff = None;
    s.diff_revision = s.diff_revision.wrapping_add(1);
    if !stash.files_loaded {
        s.active_stash_file = None;
        if !s.fixture_mode
            && let Some(repo_path) = s.active_repo_path()
        {
            s.send_bg(BgCommand::LoadStashFiles {
                repo_path,
                stash_ref: stash.ref_name,
            });
        }
        return;
    }
    let Some(file) = stash.files.first().cloned() else {
        s.active_stash_file = None;
        return;
    };
    s.active_stash_file = Some(file.path.clone());
    if !s.fixture_mode
        && let Some(repo_path) = s.active_repo_path()
    {
        let seq = s.send_bg_tracked(BgCommand::LoadStashFileDiff {
            repo_path,
            stash_ref: stash.ref_name,
            file,
            hide_whitespace: s.store.prefs.hide_whitespace_changes,
        });
        s.pending_stash_diff_seq.set(seq);
    }
}

fn toggle_stash(s: &mut AppState) {
    if !s.viewing_stash {
        open_stash(s);
        return;
    }
    s.active_stash_file = None;
    s.active_diff = None;
    if !s.fixture_mode {
        s.diff_revision = s.diff_revision.wrapping_add(1);
    }
    if let Some(path) = s.active_change_path.clone() {
        // Leave `viewing_stash` set so `select_change_file` sees `switched == true` and reloads.
        s.select_change_file(path);
    } else {
        s.viewing_stash = false;
    }
}

fn create_pull_request_url(s: &AppState) -> Option<String> {
    let repo = s.selected_repo()?;
    if s.status.is_detached || s.status.is_unborn {
        return None;
    }
    let branch = s.current_branch_name();
    if branch == repo.default_branch {
        return None;
    }
    github::web_compare_url_for_host(&repo.host, branch, Some(repo.default_branch.as_str()))
}
