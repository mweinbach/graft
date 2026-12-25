//! Repository settings and application preferences dialogs.

use std::path::PathBuf;

use crate::git::*;
use rune::{
    Color, Cursor, El, Icon, ScrollSpec, TextEdit, Transition, col, el, icon, row, spacer, text,
    text_input,
};

use super::{
    cancel_button, checkbox_row, dialog_body, dialog_card, dialog_footer, dialog_subtitle,
    dismiss_dialog, form_field, h_divider_keyed, hint_text, nav_item, radio_dot, radio_row,
    search_box,
};
use crate::icons;
use crate::state::{AppState, BgCommand, Dialog, RepoSettingsTab, SettingsTab};
use crate::theme::{
    self, CONTROL_HEIGHT, FONT_MONO_SM, FONT_SM, FONT_SM_SEMIBOLD, FONT_UI, FONT_UI_MEDIUM,
    FONT_UI_SEMIBOLD, FONT_XS, GitTheme, HOVER_IN, HOVER_OUT, RADIUS, RADIUS_SM, SPRING_POPOVER,
};

const GITHUB_API: &str = "https://api.github.com";
const INVALID_REMOTE_URL_MSG: &str =
    "Remote URL cannot start with '-' or contain whitespace or control characters.";

fn can_edit_repo(s: &AppState) -> bool {
    s.selected_repo().is_some_and(|r| !r.missing) && s.progress.is_none()
}

fn is_valid_remote_url(url: &str) -> bool {
    !url.starts_with('-') && !url.chars().any(|ch| ch.is_whitespace() || ch.is_control())
}

fn has_line_break(value: &str) -> bool {
    value.contains(['\r', '\n'])
}

fn extract_endpoint_host(endpoint: &str) -> Option<&str> {
    let rest = endpoint
        .split_once("://")
        .map_or(endpoint, |(_, rest)| rest);
    let authority = rest.split(['/', '?', '#']).next()?;
    let host_port = authority.rsplit('@').next()?;
    if let Some(inner) = host_port.strip_prefix('[') {
        let end = inner.find(']')?;
        let after = &inner[end + 1..];
        if end == 0 || (!after.is_empty() && !after.starts_with(':')) {
            return None;
        }
        Some(&host_port[..=end + 1])
    } else {
        let host = host_port.split(':').next()?;
        (!host.is_empty()).then_some(host)
    }
}

fn is_loopback_host(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost") || host == "127.0.0.1" || host == "[::1]"
}

/// Normalize a Preferences → Accounts server endpoint, returning `(endpoint, is_enterprise)`.
fn normalize_auth_endpoint(typed: &str) -> std::result::Result<(String, bool), &'static str> {
    let typed = typed.trim();
    if typed.is_empty() {
        return Ok((GITHUB_API.to_string(), false));
    }
    let raw = if typed.contains("://") {
        typed.trim_end_matches('/').to_string()
    } else {
        format!("https://{}", typed.trim_end_matches('/'))
    };
    let Some((scheme, rest)) = raw.split_once("://") else {
        return Err("Server URL must use https://");
    };
    if raw.chars().any(|ch| ch.is_whitespace() || ch.is_control()) {
        return Err("Server URL must use https://");
    }
    let endpoint = format!("{}://{rest}", scheme.to_ascii_lowercase());
    let Some(host) = extract_endpoint_host(&endpoint) else {
        return Err("Server URL must use https://");
    };
    let scheme_ok = scheme.eq_ignore_ascii_case("https")
        || (scheme.eq_ignore_ascii_case("http") && is_loopback_host(host));
    if !scheme_ok {
        return Err("Server URL must use https://");
    }
    let is_enterprise =
        !endpoint.eq_ignore_ascii_case(GITHUB_API) && !crate::git::git_exec::is_origin_host(host);
    Ok((endpoint, is_enterprise))
}

fn save_git_preferences(s: &mut AppState) {
    let name = s.modal_field_1.text.trim();
    let email = s.modal_field_2.text.trim();
    let branch = s.modal_field_3.text.trim();
    let clone_dir = s.remote_url_input.text.trim();
    if has_line_break(name)
        || has_line_break(email)
        || branch.is_empty()
        || git_exec::validate_ref_name(branch).is_err()
        || clone_dir.is_empty()
    {
        return;
    }
    let name = name.to_string();
    let email = email.to_string();
    let branch = branch.to_string();
    let clone_dir = PathBuf::from(clone_dir);
    s.store.prefs.git_user_name = name;
    s.store.prefs.git_user_email = email;
    s.store.prefs.default_branch_name = branch;
    s.store.prefs.clone_base_dir = clone_dir;
    s.save_prefs();
    s.push_toast("Saved Git settings", false);
}

pub(super) fn repository_settings(
    s: &AppState,
    t: &GitTheme,
    tab: RepoSettingsTab,
    draft_fork_behavior: ForkBehavior,
) -> El {
    let repo = s.selected_repo();
    let repo_name = repo
        .map(|r| r.display_name().to_string())
        .unwrap_or_default();
    let remote_url = repo.and_then(|r| r.remote_url.clone()).unwrap_or_default();
    let is_fork = repo.map(|r| r.is_fork).unwrap_or(false);
    let save_repo_id = repo.map(|r| r.id.clone());
    let repo_ready = can_edit_repo(s);
    let draft_remote_url = s.modal_field_1.text.trim();
    let invalid_remote_url = !draft_remote_url.is_empty() && !is_valid_remote_url(draft_remote_url);

    let nav = |target: RepoSettingsTab, label: &str| -> El {
        let key = match target {
            RepoSettingsTab::Remote => "repo-settings-remote",
            RepoSettingsTab::IgnoredFiles => "repo-settings-ignored",
            RepoSettingsTab::GitConfig => "repo-settings-git-config",
            RepoSettingsTab::ForkBehavior => "repo-settings-fork",
        };
        let glyph = match target {
            RepoSettingsTab::Remote => &icons::LINK_EXTERNAL,
            RepoSettingsTab::IgnoredFiles => &icons::FILE,
            RepoSettingsTab::GitConfig => &icons::GIT_COMMIT,
            RepoSettingsTab::ForkBehavior => &icons::REPO_FORKED,
        };
        nav_item(
            t,
            key,
            label,
            glyph,
            tab == target,
            move |s: &mut AppState| {
                s.dialog = Dialog::RepositorySettings {
                    tab: target,
                    draft_fork_behavior,
                };
            },
        )
    };

    let content = match tab {
        RepoSettingsTab::Remote => {
            let mut remote_col = col()
                .w_full()
                .gap(10.0)
                .child(
                    text("Primary remote repository (origin)")
                        .font(FONT_UI_SEMIBOLD)
                        .color(t.text),
                )
                .child(theme::input_box(
                    t,
                    "repo-remote-url",
                    &s.modal_field_1,
                    remote_url.as_str(),
                    |s: &mut AppState| &mut s.modal_field_1,
                ));
            if invalid_remote_url {
                remote_col = remote_col.child(
                    text(INVALID_REMOTE_URL_MSG)
                        .font(FONT_SM)
                        .color(t.danger)
                        .wrap(),
                );
            }
            remote_col = remote_col
                .child(hint_text(
                    t,
                    "The URL used to fetch and push changes for this repository.",
                ))
                .child(h_divider_keyed(t, "repo-remotes-divider"))
                .child(section_title(t, "Configured remotes"));

            if s.remotes.is_empty() {
                remote_col = remote_col.child(hint_text(t, "No remotes configured."));
            } else {
                let can_remove = s.remotes.len() > 1 && repo_ready;
                for remote in &s.remotes {
                    let remove_name = remote.name.clone();
                    remote_col = remote_col.child(
                        row()
                            .key(format!("repo-remote-row-{}", remote.name))
                            .w_full()
                            .padding(8.0)
                            .gap(8.0)
                            .center_y()
                            .radius(RADIUS_SM)
                            .fill(t.box_alt_bg)
                            .border(1.0, t.border_muted)
                            .child(
                                col()
                                    .grow(1.0)
                                    .min_w(0.0)
                                    .gap(2.0)
                                    .child(
                                        text(remote.name.clone())
                                            .font(FONT_UI_SEMIBOLD)
                                            .color(t.text)
                                            .truncate(),
                                    )
                                    .child(
                                        text(remote.fetch_url.clone())
                                            .font(FONT_MONO_SM)
                                            .color(t.text_secondary)
                                            .truncate(),
                                    ),
                            )
                            .child(theme::secondary_button(
                                t,
                                format!("repo-remote-remove-{}", remote.name),
                                "Remove",
                                can_remove,
                                move |s: &mut AppState, _| {
                                    if !can_edit_repo(s) || s.remotes.len() <= 1 {
                                        return;
                                    }
                                    if let Some(repo_path) = s.active_repo_path() {
                                        s.send_bg(BgCommand::RemoveRemote {
                                            repo_path,
                                            name: remove_name.clone(),
                                        });
                                    }
                                },
                            )),
                    );
                }
            }

            let new_remote_name = s.remote_name_input.text.trim();
            let new_remote_url = s.remote_url_input.text.trim();
            let duplicate_remote_name =
                !new_remote_name.is_empty() && s.remotes.iter().any(|r| r.name == new_remote_name);
            let invalid_new_remote_url =
                !new_remote_url.is_empty() && !is_valid_remote_url(new_remote_url);
            let can_add_remote = repo_ready
                && !new_remote_name.is_empty()
                && !new_remote_url.is_empty()
                && git_exec::validate_ref_name(new_remote_name).is_ok()
                && !duplicate_remote_name
                && !invalid_new_remote_url;

            remote_col = remote_col
                .child(h_divider_keyed(t, "repo-add-remote-divider"))
                .child(section_title(t, "Add remote"))
                .child(
                    row()
                        .w_full()
                        .gap(6.0)
                        .center_y()
                        .child(
                            el().w(105.0).shrink_by(0.0).child(theme::input_box(
                                t,
                                "repo-add-remote-name",
                                &s.remote_name_input,
                                "upstream",
                                |s: &mut AppState| &mut s.remote_name_input,
                            )),
                        )
                        .child(
                            theme::input_box(
                                t,
                                "repo-add-remote-url",
                                &s.remote_url_input,
                                "https://github.com/org/repo.git",
                                |s: &mut AppState| &mut s.remote_url_input,
                            )
                            .grow(1.0)
                            .min_w(0.0),
                        )
                        .child(theme::primary_button(
                            t,
                            "repo-add-remote-btn",
                            "Add",
                            can_add_remote,
                            |s: &mut AppState, _| {
                                if !can_edit_repo(s) {
                                    return;
                                }
                                let name = s.remote_name_input.text.trim().to_string();
                                let url = s.remote_url_input.text.trim().to_string();
                                if name.is_empty()
                                    || url.is_empty()
                                    || git_exec::validate_ref_name(&name).is_err()
                                    || !is_valid_remote_url(&url)
                                    || s.remotes.iter().any(|r| r.name == name)
                                {
                                    return;
                                }
                                if let Some(repo_path) = s.active_repo_path()
                                    && s.try_send_bg(BgCommand::AddRemote {
                                        repo_path,
                                        name,
                                        url,
                                    })
                                    .is_some()
                                {
                                    s.remote_name_input.clear();
                                    s.remote_url_input.clear();
                                }
                            },
                        )),
                );
            if duplicate_remote_name {
                remote_col = remote_col.child(
                    text("A remote with that name already exists.")
                        .font(FONT_SM)
                        .color(t.danger)
                        .wrap(),
                );
            } else if invalid_new_remote_url {
                remote_col = remote_col.child(
                    text(INVALID_REMOTE_URL_MSG)
                        .font(FONT_SM)
                        .color(t.danger)
                        .wrap(),
                );
            }
            remote_col
        }
        RepoSettingsTab::IgnoredFiles => col()
            .w_full()
            .gap(12.0)
            .child(text("Ignored files").font(FONT_UI_SEMIBOLD).color(t.text))
            .child(hint_text(
                t,
                "Changes to these files will be ignored by Git.",
            ))
            .child(theme::textarea_box(
                t,
                "repo-gitignore",
                &s.modal_textarea,
                "Patterns to ignore (one per line)",
                180.0,
                |s: &mut AppState| &mut s.modal_textarea,
            )),
        RepoSettingsTab::GitConfig => col()
            .w_full()
            .gap(12.0)
            .child(text("Git config").font(FONT_UI_SEMIBOLD).color(t.text))
            .child(form_field(
                t,
                "Name",
                theme::input_box(
                    t,
                    "repo-git-name",
                    &s.modal_field_2,
                    "(uses global git config)",
                    |s: &mut AppState| &mut s.modal_field_2,
                ),
            ))
            .child(form_field(
                t,
                "Email",
                theme::input_box(
                    t,
                    "repo-git-email",
                    &s.modal_field_3,
                    "(uses global git config)",
                    |s: &mut AppState| &mut s.modal_field_3,
                ),
            ))
            .child(hint_text(
                t,
                "Leave a field empty to clear the repository override and fall back to global git config.",
            )),
        RepoSettingsTab::ForkBehavior => {
            let mut column = col()
                .w_full()
                .gap(8.0)
                .child(text("Fork behavior").font(FONT_UI_SEMIBOLD).color(t.text))
                .child(hint_text(
                    t,
                    "Choose how you want to contribute to this repository.",
                ))
                .child(radio_row(
                    t,
                    "fork-contribute",
                    "Contribute to parent repository".to_string(),
                    Some("Your changes are pushed to the parent repository.".to_string()),
                    draft_fork_behavior == ForkBehavior::ContributeToParent,
                    move |s: &mut AppState| {
                        s.dialog = Dialog::RepositorySettings {
                            tab,
                            draft_fork_behavior: ForkBehavior::ContributeToParent,
                        };
                    },
                ))
                .child(radio_row(
                    t,
                    "fork-own",
                    "For my own purposes".to_string(),
                    Some("Your changes are pushed to your fork.".to_string()),
                    draft_fork_behavior == ForkBehavior::ForMyOwnPurposes,
                    move |s: &mut AppState| {
                        s.dialog = Dialog::RepositorySettings {
                            tab,
                            draft_fork_behavior: ForkBehavior::ForMyOwnPurposes,
                        };
                    },
                ));
            if !is_fork {
                column = column.child(hint_text(t, "This repository is not a fork."));
            }
            column
        }
    };

    let settings_ready = s.repo_settings_loaded || s.fixture_mode;
    let can_save = settings_ready && repo_ready && !invalid_remote_url;
    let mut footer = dialog_footer(t);
    if !settings_ready {
        footer = footer.child(
            hint_text(t, "Loading repository settings…")
                .grow(1.0)
                .min_w(0.0),
        );
    } else if invalid_remote_url && tab != RepoSettingsTab::Remote {
        footer = footer.child(
            text("Fix the invalid remote URL on the Remote tab before saving.")
                .font(FONT_SM)
                .color(t.danger)
                .wrap()
                .grow(1.0)
                .min_w(0.0),
        );
    }
    footer = footer.child(cancel_button(t)).child(theme::primary_button(
        t,
        "repo-settings-save",
        "Save",
        can_save,
        move |s: &mut AppState, _| {
            if !(s.repo_settings_loaded || s.fixture_mode) || !can_edit_repo(s) {
                return;
            }
            let Some(repo_path) = s.active_repo_path() else {
                return;
            };
            let remote_url = s.modal_field_1.text.trim().to_string();
            if !remote_url.is_empty() && !is_valid_remote_url(&remote_url) {
                return;
            }
            let user_name = s.modal_field_2.text.trim().to_string();
            let user_email = s.modal_field_3.text.trim().to_string();
            let gitignore = s.modal_textarea.text.clone();
            if s.try_send_bg(BgCommand::SaveRepoSettings {
                repo_path,
                remote_url,
                gitignore,
                user_name,
                user_email,
            })
            .is_some()
            {
                if let Some(id) = &save_repo_id
                    && let Some(repo) = s.store.repositories.iter_mut().find(|r| &r.id == id)
                {
                    repo.fork_behavior = draft_fork_behavior;
                }
                s.save_prefs();
                s.dialog = Dialog::None;
            }
        },
    ));

    dialog_card(t, "dialog-repo-settings", "Repository settings", 600.0)
        .child(
            dialog_body()
                .child(dialog_subtitle(t, repo_name.as_str()))
                .child(
                    row()
                        .w_full()
                        .h(360.0)
                        .gap(16.0)
                        .child(
                            col()
                                .w(140.0)
                                .shrink_by(0.0)
                                .gap(2.0)
                                .child(nav(RepoSettingsTab::Remote, "Remote"))
                                .child(nav(RepoSettingsTab::IgnoredFiles, "Ignored Files"))
                                .child(nav(RepoSettingsTab::GitConfig, "Git Config"))
                                .child(nav(RepoSettingsTab::ForkBehavior, "Fork Behavior")),
                        )
                        .child(
                            col()
                                .grow(1.0)
                                .min_w(0.0)
                                .min_h(0.0)
                                .h_full()
                                .scroll(ScrollSpec {
                                    stick_bottom: false,
                                })
                                .child(content),
                        ),
                ),
        )
        .child(footer)
}

pub(super) fn preferences(s: &AppState, t: &GitTheme, tab: SettingsTab) -> El {
    let nav = |target: SettingsTab, label: &str, glyph: &'static Icon| -> El {
        let key = match target {
            SettingsTab::Accounts => "prefs-accounts",
            SettingsTab::Integrations => "prefs-integrations",
            SettingsTab::Git => "prefs-git",
            SettingsTab::Ai => "prefs-ai",
            SettingsTab::Appearance => "prefs-appearance",
            SettingsTab::Prompts => "prefs-prompts",
            SettingsTab::Advanced => "prefs-advanced",
        };
        nav_item(
            t,
            key,
            label,
            glyph,
            tab == target,
            move |s: &mut AppState| {
                if tab == SettingsTab::Accounts && target != SettingsTab::Accounts {
                    s.modal_textarea.clear();
                    s.modal_field_3.clear();
                }
                if target == SettingsTab::Git && tab != SettingsTab::Git {
                    s.modal_field_1
                        .replace_text(s.store.prefs.git_user_name.clone());
                    s.modal_field_2
                        .replace_text(s.store.prefs.git_user_email.clone());
                    s.modal_field_3
                        .replace_text(s.store.prefs.default_branch_name.clone());
                    s.remote_url_input
                        .replace_text(s.store.prefs.clone_base_dir.to_string_lossy().to_string());
                } else if target == SettingsTab::Ai && tab != SettingsTab::Ai {
                    s.model_filter.clear();
                    if s.opencode_models.is_empty() && !s.loading_opencode_models {
                        s.request_opencode_models();
                    }
                } else if target == SettingsTab::Accounts && tab != SettingsTab::Accounts {
                    s.modal_field_3.clear();
                    s.modal_textarea.clear();
                }
                s.dialog = Dialog::Preferences { tab: target };
            },
        )
    };

    let content = match tab {
        SettingsTab::Accounts => {
            let mut column = col()
                .w_full()
                .gap(10.0)
                .child(section_title(t, "Signed in"));
            if s.store.accounts.is_empty() {
                column = column.child(hint_text(t, "No accounts are signed in yet."));
            }
            for account in &s.store.accounts {
                column = column.child(account_card(t, account));
            }
            let endpoint_error = normalize_auth_endpoint(&s.modal_field_3.text).err();
            let token_ready = !s.modal_textarea.text.trim().is_empty() && endpoint_error.is_none();
            column = column
                .child(h_divider_keyed(t, "prefs-accounts-divider"))
                .child(section_title(t, "Add an account"))
                .child(
                    row()
                        .w_full()
                        .gap(10.0)
                        .center_y()
                        .child(theme::secondary_button(
                            t,
                            "prefs-import-gh",
                            "Import from gh CLI",
                            true,
                            |s: &mut AppState, _| {
                                s.send_bg(BgCommand::DiscoverGitHubAccount);
                                s.push_toast("Looking for a GitHub CLI login…", false);
                            },
                        ))
                        .child(
                            hint_text(t, "Uses the token gh auth login stored for github.com.")
                                .grow(1.0)
                                .min_w(0.0),
                        ),
                )
                .child(
                    col()
                        .w_full()
                        .gap(5.0)
                        .child(
                            row()
                                .w_full()
                                .gap(8.0)
                                .center_y()
                                .child(theme::secondary_button(
                                    t,
                                    "prefs-import-origin-cli",
                                    "Import from origin CLI",
                                    true,
                                    |s: &mut AppState, _| {
                                        s.send_bg(BgCommand::DiscoverOriginAccount);
                                        s.push_toast("Looking for an Origin CLI login…", false);
                                    },
                                ))
                                .child(theme::secondary_button(
                                    t,
                                    "prefs-login-origin-browser",
                                    "Sign in with Origin",
                                    true,
                                    |s: &mut AppState, _| {
                                        s.send_bg(BgCommand::LoginOriginBrowser { hostname: None });
                                        s.push_toast("Opening Origin sign-in in browser…", false);
                                    },
                                )),
                        )
                        .child(hint_text(
                            t,
                            "Uses origin auth login, CURSOR_API_KEY, or CURSOR_AUTH_TOKEN.",
                        )),
                )
                .child(form_field(
                    t,
                    "Server",
                    theme::input_box(
                        t,
                        "prefs-auth-endpoint",
                        &s.modal_field_3,
                        GITHUB_API,
                        |s: &mut AppState| &mut s.modal_field_3,
                    ),
                ));
            if let Some(err) = endpoint_error {
                column = column.child(text(err).font(FONT_SM).color(t.danger).wrap());
            }
            column
                .child(form_field(
                    t,
                    "Personal access token",
                    secret_box(
                        t,
                        "prefs-auth-token",
                        &s.modal_textarea,
                        "ghp_…",
                        |s: &mut AppState| &mut s.modal_textarea,
                    ),
                ))
                .child(
                    row()
                        .w_full()
                        .gap(10.0)
                        .center_y()
                        .child(
                            hint_text(
                                t,
                                "Needs the repo, read:org and workflow scopes. For GitHub \
                                 Enterprise, enter your server's API address. For Origin, \
                                 enter origin.cursor.com with a Cursor API key or oit_… token.",
                            )
                            .grow(1.0)
                            .min_w(0.0),
                        )
                        .child(theme::primary_button(
                            t,
                            "prefs-sign-in-token",
                            "Sign in with Token",
                            token_ready,
                            |s: &mut AppState, _| {
                                let token = s.modal_textarea.text.trim().to_string();
                                if token.is_empty() {
                                    return;
                                }
                                let Ok((endpoint, is_enterprise)) =
                                    normalize_auth_endpoint(&s.modal_field_3.text)
                                else {
                                    return;
                                };
                                s.send_bg(BgCommand::AuthenticateAccount {
                                    endpoint,
                                    token,
                                    is_enterprise,
                                });
                                s.modal_textarea.clear();
                                s.push_toast("Signing in…", false);
                            },
                        )),
                )
        }
        SettingsTab::Integrations => {
            let active_editor_id = s.selected_editor().map(|e| e.id.as_str()).unwrap_or("");
            let active_shell_id = s.selected_shell().map(|sh| sh.id.as_str()).unwrap_or("");
            #[cfg(not(target_arch = "wasm32"))]
            let header = row()
                .w_full()
                .center_y()
                .child(
                    text("External editor")
                        .font(FONT_UI_SEMIBOLD)
                        .color(t.text)
                        .grow(1.0),
                )
                .child(theme::secondary_button(
                    t,
                    "prefs-integrations-refresh",
                    "Refresh",
                    true,
                    |s: &mut AppState, _| {
                        s.editors = crate::git::persist::detect_external_editors();
                        s.shells = crate::git::persist::detect_external_shells();
                    },
                ));
            #[cfg(target_arch = "wasm32")]
            let header = text("External editor").font(FONT_UI_SEMIBOLD).color(t.text);

            let mut column = col().w_full().gap(4.0).child(header);
            if s.editors.is_empty() {
                column = column.child(hint_text(t, "No editors found."));
            }
            for editor in &s.editors {
                let id = editor.id.clone();
                let selected = active_editor_id == editor.id;
                let hint = (editor.bundle_id.is_none() && editor.command != "open")
                    .then(|| format!("CLI ({})", editor.command));
                column = column.child(radio_row(
                    t,
                    &format!("editor-{id}"),
                    editor.name.clone(),
                    hint,
                    selected,
                    move |s: &mut AppState| {
                        s.store.prefs.selected_editor_id = id.clone();
                        s.save_prefs();
                    },
                ));
            }
            column = column
                .child(h_divider_keyed(t, "prefs-editor-divider"))
                .child(text("Shell").font(FONT_UI_SEMIBOLD).color(t.text));
            if s.shells.is_empty() {
                column = column.child(hint_text(t, "No shells found."));
            }
            for shell in &s.shells {
                let id = shell.id.clone();
                let selected = active_shell_id == shell.id;
                column = column.child(radio_row(
                    t,
                    &format!("shell-{id}"),
                    shell.name.clone(),
                    None,
                    selected,
                    move |s: &mut AppState| {
                        s.store.prefs.selected_shell_id = id.clone();
                        s.save_prefs();
                    },
                ));
            }
            column
        }
        SettingsTab::Git => {
            let git_name = s.modal_field_1.text.trim();
            let git_email = s.modal_field_2.text.trim();
            let branch = s.modal_field_3.text.trim();
            let clone_dir = s.remote_url_input.text.trim();
            let name_error = has_line_break(git_name).then_some("Name cannot contain line breaks.");
            let email_error =
                has_line_break(git_email).then_some("Email cannot contain line breaks.");
            let branch_error = if branch.is_empty() {
                Some("Default branch cannot be empty.".to_string())
            } else {
                git_exec::validate_ref_name(branch)
                    .err()
                    .map(|err| err.to_string())
            };
            let clone_dir_error = clone_dir
                .is_empty()
                .then_some("Clone directory cannot be empty.");
            let git_valid = name_error.is_none()
                && email_error.is_none()
                && branch_error.is_none()
                && clone_dir_error.is_none();

            let mut column = col()
                .w_full()
                .gap(12.0)
                .child(text("Git").font(FONT_UI_SEMIBOLD).color(t.text))
                .child(form_field(
                    t,
                    "Name",
                    theme::submit_input(
                        t,
                        "prefs-git-name",
                        &s.modal_field_1,
                        "(unset)",
                        |s: &mut AppState| &mut s.modal_field_1,
                        save_git_preferences,
                    ),
                ));
            if let Some(err) = name_error {
                column = column.child(text(err).font(FONT_SM).color(t.danger).wrap());
            }
            column = column.child(form_field(
                t,
                "Email",
                theme::submit_input(
                    t,
                    "prefs-git-email",
                    &s.modal_field_2,
                    "(unset)",
                    |s: &mut AppState| &mut s.modal_field_2,
                    save_git_preferences,
                ),
            ));
            if let Some(err) = email_error {
                column = column.child(text(err).font(FONT_SM).color(t.danger).wrap());
            }
            column = column.child(form_field(
                t,
                "Default branch",
                theme::submit_input(
                    t,
                    "prefs-default-branch",
                    &s.modal_field_3,
                    "main",
                    |s: &mut AppState| &mut s.modal_field_3,
                    save_git_preferences,
                ),
            ));
            if let Some(err) = branch_error {
                column = column.child(text(err).font(FONT_SM).color(t.danger).wrap());
            }
            column = column.child(form_field(
                t,
                "Clone directory",
                theme::submit_input(
                    t,
                    "prefs-clone-dir",
                    &s.remote_url_input,
                    "/path/to/repos",
                    |s: &mut AppState| &mut s.remote_url_input,
                    save_git_preferences,
                ),
            ));
            if let Some(err) = clone_dir_error {
                column = column.child(text(err).font(FONT_SM).color(t.danger).wrap());
            }
            column.child(row().w_full().justify_end().child(theme::primary_button(
                t,
                "prefs-save-git",
                "Save Git Settings",
                git_valid,
                |s: &mut AppState, _| save_git_preferences(s),
            )))
        }
        SettingsTab::Ai => ai_settings(s, t),
        SettingsTab::Appearance => {
            let current = s.store.prefs.theme;
            col()
                .w_full()
                .gap(12.0)
                .child(section_title(t, "Theme"))
                .child(
                    row()
                        .w_full()
                        .gap(12.0)
                        .child(theme_card(t, "Dark", ThemePreference::Dark, current))
                        .child(theme_card(t, "Light", ThemePreference::Light, current))
                        .child(theme_card(t, "System", ThemePreference::System, current)),
                )
                .child(hint_text(
                    t,
                    "System follows your computer's appearance and switches with it.",
                ))
        }
        SettingsTab::Prompts => col()
            .w_full()
            .gap(8.0)
            .child(text("Prompts").font(FONT_UI_SEMIBOLD).color(t.text))
            .child(checkbox_row(
                t,
                "prefs-confirm-discard",
                "Show confirmation when discarding changes",
                s.store.prefs.confirm_discard_changes,
                |s: &mut AppState| {
                    s.store.prefs.confirm_discard_changes = !s.store.prefs.confirm_discard_changes;
                    s.save_prefs();
                },
            ))
            .child(checkbox_row(
                t,
                "prefs-confirm-discard-permanently",
                "Show confirmation when discarding changes permanently",
                s.store.prefs.confirm_discard_changes_permanently,
                |s: &mut AppState| {
                    s.store.prefs.confirm_discard_changes_permanently =
                        !s.store.prefs.confirm_discard_changes_permanently;
                    s.save_prefs();
                },
            ))
            .child(checkbox_row(
                t,
                "prefs-confirm-force-push",
                "Show confirmation when force pushing",
                s.store.prefs.confirm_force_push,
                |s: &mut AppState| {
                    s.store.prefs.confirm_force_push = !s.store.prefs.confirm_force_push;
                    s.save_prefs();
                },
            ))
            .child(checkbox_row(
                t,
                "prefs-confirm-branch-delete",
                "Show confirmation when deleting a branch",
                s.store.prefs.confirm_branch_delete,
                |s: &mut AppState| {
                    s.store.prefs.confirm_branch_delete = !s.store.prefs.confirm_branch_delete;
                    s.save_prefs();
                },
            ))
            .child(checkbox_row(
                t,
                "prefs-confirm-repo-removal",
                "Show confirmation when removing a repository",
                s.store.prefs.confirm_repo_removal,
                |s: &mut AppState| {
                    s.store.prefs.confirm_repo_removal = !s.store.prefs.confirm_repo_removal;
                    s.save_prefs();
                },
            ))
            .child(checkbox_row(
                t,
                "prefs-confirm-undo",
                "Show confirmation when undoing a commit",
                s.store.prefs.confirm_undo_commit,
                |s: &mut AppState| {
                    s.store.prefs.confirm_undo_commit = !s.store.prefs.confirm_undo_commit;
                    s.save_prefs();
                },
            ))
            .child(checkbox_row(
                t,
                "prefs-confirm-stash-overwrite",
                "Show confirmation when overwriting a stash",
                s.store.prefs.confirm_stash_overwrite,
                |s: &mut AppState| {
                    s.store.prefs.confirm_stash_overwrite = !s.store.prefs.confirm_stash_overwrite;
                    s.save_prefs();
                },
            ))
            .child(checkbox_row(
                t,
                "prefs-background-fetch",
                "Fetch changes in the background",
                s.store.prefs.background_fetch_enabled,
                |s: &mut AppState| {
                    s.store.prefs.background_fetch_enabled =
                        !s.store.prefs.background_fetch_enabled;
                    s.save_prefs();
                },
            )),
        SettingsTab::Advanced => col()
            .w_full()
            .gap(8.0)
            .child(text("Advanced").font(FONT_UI_SEMIBOLD).color(t.text))
            .child(checkbox_row(
                t,
                "prefs-diff-checkmarks",
                "Show diff check marks",
                s.store.prefs.show_diff_checkmarks,
                |s: &mut AppState| {
                    s.store.prefs.show_diff_checkmarks = !s.store.prefs.show_diff_checkmarks;
                    s.save_prefs();
                },
            ))
            .child(checkbox_row(
                t,
                "prefs-absolute-dates",
                "Prefer absolute dates",
                s.store.prefs.prefer_absolute_dates,
                |s: &mut AppState| {
                    s.store.prefs.prefer_absolute_dates = !s.store.prefs.prefer_absolute_dates;
                    s.save_prefs();
                },
            ))
            .child(checkbox_row(
                t,
                "prefs-hide-whitespace",
                "Hide whitespace changes in diffs",
                s.store.prefs.hide_whitespace_changes,
                |s: &mut AppState| {
                    s.store.prefs.hide_whitespace_changes = !s.store.prefs.hide_whitespace_changes;
                    s.save_prefs();
                },
            ))
            .child(checkbox_row(
                t,
                "prefs-hide-whitespace-history",
                "Hide whitespace changes in history",
                s.store.prefs.hide_whitespace_history,
                |s: &mut AppState| {
                    s.store.prefs.hide_whitespace_history = !s.store.prefs.hide_whitespace_history;
                    s.save_prefs();
                },
            )),
    };

    let about = text("About Graft")
        .font(FONT_UI_MEDIUM)
        .color(t.link)
        .cursor(Cursor::Pointer)
        .on_press(|s: &mut AppState| {
            dismiss_dialog(s);
            s.dialog = Dialog::About;
        });
    let footer =
        dialog_footer(t)
            .child(about)
            .child(el().grow(1.0))
            .child(theme::secondary_button(
                t,
                "dialog-done",
                "Done",
                true,
                |s: &mut AppState, _| dismiss_dialog(s),
            ));

    dialog_card(t, "dialog-preferences", "Preferences", 640.0)
        .child(
            row()
                .w_full()
                .h(420.0)
                .min_h(0.0)
                .shrink()
                .child(
                    col()
                        .w(170.0)
                        .h_full()
                        .padding(10.0)
                        .gap(2.0)
                        .border_sides([0.0, 1.0, 0.0, 0.0], t.border)
                        .scroll(ScrollSpec {
                            stick_bottom: false,
                        })
                        .child(nav(SettingsTab::Accounts, "Accounts", &icons::PEOPLE))
                        .child(nav(SettingsTab::Integrations, "Integrations", &icons::CODE))
                        .child(nav(SettingsTab::Git, "Git", &icons::GIT_COMMIT))
                        .child(nav(SettingsTab::Ai, "AI", &icons::SPARKLE))
                        .child(nav(
                            SettingsTab::Appearance,
                            "Appearance",
                            &rune_theme_opencode::icons::EYE,
                        ))
                        .child(nav(
                            SettingsTab::Prompts,
                            "Prompts",
                            &rune_theme_opencode::icons::PROMPT,
                        ))
                        .child(nav(SettingsTab::Advanced, "Advanced", &icons::GEAR)),
                )
                .child(
                    col()
                        .key(format!("prefs-content-{tab:?}"))
                        .grow(1.0)
                        .min_w(0.0)
                        .min_h(0.0)
                        .h_full()
                        .padding(20.0)
                        .scroll(ScrollSpec {
                            stick_bottom: false,
                        })
                        .transition(Transition::opacity())
                        .transition_motion(SPRING_POPOVER, SPRING_POPOVER)
                        .child(content),
                ),
        )
        .child(footer)
}

fn section_title(t: &GitTheme, label: &str) -> El {
    text(label.to_string()).font(FONT_UI_SEMIBOLD).color(t.text)
}

/// Parse `"provider/model#variant"` into `(provider, model, optional_variant)`.
/// Splits on the first `'/'` and last `'#'` in the tail so multi-slash model IDs work.
fn parse_model_ref(spec: &str) -> (String, String, Option<String>) {
    let trimmed = spec.trim();
    let (provider, tail) = match trimmed.split_once('/') {
        Some((p, t)) => (p.to_string(), t),
        None => (String::new(), trimmed),
    };
    let (model, variant) = match tail.rsplit_once('#') {
        Some((m, v)) if !v.is_empty() => (m.to_string(), Some(v.to_string())),
        Some((m, _)) => (m.to_string(), None),
        None => (tail.to_string(), None),
    };
    (provider, model, variant)
}

fn format_model_selection(m: &OpenCodeModelInfo) -> String {
    if m.variants.iter().any(|v| v == "low") {
        format!("{}#low", m.key())
    } else if m.variants.iter().any(|v| v == "none") {
        format!("{}#none", m.key())
    } else {
        m.key()
    }
}

fn provider_pill(t: &GitTheme, provider: &str, bg: Color) -> El {
    row()
        .h(16.0)
        .px(5.0)
        .shrink_by(0.0)
        .center()
        .radius(4.0)
        .fill(bg)
        .border(1.0, t.border_muted)
        .child(text(provider.to_string()).font(FONT_XS).color(t.text_muted))
}

fn variant_chip(t: &GitTheme, label: &str, active: bool, target_spec: String) -> El {
    row()
        .key(format!("prefs-model-variant-{label}"))
        .role("button")
        .h(20.0)
        .px(7.0)
        .center()
        .radius(10.0)
        .border(1.0, if active { t.accent } else { t.border })
        .fill(if active { t.box_selected_bg } else { t.box_bg })
        .hover_fill(if active {
            t.box_selected_bg
        } else {
            t.hover_overlay
        })
        .hover_motion(HOVER_IN, HOVER_OUT)
        .cursor(Cursor::Pointer)
        .on_press(move |s: &mut AppState| {
            s.store.prefs.opencode_model = target_spec.clone();
            s.save_prefs();
        })
        .child(
            text(label.to_string())
                .font(if active { FONT_SM_SEMIBOLD } else { FONT_SM })
                .color(if active { t.text } else { t.text_secondary }),
        )
}

fn ai_settings(s: &AppState, t: &GitTheme) -> El {
    let current_spec = if s.store.prefs.opencode_model.trim().is_empty() {
        DEFAULT_OPENCODE_MODEL
    } else {
        s.store.prefs.opencode_model.as_str()
    };
    let (sel_provider, sel_model, sel_variant) = parse_model_ref(current_spec);
    let matched_model = s
        .opencode_models
        .iter()
        .find(|m| m.provider_id == sel_provider && m.model_id == sel_model);
    let display_name = matched_model
        .map(|m| m.name.as_str())
        .unwrap_or(sel_model.as_str());

    let mut top_row = row().w_full().gap(6.0).center_y().child(
        text(display_name.to_string())
            .font(FONT_UI_SEMIBOLD)
            .color(t.text)
            .min_w(0.0)
            .shrink()
            .truncate(),
    );
    if !sel_provider.is_empty() {
        top_row = top_row.child(provider_pill(t, &sel_provider, t.box_bg));
    }
    top_row = top_row.child(spacer());
    if current_spec != DEFAULT_OPENCODE_MODEL {
        top_row = top_row.child(
            text("Reset default")
                .font(FONT_SM_SEMIBOLD)
                .color(t.link)
                .shrink_by(0.0)
                .cursor(Cursor::Pointer)
                .on_press(|s: &mut AppState| {
                    s.store.prefs.opencode_model = DEFAULT_OPENCODE_MODEL.to_string();
                    s.save_prefs();
                }),
        );
    }

    let mut current_card = col()
        .key("prefs-current-model-card")
        .w_full()
        .padding(10.0)
        .gap(8.0)
        .radius(RADIUS)
        .fill(t.box_alt_bg)
        .border(1.0, t.border)
        .child(top_row)
        .child(
            text(current_spec.to_string())
                .font(FONT_MONO_SM)
                .color(t.text_muted)
                .selectable(true)
                .truncate(),
        );

    if let Some(m) = matched_model
        && !m.variants.is_empty()
    {
        let base_key = m.key();
        let mut variants_row = row()
            .w_full()
            .flex_wrap()
            .gap(5.0)
            .center_y()
            .child(text("Reasoning:").font(FONT_SM).color(t.text_muted));
        let has_default_variant = m.variants.iter().any(|v| v == "default");
        if !has_default_variant {
            variants_row = variants_row.child(variant_chip(
                t,
                "default",
                sel_variant.is_none(),
                base_key.clone(),
            ));
        }
        for variant in &m.variants {
            let active = sel_variant.as_deref() == Some(variant.as_str())
                || (sel_variant.is_none() && variant == "default");
            let spec = format!("{base_key}#{variant}");
            variants_row = variants_row.child(variant_chip(t, variant, active, spec));
        }
        current_card = current_card.child(variants_row);
    }

    let mut list = col()
        .key("prefs-model-list")
        .w_full()
        .h(210.0)
        .shrink_by(0.0)
        .padding(4.0)
        .gap(1.0)
        .radius(RADIUS_SM)
        .border(1.0, t.border)
        .fill(t.box_bg)
        .scroll(ScrollSpec {
            stick_bottom: false,
        });

    if s.loading_opencode_models && s.opencode_models.is_empty() {
        list = list.child(
            row().w_full().padding(10.0).child(
                text("Loading models from OpenCode…")
                    .font(FONT_SM)
                    .color(t.text_muted),
            ),
        );
    } else if let Some(err) = &s.opencode_models_error
        && s.opencode_models.is_empty()
    {
        list = list.child(
            col()
                .w_full()
                .padding(10.0)
                .gap(4.0)
                .child(text(err.clone()).font(FONT_SM).color(t.danger).wrap())
                .child(hint_text(
                    t,
                    "Make sure OpenCode is running, then click Refresh.",
                )),
        );
    } else {
        let query = s.model_filter.text.trim().to_lowercase();
        let filtered: Vec<&OpenCodeModelInfo> = s
            .opencode_models
            .iter()
            .filter(|m| {
                query.is_empty()
                    || m.name.to_lowercase().contains(&query)
                    || m.provider_id.to_lowercase().contains(&query)
                    || m.model_id.to_lowercase().contains(&query)
            })
            .take(120)
            .collect();
        if filtered.is_empty() {
            let empty_msg = if query.is_empty() {
                "No chat models available."
            } else {
                "No models match your filter."
            };
            list = list.child(
                row()
                    .w_full()
                    .padding(10.0)
                    .child(text(empty_msg).font(FONT_SM).color(t.text_muted)),
            );
        } else {
            for m in filtered {
                let model_key = m.key();
                let is_selected = m.provider_id == sel_provider && m.model_id == sel_model;
                let next_spec = format_model_selection(m);
                let marker = if is_selected {
                    icon(&icons::CHECK, 12.0).color(t.accent)
                } else {
                    el().size(12.0, 12.0)
                };
                list = list.child(
                    row()
                        .key(format!("model-row-{model_key}"))
                        .role("button")
                        .w_full()
                        .h(36.0)
                        .shrink_by(0.0)
                        .px(8.0)
                        .gap(8.0)
                        .center_y()
                        .radius(RADIUS_SM)
                        .fill(if is_selected {
                            t.box_selected_bg
                        } else {
                            Color::TRANSPARENT
                        })
                        .hover_fill(if is_selected {
                            t.box_selected_bg
                        } else {
                            t.hover_overlay
                        })
                        .hover_motion(HOVER_IN, HOVER_OUT)
                        .cursor(Cursor::Pointer)
                        .on_press(move |s: &mut AppState| {
                            s.store.prefs.opencode_model = next_spec.clone();
                            s.save_prefs();
                        })
                        .child(marker)
                        .child(
                            col()
                                .grow(1.0)
                                .min_w(0.0)
                                .gap(1.0)
                                .child(
                                    text(m.name.clone())
                                        .font(if is_selected { FONT_UI_MEDIUM } else { FONT_UI })
                                        .color(t.text)
                                        .truncate(),
                                )
                                .child(
                                    text(model_key).font(FONT_SM).color(t.text_muted).truncate(),
                                ),
                        )
                        .child(provider_pill(t, &m.provider_id, t.box_alt_bg)),
                );
            }
        }
    }

    col()
        .w_full()
        .gap(10.0)
        .child(
            row()
                .w_full()
                .gap(8.0)
                .center_y()
                .child(section_title(t, "Commit messages"))
                .child(
                    row()
                        .h(18.0)
                        .px(7.0)
                        .center()
                        .radius(9.0)
                        .fill(t.success_bg)
                        .border(1.0, t.success_border)
                        .child(text("Read-only").font(FONT_XS).color(t.success)),
                ),
        )
        .child(hint_text(
            t,
            "Generate commit summaries and descriptions using your local OpenCode service. Read-only: sends only the selected diff with no tools, shell access, or file edits.",
        ))
        .child(current_card)
        .child(
            row()
                .w_full()
                .gap(8.0)
                .center_y()
                .child(
                    search_box(
                        t,
                        "prefs-model-filter",
                        &s.model_filter,
                        "Filter models…",
                        |s: &mut AppState| &mut s.model_filter,
                    )
                    .grow(1.0)
                    .min_w(0.0),
                )
                .child(theme::secondary_button(
                    t,
                    "prefs-models-refresh",
                    if s.loading_opencode_models {
                        "Refreshing…"
                    } else {
                        "Refresh"
                    },
                    !s.loading_opencode_models,
                    |s: &mut AppState, _| s.request_opencode_models(),
                )),
        )
        .child(list)
}

fn account_card(t: &GitTheme, account: &GitAccount) -> El {
    let host = account
        .endpoint
        .trim_start_matches("https://")
        .trim_start_matches("http://")
        .trim_start_matches("api.")
        .trim_end_matches("/api/v3")
        .to_string();
    let id = account.id.clone();
    row()
        .key(format!("account-{}", account.id))
        .w_full()
        .padding(10.0)
        .gap(10.0)
        .center_y()
        .radius(RADIUS)
        .fill(t.box_alt_bg)
        .border(1.0, t.border_muted)
        .child(theme::avatar_badge_themed(&account.name, 32.0, t.dark))
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(1.0)
                .child(
                    text(if account.name.is_empty() {
                        account.login.as_str()
                    } else {
                        account.name.as_str()
                    })
                    .font(FONT_UI_SEMIBOLD)
                    .color(t.text)
                    .truncate(),
                )
                .child(
                    text(format!("@{} · {host}", account.login))
                        .font(FONT_SM)
                        .color(t.text_secondary)
                        .truncate(),
                ),
        )
        .child(
            row()
                .h(18.0)
                .px(7.0)
                .gap(4.0)
                .center()
                .radius(9.0)
                .fill(t.success_bg)
                .child(icon(&icons::CHECK, 10.0).color(t.success))
                .child(
                    text(account.provider_label())
                        .font(FONT_SM_SEMIBOLD)
                        .color(t.success),
                ),
        )
        .child(theme::secondary_button(
            t,
            format!("account-sign-out-{}", account.id),
            "Sign out",
            true,
            move |s: &mut AppState, _| {
                s.store.accounts.retain(|a| a.id != id);
                s.remote_repos.retain(|r| r.account_id != id);
                s.save_prefs();
            },
        ))
}

/// A masked single-line field for tokens, in the same Rune frame as theme::input_box.
fn secret_box(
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
        .center_y()
        .radius(RADIUS)
        .fill(t.raised_bg)
        .focus_within_ring(1.0, -1.0, t.focus)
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
                        .label("Personal access token")
                        .grow(1.0)
                        .min_w(0.0)
                        .single_line()
                        .secure()
                        .no_focus_ring()
                        .color(t.text)
                        .placeholder(placeholder, t.text_muted)
                        .caret(t.text, t.accent.alpha(0.35))
                        .on_edit(access),
                ),
        );
    k.elevate(field, k.elevation.input())
}

/// GitHub Desktop's appearance picker, in Rune's flat style: a miniature of the app drawn in
/// that theme's own tokens (System shows dark and light side by side), a radio and a label.
fn theme_card(t: &GitTheme, label: &str, target: ThemePreference, current: ThemePreference) -> El {
    let selected = target == current;
    let preview = match target {
        ThemePreference::Dark => mini_app(&GitTheme::for_mode(true)),
        ThemePreference::Light => mini_app(&GitTheme::for_mode(false)),
        ThemePreference::System => row()
            .w_full()
            .h_full()
            .child(mini_app(&GitTheme::for_mode(true)).w_frac(0.5))
            .child(mini_app(&GitTheme::for_mode(false)).w_frac(0.5)),
    };
    let frame = col()
        .w_full()
        .h(96.0)
        .padding(3.0)
        .radius(11.0)
        .border(
            2.0,
            if selected {
                t.accent
            } else {
                Color::TRANSPARENT
            },
        )
        .hover_border(if selected {
            t.accent
        } else {
            t.border_contrast
        })
        .hover_motion(HOVER_IN, HOVER_OUT)
        .child(
            col()
                .w_full()
                .h_full()
                .radius(8.0)
                .clip_rounded(8.0)
                .border(1.0, t.border)
                .child(preview),
        );
    col()
        .key(format!("prefs-theme-{}", label.to_lowercase()))
        .grow(1.0)
        .min_w(0.0)
        .gap(8.0)
        .cursor(Cursor::Pointer)
        .on_press(move |s: &mut AppState, tx: &mut rune::Tx| {
            tx.color_motion(rune::Spring::NONE);
            s.store.prefs.theme = target;
            s.save_prefs();
        })
        .child(frame)
        .child(
            row()
                .gap(6.0)
                .center_y()
                .child(radio_dot(t, selected))
                .child(
                    text(label.to_string())
                        .font(if selected { FONT_UI_SEMIBOLD } else { FONT_UI })
                        .color(t.text),
                ),
        )
}

/// A tiny GitHub Desktop: toolbar, sidebar with a selected row, and a diff with an added and
/// a removed line, all in the given theme's colours.
fn mini_app(p: &GitTheme) -> El {
    let line = |w: f32, c: Color| el().h(3.0).w_frac(w).radius(1.5).fill(c);
    let sidebar = col()
        .w_frac(0.36)
        .h_full()
        .fill(p.box_bg)
        .border_sides([0.0, 1.0, 0.0, 0.0], p.border)
        .py(5.0)
        .gap(4.0)
        .child(
            row()
                .w_full()
                .px(4.0)
                .child(line(0.7, p.text_muted.alpha(0.6))),
        )
        .child(
            row()
                .w_full()
                .h(8.0)
                .px(4.0)
                .center_y()
                .fill(p.accent)
                .child(line(0.6, p.text_on_accent.alpha(0.85))),
        )
        .child(
            row()
                .w_full()
                .px(4.0)
                .child(line(0.8, p.text_muted.alpha(0.6))),
        )
        .child(
            row()
                .w_full()
                .px(4.0)
                .child(line(0.55, p.text_muted.alpha(0.6))),
        );
    let diff_line = |fill: Color, w: f32, ink: Color| {
        row()
            .w_full()
            .h(7.0)
            .px(4.0)
            .center_y()
            .fill(fill)
            .child(line(w, ink))
    };
    let diff = col()
        .grow(1.0)
        .h_full()
        .fill(p.bg)
        .py(5.0)
        .gap(1.0)
        .child(diff_line(p.bg, 0.6, p.text_muted.alpha(0.5)))
        .child(diff_line(p.diff_del_bg, 0.75, p.diff_del_text.alpha(0.7)))
        .child(diff_line(p.diff_add_bg, 0.55, p.diff_add_text.alpha(0.7)))
        .child(diff_line(p.diff_add_bg, 0.7, p.diff_add_text.alpha(0.7)))
        .child(diff_line(p.bg, 0.45, p.text_muted.alpha(0.5)));
    col()
        .w_full()
        .h_full()
        .fill(p.bg)
        .child(
            row()
                .w_full()
                .h(14.0)
                .px(5.0)
                .gap(3.0)
                .center_y()
                .fill(p.toolbar_bg)
                .border_sides([0.0, 0.0, 1.0, 0.0], p.border)
                .child(
                    el().size(4.0, 4.0)
                        .radius(2.0)
                        .fill(p.text_muted.alpha(0.5)),
                )
                .child(
                    el().size(4.0, 4.0)
                        .radius(2.0)
                        .fill(p.text_muted.alpha(0.5)),
                )
                .child(
                    el().size(4.0, 4.0)
                        .radius(2.0)
                        .fill(p.text_muted.alpha(0.5)),
                )
                .child(
                    el().w(18.0)
                        .h(3.0)
                        .ml(4.0)
                        .radius(1.5)
                        .fill(p.text_muted.alpha(0.6)),
                ),
        )
        .child(row().w_full().grow(1.0).child(sidebar).child(diff))
}
