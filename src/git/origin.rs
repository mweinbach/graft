//! Cursor Origin forge client backed by the official `origin` CLI.

use std::io::{Read, Write};
#[cfg(windows)]
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, ExitStatus, Stdio};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use jiff::Timestamp;
use serde::{Deserialize, Deserializer, Serialize};

use crate::git::git_exec;
use crate::git::github::rollup_status;
use crate::git::github_links::{encode_path_segment, origin_web_pull_url, origin_web_repo_url};
use crate::git::model::{
    AutocompleteItem, CheckRun, CheckStatus, CreatePrOptions, ForgeKind, GitAccount, GitError,
    PublishRepoOptions, PullRequest, RemoteRepoInfo, Result,
};

pub const DEFAULT_ORIGIN_HOST: &str = "origin.cursor.com";
pub const DEFAULT_ORIGIN_ENDPOINT: &str = "https://origin.cursor.com";

const POLL_INTERVAL: Duration = Duration::from_millis(5);
const AUTH_STATUS_ARGS: &[&str] = &[
    "auth",
    "status",
    "--json",
    "authenticated,authMethod,endpoint,tokenValid,account,team,organization",
];
const STACK_ALLOWED_SUBCMDS: &[&str] = &[
    "restack", "push", "sync", "get", "up", "down", "top", "bottom",
];
const MISSING_CLI_MSG: &str = "Origin CLI not found. Install it from https://downloads.cursor.com/origin/install.sh and run `origin auth login`.";

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Clone, Debug)]
struct OriginOutput {
    stdout: String,
    stderr: String,
    exit_code: i32,
}

/// Locate the `origin` CLI binary on `PATH` or at standard install locations.
pub fn find_origin_binary() -> Option<PathBuf> {
    let bin_name = if cfg!(windows) {
        "origin.exe"
    } else {
        "origin"
    };
    if let Some(paths) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&paths) {
            let candidate = dir.join(bin_name);
            if is_executable_file(&candidate) {
                return Some(candidate);
            }
        }
    }

    #[cfg(unix)]
    {
        if let Some(home) = dirs::home_dir() {
            let local_bin = home.join(".local/bin/origin");
            if is_executable_file(&local_bin) {
                return Some(local_bin);
            }
        }
        for fixed in ["/opt/homebrew/bin/origin", "/usr/local/bin/origin"] {
            let path = PathBuf::from(fixed);
            if is_executable_file(&path) {
                return Some(path);
            }
        }
    }

    #[cfg(windows)]
    {
        if let Some(local_app_data) = std::env::var_os("LOCALAPPDATA") {
            let path = PathBuf::from(local_app_data)
                .join("cursor")
                .join("bin")
                .join("origin.exe");
            if path.is_file() {
                return Some(path);
            }
        }
    }

    None
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// Return `true` when `endpoint` points at Origin (`origin*.cursor.com`, `api2.cursor.sh`,
/// or `api.cursor.com` with `/v1/origin`).
pub fn is_origin_endpoint(endpoint: &str) -> bool {
    let trimmed = endpoint.trim();
    if trimmed.is_empty() {
        return false;
    }
    let Some((host, path)) = split_endpoint(trimmed) else {
        return false;
    };
    if git_exec::is_origin_host(host) || host.eq_ignore_ascii_case("api2.cursor.sh") {
        return true;
    }
    host.eq_ignore_ascii_case("api.cursor.com") && path.to_ascii_lowercase().contains("/v1/origin")
}

/// Extract the Origin forge hostname from an API endpoint, defaulting to `origin.cursor.com`.
pub fn origin_host_from_endpoint(endpoint: &str) -> String {
    let Some((host, _)) = split_endpoint(endpoint.trim()) else {
        return DEFAULT_ORIGIN_HOST.to_string();
    };
    if host.eq_ignore_ascii_case("api.cursor.com") || host.eq_ignore_ascii_case("api2.cursor.sh") {
        return DEFAULT_ORIGIN_HOST.to_string();
    }
    host.to_ascii_lowercase()
}

fn split_endpoint(endpoint: &str) -> Option<(&str, &str)> {
    let rest = if endpoint
        .get(..8)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("https://"))
    {
        &endpoint[8..]
    } else if endpoint
        .get(..7)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("http://"))
    {
        &endpoint[7..]
    } else {
        endpoint
    };
    let (authority, path) = match rest.find(['/', '?', '#']) {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, ""),
    };
    let host_port = authority.rsplit('@').next().unwrap_or(authority);
    let host = host_port.split(':').next().unwrap_or(host_port);
    (!host.is_empty()).then_some((host, path))
}

fn normalize_origin_endpoint(endpoint: &str) -> String {
    let trimmed = endpoint.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return DEFAULT_ORIGIN_ENDPOINT.to_string();
    }
    if trimmed
        .get(..8)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("https://"))
    {
        format!("https://{}", &trimmed[8..])
    } else if trimmed
        .get(..7)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("http://"))
    {
        format!("http://{}", &trimmed[7..])
    } else {
        format!("https://{trimmed}")
    }
}

/// Discover an already-authenticated Origin account from the local `origin` CLI login.
pub fn discover_origin_cli_account() -> Option<GitAccount> {
    let output = run_origin(None, None, AUTH_STATUS_ARGS, None, Duration::from_secs(5)).ok()?;
    if output.exit_code != 0 {
        return None;
    }
    let status: AuthStatusResponse = serde_json::from_str(&output.stdout).ok()?;
    if !status.authenticated || !status.token_valid {
        return None;
    }
    let endpoint = status
        .endpoint
        .as_deref()
        .map(normalize_origin_endpoint)
        .filter(|ep| is_origin_endpoint(ep))
        .unwrap_or_else(|| DEFAULT_ORIGIN_ENDPOINT.to_string());
    let namespace = default_namespace_slug(None);
    Some(account_from_status(
        status,
        endpoint,
        String::new(),
        namespace,
    ))
}

/// Validate an Origin token (`oit_...` installation token or personal `CURSOR_API_KEY`)
/// against `endpoint` via `origin auth status`.
pub fn authenticate_token(endpoint: &str, token: &str) -> Result<GitAccount> {
    let endpoint = normalize_origin_endpoint(endpoint);
    let token = token.trim().to_string();
    let probe = GitAccount {
        id: "origin:probe".to_string(),
        login: String::new(),
        name: String::new(),
        email: String::new(),
        endpoint: endpoint.clone(),
        avatar_url: None,
        token: token.clone(),
        is_enterprise: false,
        forge: ForgeKind::Origin,
    };
    let output = run_origin(
        Some(&probe),
        None,
        AUTH_STATUS_ARGS,
        None,
        Duration::from_secs(15),
    )?;
    if output.exit_code != 0 {
        return Err(cli_error("auth status", &output));
    }
    let status: AuthStatusResponse = serde_json::from_str(&output.stdout)?;
    if !status.authenticated || !status.token_valid {
        return Err(origin_error(
            401,
            "Origin authentication failed or token is invalid",
        ));
    }
    let namespace = default_namespace_slug(Some(&probe));
    Ok(account_from_status(status, endpoint, token, namespace))
}

/// Run `origin auth login` (optionally scoped to `hostname`) and return the discovered account.
pub fn login_browser(hostname: Option<&str>) -> Result<GitAccount> {
    let mut args = vec!["auth", "login"];
    let validated_host = match hostname.map(str::trim).filter(|h| !h.is_empty()) {
        Some(raw) => {
            if !git_exec::is_origin_host(raw)
                && !raw.eq_ignore_ascii_case("localhost")
                && raw != "127.0.0.1"
            {
                return Err(GitError::InvalidInput(format!(
                    "invalid Origin hostname: {raw}"
                )));
            }
            Some(raw)
        }
        None => None,
    };
    if let Some(host) = validated_host {
        args.push("--hostname");
        args.push(host);
    }

    let output = run_origin(None, None, &args, None, Duration::from_secs(180))?;
    if output.exit_code != 0 {
        return Err(cli_error("auth login", &output));
    }

    if let Some(host) = validated_host
        && git_exec::is_origin_host(host)
        && !host.eq_ignore_ascii_case(DEFAULT_ORIGIN_HOST)
    {
        return authenticate_token(&format!("https://{host}"), "");
    }

    discover_origin_cli_account().ok_or_else(|| {
        origin_error(
            401,
            "Origin login completed, but no authenticated session was reported by `origin auth status`",
        )
    })
}

/// List Origin repositories visible to `account` for the Clone dialog.
pub fn list_user_repos(account: &GitAccount) -> Result<Vec<RemoteRepoInfo>> {
    let output = run_origin(
        Some(account),
        None,
        &[
            "repo",
            "list",
            "--json",
            "org,name,defaultBranch,mirrorStatus,visibility,cloneUrl,updatedAt",
        ],
        None,
        Duration::from_secs(30),
    )?;
    if output.exit_code != 0 {
        return Err(cli_error("repo list", &output));
    }
    let repos: Vec<OriginRepoListItem> = serde_json::from_str(&output.stdout)?;
    let host = origin_host_from_endpoint(&account.endpoint);
    Ok(repos
        .into_iter()
        .map(|repo| {
            let clone_url = if repo.clone_url.trim().is_empty() {
                format!("https://{host}/{}/{}.git", repo.org, repo.name)
            } else {
                repo.clone_url
            };
            let mirror = repo.mirror_status.trim();
            RemoteRepoInfo {
                full_name: format!("{}/{}", repo.org, repo.name),
                owner: repo.org.clone(),
                name: repo.name.clone(),
                description: None,
                clone_url,
                ssh_url: format!("git@{host}:{}/{}.git", repo.org, repo.name),
                html_url: origin_web_repo_url(&repo.org, &repo.name),
                is_private: repo.visibility == "private",
                is_fork: false,
                default_branch: repo.default_branch,
                updated_at: repo.updated_at,
                is_enterprise: false,
                account_id: account.id.clone(),
                forge: ForgeKind::Origin,
                mirror_status: (!mirror.is_empty()).then(|| mirror.to_string()),
            }
        })
        .collect())
}

/// Fetch mirror status (`"inbound"`, `"outbound"`, or `None`) for an Origin repository.
pub fn get_repo_mirror_status(
    account: &GitAccount,
    owner: &str,
    repo: &str,
) -> Result<Option<String>> {
    let owner_seg = encode_path_segment(owner)?;
    let repo_seg = encode_path_segment(repo)?;
    let path = format!("/repos/{owner_seg}/{repo_seg}");
    let output = run_origin(
        Some(account),
        None,
        &["api", &path],
        None,
        Duration::from_secs(15),
    )?;
    if output.exit_code != 0 {
        return Err(cli_error(&format!("api {path}"), &output));
    }
    let meta: OriginRepoMeta = serde_json::from_str(&output.stdout)?;
    Ok(meta
        .mirror
        .and_then(|m| m.status)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty()))
}

/// Create a new repository on Origin and push the current local branch.
pub fn publish_repository(
    account: &GitAccount,
    repo_path: &Path,
    opts: &PublishRepoOptions,
) -> Result<String> {
    let branch = git_exec::run_git(
        repo_path,
        &["symbolic-ref", "--short", "HEAD"],
        git_exec::DEFAULT_TIMEOUT,
    )?
    .stdout_str()
    .trim()
    .to_string();
    if branch.is_empty() {
        return Err(GitError::InvalidInput(
            "cannot publish repository without a checked-out branch".to_string(),
        ));
    }

    let owner = opts
        .org
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| first_writable_namespace(Some(account)))
        .or_else(|| {
            let login = account.login.trim();
            (!login.is_empty()).then(|| login.to_string())
        })
        .ok_or_else(|| {
            GitError::InvalidInput(
                "could not determine an Origin namespace for publishing".to_string(),
            )
        })?;

    let payload = CreateOriginRepoRequest {
        name: &opts.name,
        default_branch: &branch,
        visibility: if opts.private { "private" } else { "internal" },
    };
    let payload_bytes = serde_json::to_vec(&payload)?;
    let owner_seg = encode_path_segment(&owner)?;
    let api_path = format!("/repos/{owner_seg}");
    let output = run_origin(
        Some(account),
        Some(repo_path),
        &["api", "-X", "POST", &api_path, "--input", "-"],
        Some(&payload_bytes),
        Duration::from_secs(30),
    )?;
    if output.exit_code != 0 {
        return Err(cli_error(&format!("api POST {api_path}"), &output));
    }
    let created: CreatedOriginRepoResponse = serde_json::from_str(&output.stdout)?;
    let host = origin_host_from_endpoint(&account.endpoint);
    let clone_url = created
        .clone_url
        .filter(|u| !u.trim().is_empty())
        .unwrap_or_else(|| format!("https://{host}/{owner}/{}.git", opts.name));
    let web_url = created
        .web_url
        .filter(|u| !u.trim().is_empty())
        .unwrap_or_else(|| origin_web_repo_url(&owner, &opts.name));

    if let Err(err) = crate::git::remote_ops::set_origin_url(repo_path, &clone_url) {
        return Err(origin_error(
            0,
            format!("repository was created at {web_url} but setting origin remote failed: {err}"),
        ));
    }

    // Only installation access tokens (`oit_...`) work as HTTP Basic passwords for Origin git.
    // Stored CLI logins and personal `CURSOR_API_KEY`s must rely on `origin credential-helper`.
    let token = account
        .token
        .starts_with("oit_")
        .then_some(account.token.as_str());
    if let Err(err) =
        crate::git::remote_ops::push_with_token(repo_path, "origin", &branch, true, false, token)
    {
        return Err(origin_error(
            0,
            format!("repository was created at {web_url} but initial push failed: {err}"),
        ));
    }

    Ok(web_url)
}

/// List open pull requests on Origin for `owner/repo`, eagerly loading check runs for the first 5.
pub fn list_pull_requests(
    account: &GitAccount,
    owner: &str,
    repo: &str,
) -> Result<Vec<PullRequest>> {
    let owner_seg = encode_path_segment(owner)?;
    let repo_seg = encode_path_segment(repo)?;
    let path = format!(
        "/repos/{owner_seg}/{repo_seg}/pulls?state=open&pageSize=50&sortBy=updated&direction=desc"
    );
    let output = run_origin(
        Some(account),
        None,
        &["api", &path],
        None,
        Duration::from_secs(30),
    )?;
    if output.exit_code != 0 {
        return Err(cli_error(&format!("api {path}"), &output));
    }
    let mut pulls = parse_pulls_json(owner, repo, &output.stdout)?;
    for pull in pulls.iter_mut().take(5) {
        if !pull.head_sha.is_empty()
            && let Ok(checks) = list_check_runs(account, owner, repo, &pull.head_sha)
        {
            pull.ci_status = rollup_status(&checks);
            pull.checks = checks;
        }
    }
    Ok(pulls)
}

/// Create a pull request on Origin, optionally stacked onto `opts.stack_on`.
pub fn create_pull_request(
    account: &GitAccount,
    owner: &str,
    repo: &str,
    opts: &CreatePrOptions,
) -> Result<PullRequest> {
    let payload = CreateOriginPrRequest {
        title: &opts.title,
        body: &opts.body,
        head: &opts.head,
        base: &opts.base,
        draft: opts.draft,
        parent_pull_request: opts.stack_on.map(|num| ParentPrRef {
            number: num.to_string(),
        }),
    };
    let payload_bytes = serde_json::to_vec(&payload)?;
    let owner_seg = encode_path_segment(owner)?;
    let repo_seg = encode_path_segment(repo)?;
    let path = format!("/repos/{owner_seg}/{repo_seg}/pulls");
    let output = run_origin(
        Some(account),
        None,
        &["api", "-X", "POST", &path, "--input", "-"],
        Some(&payload_bytes),
        Duration::from_secs(30),
    )?;
    if output.exit_code != 0 {
        return Err(cli_error(&format!("api POST {path}"), &output));
    }
    let created: OriginPullRequest = serde_json::from_str(&output.stdout)?;
    Ok(to_pull_request(owner, repo, created))
}

/// Fetch check runs for a commit SHA on Origin.
pub fn list_check_runs(
    account: &GitAccount,
    owner: &str,
    repo: &str,
    commit_sha: &str,
) -> Result<Vec<CheckRun>> {
    let owner_seg = encode_path_segment(owner)?;
    let repo_seg = encode_path_segment(repo)?;
    let sha_seg = encode_path_segment(commit_sha)?;
    let path = format!("/repos/{owner_seg}/{repo_seg}/commits/{sha_seg}/check-runs?pageSize=50");
    let output = run_origin(
        Some(account),
        None,
        &["api", &path],
        None,
        Duration::from_secs(15),
    )?;
    if output.exit_code != 0 {
        return Err(cli_error(&format!("api {path}"), &output));
    }
    parse_check_runs_json(&output.stdout)
}

/// Re-request an individual Origin check run by its string identifier.
pub fn rerequest_check_run(
    account: &GitAccount,
    owner: &str,
    repo: &str,
    check_run_id: &str,
) -> Result<()> {
    let owner_seg = encode_path_segment(owner)?;
    let repo_seg = encode_path_segment(repo)?;
    let check_run_seg = encode_path_segment(check_run_id)?;
    let path = format!("/repos/{owner_seg}/{repo_seg}/check-runs/{check_run_seg}/rerequest");
    let output = run_origin(
        Some(account),
        None,
        &["api", "-X", "POST", &path],
        None,
        Duration::from_secs(15),
    )?;
    if output.exit_code != 0 {
        return Err(cli_error(&format!("api POST {path}"), &output));
    }
    Ok(())
}

/// Best-effort reviewer autocomplete items (`@`) for Origin repos.
pub fn fetch_autocomplete_items(
    account: &GitAccount,
    owner: &str,
    repo: &str,
) -> Result<Vec<AutocompleteItem>> {
    let repo_slug = format!("{owner}/{repo}");
    let output = run_origin(
        Some(account),
        None,
        &[
            "pr",
            "reviewer",
            "search",
            "",
            "-R",
            &repo_slug,
            "--json",
            "kind,name,handle,id",
        ],
        None,
        Duration::from_secs(15),
    )?;
    if output.exit_code != 0 {
        return Ok(Vec::new());
    }
    let reviewers: Vec<OriginReviewer> = match serde_json::from_str(&output.stdout) {
        Ok(items) => items,
        Err(_) => return Ok(Vec::new()),
    };
    let items = reviewers
        .into_iter()
        .filter_map(|reviewer| {
            let handle = reviewer.handle.unwrap_or_default();
            let name = reviewer.name.unwrap_or_default();
            let handle = handle.trim();
            let name = name.trim();
            let insert = if !handle.is_empty() {
                handle.to_string()
            } else if !name.is_empty() {
                name.to_string()
            } else {
                return None;
            };
            let label = if !name.is_empty() {
                name.to_string()
            } else {
                insert.clone()
            };
            let subtitle = if !handle.is_empty() && handle != label {
                format!("@{handle}")
            } else {
                reviewer.kind.unwrap_or_default()
            };
            Some(AutocompleteItem {
                key: format!("@{insert}"),
                label,
                subtitle,
                insert_text: format!("@{insert}"),
                is_issue: false,
            })
        })
        .collect();
    Ok(items)
}

/// Run `origin repo doctor` inside `repo_path`.
pub fn run_repo_doctor(account: Option<&GitAccount>, repo_path: &Path) -> Result<String> {
    run_repo_command(
        account,
        repo_path,
        &["repo", "doctor"],
        Duration::from_secs(30),
    )
}

/// Run `origin repo mirror sync` inside `repo_path`.
pub fn sync_mirror(account: Option<&GitAccount>, repo_path: &Path) -> Result<String> {
    run_repo_command(
        account,
        repo_path,
        &["repo", "mirror", "sync"],
        Duration::from_secs(60),
    )
}

/// Run `origin push local` inside `repo_path`.
pub fn push_local(account: Option<&GitAccount>, repo_path: &Path) -> Result<String> {
    run_repo_command(
        account,
        repo_path,
        &["push", "local"],
        Duration::from_secs(60),
    )
}

/// Run an allowlisted `origin stack <subcmd>` command inside `repo_path`.
pub fn stack_action(
    account: Option<&GitAccount>,
    repo_path: &Path,
    subcmd: &str,
) -> Result<String> {
    if !STACK_ALLOWED_SUBCMDS.contains(&subcmd) {
        return Err(GitError::InvalidInput(format!(
            "unsupported origin stack subcommand: {subcmd}"
        )));
    }
    run_repo_command(
        account,
        repo_path,
        &["stack", subcmd],
        Duration::from_secs(120),
    )
}

fn run_repo_command(
    account: Option<&GitAccount>,
    repo_path: &Path,
    args: &[&str],
    timeout: Duration,
) -> Result<String> {
    let output = run_origin(account, Some(repo_path), args, None, timeout)?;
    if output.exit_code != 0 {
        return Err(cli_error(&args.join(" "), &output));
    }
    let stdout = output.stdout.trim();
    if !stdout.is_empty() {
        Ok(stdout.to_string())
    } else {
        Ok(output.stderr.trim().to_string())
    }
}

/// Parse the JSON payload returned by `GET /repos/{owner}/{repo}/pulls`.
pub(crate) fn parse_pulls_json(owner: &str, repo: &str, body: &str) -> Result<Vec<PullRequest>> {
    let resp: OriginPullsResponse = serde_json::from_str(body)?;
    Ok(resp
        .pull_requests
        .into_iter()
        .map(|pr| to_pull_request(owner, repo, pr))
        .collect())
}

/// Parse the JSON payload returned by `GET /repos/{owner}/{repo}/commits/{sha}/check-runs`.
pub(crate) fn parse_check_runs_json(body: &str) -> Result<Vec<CheckRun>> {
    let resp: OriginCheckRunsResponse = serde_json::from_str(body)?;
    Ok(resp.check_runs.into_iter().map(to_check_run).collect())
}

fn to_pull_request(owner: &str, repo: &str, pull: OriginPullRequest) -> PullRequest {
    let author_login = extract_author_name(pull.author.as_ref());
    let html_url = pull
        .web_url
        .filter(|u| !u.trim().is_empty())
        .unwrap_or_else(|| origin_web_pull_url(owner, repo, pull.number));
    let stack_parent_number = pull
        .stack
        .and_then(|s| s.parent_pull_request)
        .map(|p| p.number);
    PullRequest {
        number: pull.number,
        title: pull.title,
        body: pull.body.unwrap_or_default(),
        author_login,
        head_ref: pull.head.ref_name,
        head_sha: pull.head.sha,
        head_repo_clone_url: None,
        base_ref: pull.base.ref_name,
        draft: pull.draft,
        html_url,
        updated_at: pull.updated_at,
        ci_status: None,
        checks: Vec::new(),
        stack_parent_number,
    }
}

fn extract_author_name(author: Option<&OriginAuthor>) -> String {
    let Some(author) = author else {
        return "unknown".to_string();
    };
    if let Some(user) = &author.user {
        for candidate in [&user.handle, &user.display_name, &user.email] {
            if let Some(value) = candidate
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                return value.to_string();
            }
        }
    }
    if let Some(name) = author
        .app
        .as_ref()
        .and_then(|a| a.display_name.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return name.to_string();
    }
    if let Some(name) = author
        .service_account
        .as_ref()
        .and_then(|a| a.display_name.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return name.to_string();
    }
    "unknown".to_string()
}

fn to_check_run(run: OriginCheckRun) -> CheckRun {
    let status = map_origin_check_status(&run.status, run.conclusion.as_deref());
    let conclusion = if run.status == "completed" {
        run.conclusion
    } else {
        None
    };
    let app_name = run
        .actor
        .as_ref()
        .and_then(|actor| {
            [
                actor.app.as_ref().and_then(|a| a.display_name.as_deref()),
                actor
                    .service_account
                    .as_ref()
                    .and_then(|a| a.display_name.as_deref()),
                actor.user.as_ref().and_then(|u| u.display_name.as_deref()),
            ]
            .into_iter()
            .flatten()
            .map(str::trim)
            .find(|s| !s.is_empty())
        })
        .unwrap_or("Origin CI")
        .to_string();
    let duration_secs = duration_secs(run.started_at.as_deref(), run.completed_at.as_deref());
    CheckRun {
        id: fnv1a_64(&run.id),
        name: run.name,
        app_name,
        status,
        conclusion,
        details_url: run.details_url,
        duration_secs,
        workflow_run_id: None,
        external_id: Some(run.id),
        is_rerequestable: run.is_rerequestable,
    }
}

fn map_origin_check_status(status: &str, conclusion: Option<&str>) -> CheckStatus {
    if status != "completed" {
        return CheckStatus::Pending;
    }
    match conclusion.unwrap_or_default() {
        "success" => CheckStatus::Success,
        "failure" | "timed_out" | "startup_failure" | "action_required" => CheckStatus::Failure,
        "cancelled" => CheckStatus::Cancelled,
        "skipped" => CheckStatus::Skipped,
        _ => CheckStatus::Neutral,
    }
}

fn duration_secs(started_at: Option<&str>, completed_at: Option<&str>) -> Option<u64> {
    let started: Timestamp = started_at?.parse().ok()?;
    let completed: Timestamp = completed_at?.parse().ok()?;
    u64::try_from(completed.as_second() - started.as_second()).ok()
}

fn fnv1a_64(input: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in input.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

fn default_namespace_slug(account: Option<&GitAccount>) -> Option<String> {
    let namespaces = fetch_namespaces(account)?;
    namespaces
        .into_iter()
        .map(|entry| entry.namespace.slug)
        .find(|slug| !slug.trim().is_empty())
}

fn first_writable_namespace(account: Option<&GitAccount>) -> Option<String> {
    let namespaces = fetch_namespaces(account)?;
    let writable = namespaces
        .iter()
        .find(|entry| {
            entry.viewer_can_create_repositories && !entry.namespace.slug.trim().is_empty()
        })
        .map(|entry| entry.namespace.slug.clone());
    writable.or_else(|| {
        namespaces
            .into_iter()
            .map(|entry| entry.namespace.slug)
            .find(|slug| !slug.trim().is_empty())
    })
}

fn fetch_namespaces(account: Option<&GitAccount>) -> Option<Vec<OriginNamespaceEntry>> {
    let output = run_origin(
        account,
        None,
        &["api", "/namespaces"],
        None,
        Duration::from_secs(5),
    )
    .ok()?;
    if output.exit_code != 0 {
        return None;
    }
    let resp: OriginNamespacesResponse = serde_json::from_str(&output.stdout).ok()?;
    Some(resp.namespaces)
}

fn account_from_status(
    status: AuthStatusResponse,
    endpoint: String,
    token: String,
    namespace_slug: Option<String>,
) -> GitAccount {
    let email = status
        .account
        .as_ref()
        .and_then(|a| a.email.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or_default()
        .to_string();
    let uid = status
        .account
        .as_ref()
        .and_then(|a| a.public_user_id.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| {
            status
                .account
                .as_ref()
                .and_then(|a| a.user_id)
                .map(|id| id.to_string())
        })
        .or_else(|| (!email.is_empty()).then(|| email.clone()))
        .or_else(|| namespace_slug.clone())
        .unwrap_or_else(|| "cli".to_string());
    let email_prefix = email
        .split('@')
        .next()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let login = namespace_slug
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or(email_prefix)
        .unwrap_or_else(|| uid.clone());
    let name = status
        .account
        .as_ref()
        .and_then(|a| a.display_name.as_deref().or(a.name.as_deref()))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| login.clone());
    GitAccount {
        id: format!("origin:{uid}"),
        login,
        name,
        email,
        endpoint,
        avatar_url: None,
        token,
        is_enterprise: false,
        forge: ForgeKind::Origin,
    }
}

fn origin_error(status: u16, message: impl Into<String>) -> GitError {
    let message = message.into();
    if status == 0 {
        GitError::Origin(message)
    } else {
        GitError::Origin(format!("HTTP {status}: {message}"))
    }
}

fn cli_error(action: &str, output: &OriginOutput) -> GitError {
    let stderr = output.stderr.trim();
    let stdout = output.stdout.trim();
    let detail = if !stderr.is_empty() { stderr } else { stdout };
    origin_error(
        0,
        if detail.is_empty() {
            format!("origin {action} failed (exit {})", output.exit_code)
        } else {
            format!(
                "origin {action} failed (exit {}): {detail}",
                output.exit_code
            )
        },
    )
}

fn should_log_origin_command(args: &[&str], exit_code: i32) -> bool {
    if exit_code != 0 {
        return true;
    }
    !matches!(args, ["auth", "status", ..] | ["api", "/namespaces"])
}

fn run_origin(
    account: Option<&GitAccount>,
    cwd: Option<&Path>,
    args: &[&str],
    stdin_bytes: Option<&[u8]>,
    timeout: Duration,
) -> Result<OriginOutput> {
    let binary =
        find_origin_binary().ok_or_else(|| GitError::InvalidInput(MISSING_CLI_MSG.to_string()))?;
    let started_at = Instant::now();
    let mut cmd = Command::new(binary);
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd.args(args);
    cmd.env("NO_COLOR", "1");
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    cmd.env_remove("CURSOR_API_KEY");
    cmd.env_remove("CURSOR_AUTH_TOKEN");
    cmd.env_remove("CURSOR_ORIGIN_ENDPOINT");
    if let Some(acct) = account {
        let token = acct.token.trim();
        if !token.is_empty() {
            if token.starts_with("oit_") {
                cmd.env("CURSOR_AUTH_TOKEN", token);
            } else {
                cmd.env("CURSOR_API_KEY", token);
            }
        }
        let host = origin_host_from_endpoint(&acct.endpoint);
        if !host.eq_ignore_ascii_case(DEFAULT_ORIGIN_HOST) && git_exec::is_origin_host(&host) {
            cmd.env("CURSOR_ORIGIN_ENDPOINT", acct.endpoint.trim());
        }
    }
    if stdin_bytes.is_some() {
        cmd.stdin(Stdio::piped());
    } else {
        cmd.stdin(Stdio::null());
    }
    cmd.stdout(Stdio::piped());
    cmd.stderr(Stdio::piped());

    let mut child = cmd.spawn()?;
    let stdout_handle = child.stdout.take().map(spawn_reader);
    let stderr_handle = child.stderr.take().map(spawn_reader);
    let stdin_handle = match (stdin_bytes, child.stdin.take()) {
        (Some(bytes), Some(pipe)) => Some(spawn_writer(pipe, bytes.to_vec())),
        _ => None,
    };

    let status = match wait_for_child(&mut child, timeout, args) {
        Ok(status) => status,
        Err(err) => {
            // Detach pipe threads so a lingering grandchild holding stdout/stderr open cannot hang.
            drop(stdout_handle);
            drop(stderr_handle);
            drop(stdin_handle);
            return Err(err);
        }
    };

    let stdout_bytes = match stdout_handle {
        Some(handle) => join_thread(handle)?,
        None => Vec::new(),
    };
    let stderr_bytes = match stderr_handle {
        Some(handle) => join_thread(handle)?,
        None => Vec::new(),
    };
    if let Some(handle) = stdin_handle {
        join_thread(handle)?;
    }

    let output = OriginOutput {
        stdout: String::from_utf8_lossy(&stdout_bytes).into_owned(),
        stderr: String::from_utf8_lossy(&stderr_bytes).into_owned(),
        exit_code: status.code().unwrap_or(-1),
    };

    if should_log_origin_command(args, output.exit_code) {
        let repo_name = cwd
            .and_then(Path::file_name)
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let command = format!("origin {}", git_exec::arg_list(args).join(" "));
        git_exec::record_external_command_log(
            &repo_name,
            &command,
            output.exit_code,
            started_at.elapsed().as_millis() as u64,
            &output.stdout,
            &output.stderr,
        );
    }

    Ok(output)
}

fn wait_for_child(child: &mut Child, timeout: Duration, args: &[&str]) -> Result<ExitStatus> {
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Ok(status),
            Ok(None) => {}
            Err(err) => {
                drop(child.kill());
                drop(child.wait());
                return Err(err.into());
            }
        }
        if start.elapsed() >= timeout {
            drop(child.kill());
            drop(child.wait());
            let cmd = format!("origin {}", git_exec::arg_list(args).join(" "));
            return Err(GitError::Timeout {
                cmd,
                secs: timeout.as_secs(),
            });
        }
        thread::sleep(POLL_INTERVAL);
    }
}

fn spawn_reader<R: Read + Send + 'static>(mut pipe: R) -> JoinHandle<std::io::Result<Vec<u8>>> {
    thread::spawn(move || {
        let mut output = Vec::new();
        pipe.read_to_end(&mut output)?;
        Ok(output)
    })
}

fn spawn_writer(mut pipe: ChildStdin, bytes: Vec<u8>) -> JoinHandle<std::io::Result<()>> {
    thread::spawn(
        move || match pipe.write_all(&bytes).and_then(|()| pipe.flush()) {
            Err(err) if err.kind() == std::io::ErrorKind::BrokenPipe => Ok(()),
            result => result,
        },
    )
}

fn join_thread<T>(handle: JoinHandle<std::io::Result<T>>) -> Result<T> {
    match handle.join() {
        Ok(result) => Ok(result?),
        Err(_) => Err(std::io::Error::other("origin subprocess thread panicked").into()),
    }
}

fn deserialize_string_or_u64<'de, D>(deserializer: D) -> std::result::Result<u64, D::Error>
where
    D: Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum StringOrU64 {
        Num(u64),
        Str(String),
    }

    match StringOrU64::deserialize(deserializer)? {
        StringOrU64::Num(n) => Ok(n),
        StringOrU64::Str(s) => s.trim().parse::<u64>().map_err(serde::de::Error::custom),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AuthStatusResponse {
    #[serde(default)]
    authenticated: bool,
    #[serde(default)]
    endpoint: Option<String>,
    #[serde(default)]
    token_valid: bool,
    account: Option<AuthAccountInfo>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AuthAccountInfo {
    email: Option<String>,
    public_user_id: Option<String>,
    user_id: Option<u64>,
    name: Option<String>,
    display_name: Option<String>,
}

#[derive(Deserialize)]
struct OriginNamespacesResponse {
    #[serde(default)]
    namespaces: Vec<OriginNamespaceEntry>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct OriginNamespaceEntry {
    namespace: OriginNamespace,
    #[serde(default)]
    viewer_can_create_repositories: bool,
}

#[derive(Deserialize)]
struct OriginNamespace {
    #[serde(default)]
    slug: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct OriginRepoListItem {
    org: String,
    name: String,
    #[serde(default)]
    default_branch: String,
    #[serde(default)]
    mirror_status: String,
    #[serde(default)]
    visibility: String,
    #[serde(default)]
    clone_url: String,
    #[serde(default)]
    updated_at: String,
}

#[derive(Deserialize)]
struct OriginRepoMeta {
    mirror: Option<OriginMirrorInfo>,
}

#[derive(Deserialize)]
struct OriginMirrorInfo {
    status: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CreateOriginRepoRequest<'a> {
    name: &'a str,
    default_branch: &'a str,
    visibility: &'a str,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreatedOriginRepoResponse {
    clone_url: Option<String>,
    web_url: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct OriginPullsResponse {
    #[serde(default)]
    pull_requests: Vec<OriginPullRequest>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct OriginPullRequest {
    #[serde(deserialize_with = "deserialize_string_or_u64")]
    number: u64,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    title: String,
    body: Option<String>,
    head: OriginPullRef,
    base: OriginPullRef,
    author: Option<OriginAuthor>,
    #[serde(default)]
    updated_at: String,
    web_url: Option<String>,
    stack: Option<OriginPrStack>,
}

#[derive(Deserialize)]
struct OriginPullRef {
    #[serde(rename = "ref", default)]
    ref_name: String,
    #[serde(default)]
    sha: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct OriginAuthor {
    user: Option<OriginUserInfo>,
    app: Option<OriginActorInfo>,
    service_account: Option<OriginActorInfo>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct OriginUserInfo {
    handle: Option<String>,
    display_name: Option<String>,
    email: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct OriginActorInfo {
    display_name: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct OriginPrStack {
    parent_pull_request: Option<OriginParentPr>,
}

#[derive(Deserialize)]
struct OriginParentPr {
    #[serde(deserialize_with = "deserialize_string_or_u64")]
    number: u64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CreateOriginPrRequest<'a> {
    title: &'a str,
    body: &'a str,
    head: &'a str,
    base: &'a str,
    draft: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    parent_pull_request: Option<ParentPrRef>,
}

#[derive(Serialize)]
struct ParentPrRef {
    number: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct OriginCheckRunsResponse {
    #[serde(default)]
    check_runs: Vec<OriginCheckRun>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct OriginCheckRun {
    id: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    status: String,
    conclusion: Option<String>,
    details_url: Option<String>,
    started_at: Option<String>,
    completed_at: Option<String>,
    #[serde(default)]
    is_rerequestable: bool,
    actor: Option<OriginAuthor>,
}

#[derive(Deserialize)]
struct OriginReviewer {
    kind: Option<String>,
    name: Option<String>,
    handle: Option<String>,
}
