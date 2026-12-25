//! Repository lifecycle dialogs: clone, create, add local, publish, remove, and alias.

use std::path::{Path, PathBuf};

use crate::git::*;
use rune::{Color, Cursor, El, ScrollSpec, TextEdit, col, icon, row, text};

use super::{
    cancel_button, checkbox_row, dialog_body, dialog_card, dialog_footer, dialog_subtitle,
    dialog_tab, form_field, hint_text, path_field, search_box, template_list,
};
use crate::icons;
use crate::state::{AppState, BgCommand, CloneTab, Dialog};
use crate::theme::{
    self, FONT_SM, FONT_UI, FONT_UI_MEDIUM, FONT_UI_SEMIBOLD, GitTheme, HOVER_IN, HOVER_OUT,
    RADIUS, RADIUS_SM,
};

const INVALID_REPO_NAME_MSG: &str = "Repository name cannot be '.' or '..', end with '.' or a space, contain '/', '\\', ':', control characters, or use a reserved Windows name.";

fn repo_name_from_url(url: &str) -> String {
    let trimmed = url
        .trim()
        .split(['?', '#'])
        .next()
        .unwrap_or("")
        .trim_end_matches(['/', '\\']);
    let segment = trimmed
        .rsplit(['/', '\\', ':'])
        .find(|part| !part.is_empty())
        .unwrap_or("repository");
    let name = segment.strip_suffix(".git").unwrap_or(segment);
    let sanitized: String = name
        .replace("..", "-")
        .chars()
        .map(|ch| {
            if ch.is_control() || ch.is_whitespace() || matches!(ch, '/' | '\\' | ':') {
                '-'
            } else {
                ch
            }
        })
        .collect();
    let sanitized = sanitized.trim_matches(['-', '.']);
    if sanitized.is_empty() {
        "repository".to_string()
    } else {
        sanitized.to_string()
    }
}

/// Host of a clone URL's remote, for `https://host/…`, `ssh://git@host/…` and `git@host:…`.
fn clone_url_host(url: &str) -> Option<&str> {
    let rest = url.trim();
    let rest = rest.split_once("://").map_or(rest, |(_, rest)| rest);
    let authority = rest.split(['/', '?', '#']).next()?;
    let host_port = authority.rsplit('@').next()?;
    let host = if let Some(inner) = host_port.strip_prefix('[') {
        let end = inner.find(']')?;
        let after = &inner[end + 1..];
        if end == 0 || (!after.is_empty() && !after.starts_with(':')) {
            return None;
        }
        &host_port[..=end + 1]
    } else {
        host_port.split(':').next()?
    };
    (!host.is_empty()).then_some(host)
}

fn is_cursor_codebase_url(url: &str) -> bool {
    let Some((scheme, rest)) = url.trim().split_once("://") else {
        return false;
    };
    if !scheme.eq_ignore_ascii_case("https") {
        return false;
    }
    let Some((authority, rest_after_slash)) = rest.split_once('/') else {
        return false;
    };
    if authority.contains(['?', '#']) {
        return false;
    }
    let Some(host) = clone_url_host(url) else {
        return false;
    };
    let path = rest_after_slash
        .split(['?', '#'])
        .next()
        .unwrap_or(rest_after_slash);
    host.eq_ignore_ascii_case("cursor.com") && path.starts_with("codebase/")
}

#[allow(clippy::too_many_arguments)]
fn path_field_submit(
    t: &GitTheme,
    label: &str,
    key: &str,
    edit: &TextEdit,
    placeholder: impl Into<String>,
    start: PathBuf,
    access: fn(&mut AppState) -> &mut TextEdit,
    on_submit: impl Fn(&mut AppState) + 'static,
) -> El {
    form_field(
        t,
        label,
        row()
            .w_full()
            .gap(8.0)
            .center_y()
            .child(
                theme::submit_input(t, key, edit, placeholder, access, on_submit)
                    .grow(1.0)
                    .min_w(0.0),
            )
            .child(super::choose_folder_button(t, key, start, access)),
    )
}

fn is_windows_reserved_name(name: &str) -> bool {
    let base = name.split('.').next().unwrap_or(name);
    matches!(
        base.to_ascii_uppercase().as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

fn is_valid_repo_name(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name.contains(['/', '\\', ':'])
        && !name.ends_with(['.', ' '])
        && !name.chars().any(char::is_control)
        && !is_windows_reserved_name(name)
}

fn is_valid_org_name(org: &str) -> bool {
    !org.contains(['/', '\\', '?', '#'])
        && !org.contains("..")
        && !org.chars().any(|ch| ch.is_whitespace() || ch.is_control())
}

fn same_dir(a: &Path, b: &Path) -> bool {
    let normalize = |p: &Path| {
        let raw = p.to_string_lossy();
        let trimmed = raw.trim();
        let stripped = trimmed.trim_end_matches(['/', '\\']);
        if stripped.is_empty() && !trimmed.is_empty() {
            "/".to_string()
        } else {
            stripped.to_string()
        }
    };
    normalize(a) == normalize(b)
}

pub(super) fn clone_repository(
    s: &AppState,
    t: &GitTheme,
    tab: CloneTab,
    selected_url: Option<&str>,
) -> El {
    let clone_tab = |target: CloneTab, label: &str| -> El {
        let key = match target {
            CloneTab::GitHubCom => "clone-tab-github",
            CloneTab::Origin => "clone-tab-origin",
            CloneTab::Enterprise => "clone-tab-enterprise",
            CloneTab::Url => "clone-tab-url",
        };
        dialog_tab(t, key, label, tab == target).on_press(move |s: &mut AppState| {
            if target == tab {
                return;
            }
            if target == CloneTab::Url {
                s.modal_field_1.clear();
                s.modal_field_2
                    .replace_text(s.store.prefs.clone_base_dir.to_string_lossy().to_string());
            }
            s.dialog = Dialog::CloneRepository {
                tab: target,
                selected_url: None,
            };
        })
    };

    let description = match tab {
        CloneTab::GitHubCom => "Clone a repository from GitHub.com to your local machine.",
        CloneTab::Origin => "Clone a repository from Cursor Origin to your local machine.",
        CloneTab::Enterprise => "Clone a repository from GitHub Enterprise to your local machine.",
        CloneTab::Url => "Clone a repository by URL to your local machine.",
    };

    let mut body = dialog_body().child(dialog_subtitle(t, description)).child(
        row()
            .w_full()
            .gap(2.0)
            .border_sides([0.0, 0.0, 1.0, 0.0], t.border)
            .child(clone_tab(CloneTab::GitHubCom, "GitHub.com"))
            .child(clone_tab(CloneTab::Origin, "Origin"))
            .child(clone_tab(CloneTab::Enterprise, "Enterprise"))
            .child(clone_tab(CloneTab::Url, "URL")),
    );

    if tab == CloneTab::Url {
        body = body
            .child(form_field(
                t,
                "Repository URL",
                theme::input_box(
                    t,
                    "clone-url",
                    &s.modal_field_1,
                    "https://github.com/owner/repo.git or https://origin.cursor.com/owner/repo.git",
                    |s: &mut AppState| &mut s.modal_field_1,
                ),
            ))
            .child(path_field(
                t,
                "Local path",
                "clone-path",
                &s.modal_field_2,
                s.store.prefs.clone_base_dir.to_string_lossy(),
                s.store.prefs.clone_base_dir.clone(),
                |s: &mut AppState| &mut s.modal_field_2,
            ));
    } else {
        let filter = s.clone_filter.text.trim().to_lowercase();
        let repos: Vec<&RemoteRepoInfo> = s
            .remote_repos
            .iter()
            .filter(|r| match tab {
                CloneTab::GitHubCom => !r.is_enterprise && r.forge == ForgeKind::GitHub,
                CloneTab::Origin => r.forge == ForgeKind::Origin,
                CloneTab::Enterprise => r.is_enterprise && r.forge == ForgeKind::GitHub,
                CloneTab::Url => false,
            })
            .filter(|r| r.full_name.to_lowercase().contains(&filter))
            .collect();
        let mut list = col()
            .w_full()
            .h(190.0)
            .padding(4.0)
            .gap(1.0)
            .radius(RADIUS_SM)
            .border(1.0, t.border)
            .fill(t.box_bg)
            .scroll(ScrollSpec {
                stick_bottom: false,
            });
        if repos.is_empty() {
            let has_matching_account = s.store.accounts.iter().any(|a| match tab {
                CloneTab::GitHubCom => a.forge == ForgeKind::GitHub && !a.is_enterprise,
                CloneTab::Origin => a.is_origin(),
                CloneTab::Enterprise => a.forge == ForgeKind::GitHub && a.is_enterprise,
                CloneTab::Url => false,
            });
            let empty_msg = if !has_matching_account {
                match tab {
                    CloneTab::Origin => {
                        "Sign in to Origin in Preferences (or run `origin auth login`) to browse repositories."
                    }
                    CloneTab::Enterprise => {
                        "Sign in to a GitHub Enterprise account in Preferences to browse repositories."
                    }
                    CloneTab::GitHubCom | CloneTab::Url => {
                        "Sign in to GitHub in Preferences to browse your repositories."
                    }
                }
            } else if !filter.is_empty() {
                "No repositories match your filter."
            } else {
                "No repositories found."
            };
            list = list.child(
                text(empty_msg)
                    .font(FONT_SM)
                    .color(t.text_muted)
                    .padding(12.0)
                    .wrap(),
            );
        }
        for repo in repos {
            let on = selected_url == Some(repo.clone_url.as_str());
            let clone_url = repo.clone_url.clone();
            let name = repo.name.clone();
            let full_name = repo.full_name.clone();
            let is_private = repo.is_private;
            let is_origin = repo.forge == ForgeKind::Origin;
            let is_inbound_mirror = repo.mirror_status.as_deref() == Some("inbound");
            let repo_icon = if is_origin {
                &icons::ORIGIN
            } else {
                &icons::REPO
            };
            let mut repo_row = row()
                .key(format!("clone-repo-{}-{full_name}", repo.account_id))
                .w_full()
                .h(32.0)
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
                    #[cfg(not(target_arch = "wasm32"))]
                    let destination = crate::git::remote_ops::resolve_clone_destination(
                        &s.store.prefs.clone_base_dir,
                        &name,
                    );
                    #[cfg(target_arch = "wasm32")]
                    let destination = s.store.prefs.clone_base_dir.join(&name);
                    s.modal_field_1.replace_text(clone_url.clone());
                    s.modal_field_2
                        .replace_text(destination.to_string_lossy().to_string());
                    s.dialog = Dialog::CloneRepository {
                        tab,
                        selected_url: Some(clone_url.clone()),
                    };
                })
                .child(icon(repo_icon, 14.0).color(t.text_secondary))
                .child(
                    text(full_name.clone())
                        .font(FONT_UI)
                        .color(t.text)
                        .grow(1.0)
                        .min_w(0.0)
                        .truncate(),
                );
            if is_inbound_mirror {
                repo_row = repo_row.child(
                    row()
                        .h(18.0)
                        .px(6.0)
                        .shrink_by(0.0)
                        .center()
                        .radius(RADIUS_SM)
                        .fill(t.badge_bg)
                        .child(text("mirror").font(FONT_SM).color(t.text_secondary)),
                );
            }
            if is_private {
                repo_row = repo_row.child(icon(&icons::LOCK, 12.0).color(t.text_muted));
            }
            list = list.child(repo_row);
        }
        body = body
            .child(search_box(
                t,
                "clone-filter",
                &s.clone_filter,
                "Filter your repositories",
                |s: &mut AppState| &mut s.clone_filter,
            ))
            .child(list)
            .child(path_field(
                t,
                "Local path",
                "clone-path",
                &s.modal_field_2,
                s.store.prefs.clone_base_dir.to_string_lossy(),
                s.store.prefs.clone_base_dir.clone(),
                |s: &mut AppState| &mut s.modal_field_2,
            ));
    }

    let url = match tab {
        CloneTab::Url => s.modal_field_1.text.trim().to_string(),
        _ => selected_url.unwrap_or_default().to_string(),
    };
    let enabled =
        !url.is_empty() && !s.modal_field_2.text.trim().is_empty() && s.progress.is_none();

    dialog_card(t, "dialog-clone", "Clone a repository", 540.0)
        .child(body)
        .child(
            dialog_footer(t)
                .child(cancel_button(t))
                .child(theme::primary_button(
                    t,
                    "clone-confirm",
                    "Clone",
                    enabled,
                    move |s: &mut AppState, _| {
                        if s.progress.is_some() {
                            return;
                        }
                        let mut destination = super::expand_tilde(s.modal_field_2.text.trim());
                        let clone_base = s
                            .store
                            .prefs
                            .clone_base_dir
                            .to_str()
                            .map(super::expand_tilde);
                        let clone_base = clone_base
                            .as_deref()
                            .unwrap_or(&s.store.prefs.clone_base_dir);
                        if same_dir(&destination, clone_base) {
                            let repo_name = repo_name_from_url(&url);
                            #[cfg(not(target_arch = "wasm32"))]
                            {
                                destination = crate::git::remote_ops::resolve_clone_destination(
                                    &destination,
                                    &repo_name,
                                );
                            }
                            #[cfg(target_arch = "wasm32")]
                            {
                                destination = destination.join(repo_name);
                            }
                        }
                        let is_origin_url = clone_url_host(&url)
                            .is_some_and(crate::git::git_exec::is_origin_host)
                            || is_cursor_codebase_url(&url);
                        let enterprise_host = clone_url_host(&url).filter(|host| {
                            !host.eq_ignore_ascii_case("github.com")
                                && !host.eq_ignore_ascii_case("www.github.com")
                        });
                        let matched_account_id = (tab != CloneTab::Url)
                            .then(|| {
                                s.remote_repos
                                    .iter()
                                    .find(|r| {
                                        let tab_match = match tab {
                                            CloneTab::GitHubCom => {
                                                !r.is_enterprise && r.forge == ForgeKind::GitHub
                                            }
                                            CloneTab::Origin => r.forge == ForgeKind::Origin,
                                            CloneTab::Enterprise => {
                                                r.is_enterprise && r.forge == ForgeKind::GitHub
                                            }
                                            CloneTab::Url => false,
                                        };
                                        tab_match && r.clone_url == url && !r.account_id.is_empty()
                                    })
                                    .map(|r| r.account_id.as_str())
                            })
                            .flatten();
                        let token = matched_account_id
                            .and_then(|id| s.store.accounts.iter().find(|a| a.id == id))
                            .or_else(|| {
                                if is_origin_url {
                                    if is_cursor_codebase_url(&url) {
                                        s.account_for_origin("origin.cursor.com")
                                    } else {
                                        clone_url_host(&url).and_then(|h| s.account_for_origin(h))
                                    }
                                } else {
                                    s.account_for_host(enterprise_host)
                                }
                            })
                            .and_then(|a| {
                                if a.token.is_empty() {
                                    return None;
                                }
                                if a.is_origin() && !a.token.starts_with("oit_") {
                                    return None;
                                }
                                Some(a.token.clone())
                            });
                        s.send_bg(BgCommand::CloneRepo {
                            url: url.clone(),
                            destination,
                            token,
                        });
                        s.dialog = Dialog::None;
                    },
                )),
        )
}

pub(super) fn create_repository(
    s: &AppState,
    t: &GitTheme,
    init_readme: bool,
    gitignore_idx: usize,
    license_idx: usize,
) -> El {
    let gitignores = remote_ops::gitignore_templates();
    let licenses = remote_ops::license_templates();

    let gitignore_select = move |s: &mut AppState, idx: usize| {
        if let Dialog::CreateRepository {
            init_readme,
            license_idx,
            ..
        } = s.dialog.clone()
        {
            s.dialog = Dialog::CreateRepository {
                init_readme,
                gitignore_idx: idx,
                license_idx,
            };
        }
    };
    let license_select = move |s: &mut AppState, idx: usize| {
        if let Dialog::CreateRepository {
            init_readme,
            gitignore_idx,
            ..
        } = s.dialog.clone()
        {
            s.dialog = Dialog::CreateRepository {
                init_readme,
                gitignore_idx,
                license_idx: idx,
            };
        }
    };
    let readme_toggle = move |s: &mut AppState| {
        if let Dialog::CreateRepository {
            init_readme,
            gitignore_idx,
            license_idx,
        } = s.dialog.clone()
        {
            s.dialog = Dialog::CreateRepository {
                init_readme: !init_readme,
                gitignore_idx,
                license_idx,
            };
        }
    };

    let name = s.modal_field_1.text.trim().to_string();
    let invalid_name = !name.is_empty() && !is_valid_repo_name(&name);
    let base = s.modal_field_3.text.trim().to_string();
    let enabled = !name.is_empty() && !invalid_name && !base.is_empty();
    let gitignore = if gitignore_idx > 0 {
        gitignores.get(gitignore_idx).map(|s| s.to_string())
    } else {
        None
    };
    let license = if license_idx > 0 {
        licenses.get(license_idx).map(|s| s.to_string())
    } else {
        None
    };

    let mut body = dialog_body()
        .child(dialog_subtitle(
            t,
            "Create a new repository on your local machine.",
        ))
        .child(form_field(
            t,
            "Name",
            theme::input_box(
                t,
                "create-name",
                &s.modal_field_1,
                "repository-name",
                |s: &mut AppState| &mut s.modal_field_1,
            ),
        ));
    if invalid_name {
        body = body.child(
            text(INVALID_REPO_NAME_MSG)
                .font(FONT_SM)
                .color(t.danger)
                .wrap(),
        );
    }
    let body = body
        .child(form_field(
            t,
            "Description",
            theme::input_box(
                t,
                "create-desc",
                &s.modal_field_2,
                "Description (optional)",
                |s: &mut AppState| &mut s.modal_field_2,
            ),
        ))
        .child(path_field(
            t,
            "Local path",
            "create-path",
            &s.modal_field_3,
            s.store.prefs.clone_base_dir.to_string_lossy(),
            s.store.prefs.clone_base_dir.clone(),
            |s: &mut AppState| &mut s.modal_field_3,
        ))
        .child(checkbox_row(
            t,
            "create-readme",
            "Initialize this repository with a README",
            init_readme,
            readme_toggle,
        ))
        .child(
            row()
                .w_full()
                .gap(12.0)
                .child(
                    col()
                        .grow(1.0)
                        .min_w(0.0)
                        .gap(5.0)
                        .child(
                            text("Git ignore")
                                .font(theme::FONT_UI_SEMIBOLD)
                                .color(t.text),
                        )
                        .child(template_list(
                            t,
                            "create-gitignore",
                            gitignores,
                            gitignore_idx,
                            gitignore_select,
                        )),
                )
                .child(
                    col()
                        .grow(1.0)
                        .min_w(0.0)
                        .gap(5.0)
                        .child(text("License").font(theme::FONT_UI_SEMIBOLD).color(t.text))
                        .child(template_list(
                            t,
                            "create-license",
                            licenses,
                            license_idx,
                            license_select,
                        )),
                ),
        );

    dialog_card(t, "dialog-create-repo", "Create a new repository", 540.0)
        .child(body)
        .child(
            dialog_footer(t)
                .child(cancel_button(t))
                .child(theme::primary_button(
                    t,
                    "create-confirm",
                    "Create Repository",
                    enabled,
                    move |s: &mut AppState, _| {
                        let name = s.modal_field_1.text.trim().to_string();
                        if name.is_empty() || !is_valid_repo_name(&name) {
                            return;
                        }
                        let path = super::expand_tilde(s.modal_field_3.text.trim()).join(&name);
                        let opts = InitRepoOptions {
                            path,
                            name,
                            description: s.modal_field_2.text.trim().to_string(),
                            init_readme,
                            gitignore_template: gitignore.clone(),
                            license_template: license.clone(),
                            default_branch: s.store.prefs.default_branch_name.clone(),
                        };
                        s.send_bg(BgCommand::InitRepo { opts });
                        s.dialog = Dialog::None;
                    },
                )),
        )
}

pub(super) fn add_local_repository(s: &AppState, t: &GitTheme) -> El {
    let path = s.modal_field_1.text.trim().to_string();
    let submit = |s: &mut AppState| {
        let trimmed = s.modal_field_1.text.trim();
        if trimmed.is_empty() {
            return;
        }
        let path = super::expand_tilde(trimmed);
        s.send_bg(BgCommand::AddLocalRepo { path });
        s.dialog = Dialog::None;
    };
    let body = dialog_body()
        .child(dialog_subtitle(
            t,
            "Add a Git repository from your local file system.",
        ))
        .child(path_field_submit(
            t,
            "Local path",
            "add-local-path",
            &s.modal_field_1,
            "/path/to/repository",
            s.store.prefs.clone_base_dir.clone(),
            |s: &mut AppState| &mut s.modal_field_1,
            submit,
        ))
        .child(hint_text(
            t,
            "Enter the path to a repository that already exists on your machine.",
        ));
    dialog_card(t, "dialog-add-local", "Add existing repository", 500.0)
        .child(body)
        .child(
            dialog_footer(t)
                .child(cancel_button(t))
                .child(theme::primary_button(
                    t,
                    "add-local-confirm",
                    "Add Repository",
                    !path.is_empty(),
                    move |s: &mut AppState, _| submit(s),
                )),
        )
}

pub(super) fn publish_repository(
    s: &AppState,
    t: &GitTheme,
    private: bool,
    account_idx: usize,
) -> El {
    let selected_repo = s.selected_repo();
    let repo_name = selected_repo.map(|r| r.name.clone()).unwrap_or_default();
    let repo_present = selected_repo.is_some_and(|r| !r.missing);
    let has_existing_remote = selected_repo.is_some_and(|r| r.remote_url.is_some());
    let accounts = &s.store.accounts;
    let clamped_idx = if accounts.is_empty() {
        0
    } else {
        account_idx.min(accounts.len() - 1)
    };
    let selected_account = accounts.get(clamped_idx);
    let selected_account_id = selected_account.map(|a| a.id.clone());
    let selected_is_origin = selected_account.is_some_and(|a| a.is_origin());
    let target_forge = selected_account
        .map(|a| a.forge.display_name())
        .unwrap_or("GitHub");
    let can_publish = !accounts.is_empty();
    let name = if s.modal_field_1.text.trim().is_empty() {
        repo_name.clone()
    } else {
        s.modal_field_1.text.trim().to_string()
    };
    let invalid_name = !name.is_empty() && !is_valid_repo_name(&name);
    let org_text = s.modal_field_3.text.trim();
    let invalid_org = !org_text.is_empty() && !is_valid_org_name(org_text);
    let publish_enabled = can_publish
        && repo_present
        && s.progress.is_none()
        && !name.is_empty()
        && !invalid_name
        && !invalid_org;
    let fallback_name = repo_name.clone();
    let private_toggle = move |s: &mut AppState| {
        if let Dialog::PublishRepository {
            private,
            account_idx,
        } = s.dialog.clone()
        {
            s.dialog = Dialog::PublishRepository {
                private: !private,
                account_idx,
            };
        }
    };

    let mut body = dialog_body().child(dialog_subtitle(
        t,
        format!("Publish this repository to {target_forge}.").as_str(),
    ));

    if accounts.len() > 1 {
        let mut pills = row().w_full().gap(6.0).center_y().flex_wrap();
        for (idx, account) in accounts.iter().enumerate() {
            let selected = idx == clamped_idx;
            let pill_label = format!("@{} ({})", account.login, account.provider_label());
            let acct_icon = if account.is_origin() {
                &icons::ORIGIN
            } else if account.is_enterprise {
                &icons::SERVER
            } else {
                &icons::GLOBE
            };
            pills = pills.child(
                row()
                    .key(format!("publish-account-{idx}"))
                    .h(26.0)
                    .px(10.0)
                    .gap(5.0)
                    .center_y()
                    .radius(RADIUS_SM)
                    .fill(if selected {
                        t.box_selected_bg
                    } else {
                        t.box_alt_bg
                    })
                    .border(1.0, if selected { t.accent } else { t.border })
                    .hover_fill(if selected {
                        t.box_selected_bg
                    } else {
                        t.box_hover_bg
                    })
                    .hover_motion(HOVER_IN, HOVER_OUT)
                    .cursor(Cursor::Pointer)
                    .on_press(move |s: &mut AppState| {
                        s.dialog = Dialog::PublishRepository {
                            private,
                            account_idx: idx,
                        };
                    })
                    .child(icon(acct_icon, 12.0).color(if selected {
                        t.accent
                    } else {
                        t.text_secondary
                    }))
                    .child(
                        text(pill_label)
                            .font(if selected {
                                FONT_UI_SEMIBOLD
                            } else {
                                FONT_UI_MEDIUM
                            })
                            .color(t.text)
                            .truncate(),
                    ),
            );
        }
        body = body.child(form_field(t, "Account", pills));
    } else if let Some(account) = accounts.first() {
        let label = format!(
            "Publishing as @{} ({})",
            account.login,
            account.provider_label()
        );
        body = body.child(hint_text(t, label));
    }

    body = body.child(form_field(
        t,
        "Name",
        theme::input_box(
            t,
            "publish-name",
            &s.modal_field_1,
            repo_name,
            |s: &mut AppState| &mut s.modal_field_1,
        ),
    ));
    if invalid_name {
        body = body.child(
            text(INVALID_REPO_NAME_MSG)
                .font(FONT_SM)
                .color(t.danger)
                .wrap(),
        );
    }
    if !selected_is_origin {
        body = body.child(form_field(
            t,
            "Description",
            theme::input_box(
                t,
                "publish-desc",
                &s.modal_field_2,
                "Description (optional)",
                |s: &mut AppState| &mut s.modal_field_2,
            ),
        ));
    }
    let org_label = if selected_is_origin {
        "Namespace"
    } else {
        "Organization"
    };
    let org_placeholder = if selected_is_origin {
        "Personal namespace (optional org)"
    } else {
        "Personal account (optional org)"
    };
    let private_label = if selected_is_origin {
        "Private (only invited members; unchecked = internal to namespace)"
    } else {
        "Keep this code private"
    };
    body = body.child(form_field(
        t,
        org_label,
        theme::input_box(
            t,
            "publish-org",
            &s.modal_field_3,
            org_placeholder,
            |s: &mut AppState| &mut s.modal_field_3,
        ),
    ));
    if invalid_org {
        body = body.child(
            text(format!(
                "{org_label} cannot contain '/', '\\', '..', '?', '#', whitespace, or control characters."
            ))
            .font(FONT_SM)
            .color(t.danger)
            .wrap(),
        );
    }
    body = body.child(checkbox_row(
        t,
        "publish-private",
        private_label,
        private,
        private_toggle,
    ));
    if has_existing_remote {
        body = body.child(
            text("This repository already has a configured remote URL.")
                .font(FONT_SM)
                .color(t.warning)
                .wrap(),
        );
    }
    if !can_publish {
        body = body.child(hint_text(
            t,
            "Sign in to GitHub or Origin to publish this repository.",
        ));
    }

    dialog_card(t, "dialog-publish", "Publish repository", 500.0)
        .child(body)
        .child(
            dialog_footer(t)
                .child(cancel_button(t))
                .child(theme::primary_button(
                    t,
                    "publish-confirm",
                    "Publish Repository",
                    publish_enabled,
                    move |s: &mut AppState, _| {
                        if s.progress.is_some() || s.selected_repo().is_none_or(|r| r.missing) {
                            return;
                        }
                        let Some(account_id) = selected_account_id.as_deref() else {
                            return;
                        };
                        let Some(account) = s
                            .store
                            .accounts
                            .iter()
                            .find(|a| a.id == account_id)
                            .cloned()
                        else {
                            return;
                        };
                        let Some(repo_path) = s.active_repo_path() else {
                            return;
                        };
                        let typed = s.modal_field_1.text.trim().to_string();
                        let name = if typed.is_empty() {
                            fallback_name.clone()
                        } else {
                            typed
                        };
                        if name.is_empty() || !is_valid_repo_name(&name) {
                            return;
                        }
                        let org = s.modal_field_3.text.trim();
                        if !org.is_empty() && !is_valid_org_name(org) {
                            return;
                        }
                        let opts = PublishRepoOptions {
                            name,
                            description: s.modal_field_2.text.trim().to_string(),
                            private,
                            org: (!org.is_empty()).then(|| org.to_string()),
                        };
                        s.send_bg(BgCommand::PublishRepo {
                            account,
                            repo_path,
                            opts,
                        });
                        s.dialog = Dialog::None;
                    },
                )),
        )
}

pub(super) fn confirm_remove_repo(t: &GitTheme, repo_id: &RepoId, name: &str) -> El {
    let subtitle = format!("Remove the repository {name} from Graft?");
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
        .child(hint_text(
            t,
            "The repository's files stay on your disk, and you can add it again at any time.",
        ));
    let id = repo_id.clone();

    dialog_card(t, "dialog-remove-repo", "Remove repository", 480.0)
        .child(body)
        .child(
            dialog_footer(t)
                .child(cancel_button(t))
                .child(theme::danger_button(
                    t,
                    "remove-repo-confirm",
                    "Remove Repository",
                    true,
                    move |s: &mut AppState, _| {
                        s.store.repositories.retain(|r| r.id != id);
                        if s.store.selected_repo_id.as_ref() == Some(&id) {
                            s.store.selected_repo_id =
                                s.store.repositories.first().map(|r| r.id.clone());
                            s.active_worktree_path = None;
                            s.reset_repo_scoped_state();
                        }
                        s.save_prefs();
                        s.request_refresh();
                        s.dialog = Dialog::None;
                    },
                )),
        )
}

pub(super) fn repo_alias(s: &AppState, t: &GitTheme, repo_id: &RepoId) -> El {
    let current = s
        .store
        .repositories
        .iter()
        .find(|r| &r.id == repo_id)
        .map(|r| r.display_name().to_string())
        .unwrap_or_default();
    let id = repo_id.clone();
    let submit_id = id.clone();
    let body = dialog_body()
        .child(dialog_subtitle(
            t,
            "Change how this repository is named in the repository list.",
        ))
        .child(form_field(
            t,
            "Alias",
            theme::submit_input(
                t,
                "repo-alias",
                &s.modal_field_1,
                current,
                |s: &mut AppState| &mut s.modal_field_1,
                move |s: &mut AppState| {
                    let alias = s.modal_field_1.text.trim().to_string();
                    if let Some(repo) = s.store.repositories.iter_mut().find(|r| r.id == submit_id)
                    {
                        repo.alias = if alias.is_empty() { None } else { Some(alias) };
                    }
                    s.save_prefs();
                    s.dialog = Dialog::None;
                },
            ),
        ));

    dialog_card(t, "dialog-repo-alias", "Repository alias", 500.0)
        .child(body)
        .child(
            dialog_footer(t)
                .child(cancel_button(t))
                .child(theme::primary_button(
                    t,
                    "repo-alias-confirm",
                    "Save Alias",
                    true,
                    move |s: &mut AppState, _| {
                        let alias = s.modal_field_1.text.trim().to_string();
                        if let Some(repo) = s.store.repositories.iter_mut().find(|r| r.id == id) {
                            repo.alias = if alias.is_empty() { None } else { Some(alias) };
                        }
                        s.save_prefs();
                        s.dialog = Dialog::None;
                    },
                )),
        )
}
