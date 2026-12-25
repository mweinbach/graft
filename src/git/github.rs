//! GitHub.com and GitHub Enterprise REST API client + `gh` CLI token auto-discovery.

use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::git::github_links::encode_path_segment;
pub use crate::git::github_links::{
    origin_web_commit_url, origin_web_compare_url, origin_web_pull_url, origin_web_repo_url,
    web_commit_url, web_commit_url_for_host, web_compare_url, web_compare_url_for_host,
    web_new_issue_url, web_new_issue_url_for_host, web_repo_url, web_repo_url_for_host,
};
use crate::git::model::{
    AutocompleteItem, CheckRun, CheckStatus, CreatePrOptions, ForgeKind, GitAccount, GitError,
    PublishRepoOptions, PullRequest, RemoteRepoInfo, Result,
};

/// Discover an authenticated GitHub account from `gh auth token` if available.
pub fn discover_gh_cli_account() -> Option<GitAccount> {
    let token = gh_auth_token()?;
    authenticate_token("https://api.github.com", token.trim(), false).ok()
}

/// Verify a personal access token against `endpoint` (e.g. `https://api.github.com`)
/// and return the authenticated `GitAccount`.
pub fn authenticate_token(endpoint: &str, token: &str, is_enterprise: bool) -> Result<GitAccount> {
    let token = token.trim();
    if token.is_empty() {
        return Err(GitError::InvalidInput(
            "authentication token must not be empty".into(),
        ));
    }
    let is_origin = crate::git::origin::is_origin_endpoint(endpoint);
    if is_origin || token.starts_with("oit_") {
        let origin_endpoint = if is_origin {
            endpoint
        } else {
            crate::git::origin::DEFAULT_ORIGIN_ENDPOINT
        };
        return crate::git::origin::authenticate_token(origin_endpoint, token);
    }
    let endpoint = endpoint.trim_end_matches('/');
    let url = format!("{endpoint}/user");
    let user: UserResponse = get_json(&http_agent(), token, &url)?;
    let UserResponse {
        id,
        login,
        name,
        email,
        avatar_url,
    } = user;
    let email = email
        .filter(|email| !email.trim().is_empty())
        .unwrap_or_else(|| format!("{login}@users.noreply.github.com"));
    Ok(GitAccount {
        id: id.to_string(),
        login,
        name: name.unwrap_or_default(),
        email,
        endpoint: endpoint.to_string(),
        avatar_url,
        token: token.to_string(),
        is_enterprise,
        forge: ForgeKind::GitHub,
    })
}

/// Fetch repositories accessible to `account` (personal + orgs) for the Clone dialog.
pub fn list_user_repos(account: &GitAccount) -> Result<Vec<RemoteRepoInfo>> {
    if account.is_origin() {
        return crate::git::origin::list_user_repos(account);
    }
    let url = api_url(
        account,
        "/user/repos?per_page=100&sort=updated&affiliation=owner,collaborator,organization_member",
    );
    let repos: Vec<RepoResponse> = get_json(&http_agent(), &account.token, &url)?;
    Ok(repos
        .into_iter()
        .map(|repo| RemoteRepoInfo {
            full_name: repo.full_name,
            owner: repo.owner.login,
            name: repo.name,
            description: repo.description,
            clone_url: repo.clone_url,
            ssh_url: repo.ssh_url,
            html_url: repo.html_url,
            is_private: repo.private,
            is_fork: repo.fork,
            default_branch: repo.default_branch.unwrap_or_default(),
            updated_at: repo.updated_at,
            is_enterprise: account.is_enterprise,
            account_id: account.id.clone(),
            forge: ForgeKind::GitHub,
            mirror_status: None,
        })
        .collect())
}

/// List open Pull Requests for `owner/repo` along with CI check status rollup.
pub fn list_pull_requests(
    account: &GitAccount,
    owner: &str,
    repo: &str,
) -> Result<Vec<PullRequest>> {
    if account.is_origin() {
        return crate::git::origin::list_pull_requests(account, owner, repo);
    }
    let owner_seg = encode_path_segment(owner)?;
    let repo_seg = encode_path_segment(repo)?;
    let agent = http_agent();
    let url = api_url(
        account,
        &format!(
            "/repos/{owner_seg}/{repo_seg}/pulls?state=open&per_page=50&sort=updated&direction=desc"
        ),
    );
    let responses: Vec<PullRequestResponse> = get_json(&agent, &account.token, &url)?;
    let mut pulls: Vec<PullRequest> = responses.into_iter().map(to_pull_request).collect();

    // The list arrives sorted by `updated`, so only the newest few get their checks
    // fetched eagerly; the rest stay lazy for the foldout. A failed check fetch only
    // leaves the badge empty.
    for pull in pulls.iter_mut().take(5) {
        if let Ok(checks) = fetch_check_runs(&agent, account, owner, repo, &pull.head_sha) {
            pull.ci_status = rollup_status(&checks);
            pull.checks = checks;
        }
    }
    Ok(pulls)
}

/// Create a new Pull Request on GitHub for `owner/repo`.
pub fn create_pull_request(
    account: &GitAccount,
    owner: &str,
    repo: &str,
    opts: &CreatePrOptions,
) -> Result<PullRequest> {
    if account.is_origin() {
        return crate::git::origin::create_pull_request(account, owner, repo, opts);
    }
    let owner_seg = encode_path_segment(owner)?;
    let repo_seg = encode_path_segment(repo)?;
    let url = api_url(account, &format!("/repos/{owner_seg}/{repo_seg}/pulls"));
    let body = CreatePullRequestRequest {
        title: &opts.title,
        body: &opts.body,
        head: &opts.head,
        base: &opts.base,
        draft: opts.draft,
    };
    let response = with_headers(http_agent().post(&url), &account.token)
        .send_json(&body)
        .map_err(|err| api_error("POST", &url, err))?;
    let response_body = read_response("POST", &url, response)?;
    let created: PullRequestResponse = serde_json::from_str(&response_body)?;
    Ok(to_pull_request(created))
}

/// Fetch detailed Check Runs for a commit SHA.
pub fn list_check_runs(
    account: &GitAccount,
    owner: &str,
    repo: &str,
    commit_sha: &str,
) -> Result<Vec<CheckRun>> {
    if account.is_origin() {
        return crate::git::origin::list_check_runs(account, owner, repo, commit_sha);
    }
    fetch_check_runs(&http_agent(), account, owner, repo, commit_sha)
}

/// Re-run a GitHub Actions workflow run (all jobs or failed jobs only).
pub fn rerun_workflow(
    account: &GitAccount,
    owner: &str,
    repo: &str,
    workflow_run_id: u64,
    failed_only: bool,
) -> Result<()> {
    if account.is_origin() {
        return Err(GitError::InvalidInput(
            "workflow reruns are not supported on Origin; use check-run rerequest".into(),
        ));
    }
    let owner_seg = encode_path_segment(owner)?;
    let repo_seg = encode_path_segment(repo)?;
    let action = if failed_only {
        "rerun-failed-jobs"
    } else {
        "rerun"
    };
    let url = api_url(
        account,
        &format!("/repos/{owner_seg}/{repo_seg}/actions/runs/{workflow_run_id}/{action}"),
    );
    let mut response = with_headers(http_agent().post(&url), &account.token)
        .send_json(serde_json::json!({}))
        .map_err(|err| api_error("POST", &url, err))?;
    ensure_success("POST", &url, &mut response)?;
    Ok(())
}

/// Create a new repository on GitHub (Publish Repository) and push the local repo.
pub fn publish_repository(
    account: &GitAccount,
    repo_path: &Path,
    opts: &PublishRepoOptions,
) -> Result<String> {
    if account.is_origin() {
        return crate::git::origin::publish_repository(account, repo_path, opts);
    }
    let url = match &opts.org {
        Some(org) => {
            let org_seg = encode_path_segment(org)?;
            api_url(account, &format!("/orgs/{org_seg}/repos"))
        }
        None => api_url(account, "/user/repos"),
    };
    let body = CreateRepoRequest {
        name: &opts.name,
        description: &opts.description,
        private: opts.private,
    };
    let response = with_headers(http_agent().post(&url), &account.token)
        .send_json(&body)
        .map_err(|err| api_error("POST", &url, err))?;
    let response_body = read_response("POST", &url, response)?;
    let created: CreatedRepoResponse = serde_json::from_str(&response_body)?;

    let branch = crate::git::git_exec::run_git(
        repo_path,
        &["symbolic-ref", "--short", "HEAD"],
        crate::git::git_exec::DEFAULT_TIMEOUT,
    )
    .map_err(|err| GitError::GitHubApi {
        status: 0,
        message: format!(
            "repository was created at {} but failed to detect current branch: {err}",
            created.html_url
        ),
    })?
    .stdout_str()
    .trim()
    .to_string();
    if branch.is_empty() {
        return Err(GitError::InvalidInput(format!(
            "repository was created at {} but cannot publish without a checked-out branch",
            created.html_url
        )));
    }

    if let Err(err) = crate::git::remote_ops::set_origin_url(repo_path, &created.clone_url) {
        return Err(GitError::GitHubApi {
            status: 0,
            message: format!(
                "repository was created at {} but setting origin remote failed: {err}",
                created.html_url
            ),
        });
    }
    let token = (!account.token.is_empty()).then_some(account.token.as_str());
    if let Err(err) =
        crate::git::remote_ops::push_with_token(repo_path, "origin", &branch, true, false, token)
    {
        return Err(GitError::GitHubApi {
            status: 0,
            message: format!(
                "repository was created at {} but initial push failed: {err}",
                created.html_url
            ),
        });
    }
    Ok(created.html_url)
}

/// Fetch open issues and recent collaborators for `#` and `@` commit message autocompletion.
pub fn fetch_autocomplete_items(
    account: &GitAccount,
    owner: &str,
    repo: &str,
) -> Result<Vec<AutocompleteItem>> {
    if account.is_origin() {
        return crate::git::origin::fetch_autocomplete_items(account, owner, repo);
    }
    let owner_seg = encode_path_segment(owner)?;
    let repo_seg = encode_path_segment(repo)?;
    let agent = http_agent();
    let issues_url = api_url(
        account,
        &format!("/repos/{owner_seg}/{repo_seg}/issues?state=open&per_page=40"),
    );
    let issues: Vec<IssueResponse> = get_json(&agent, &account.token, &issues_url)?;

    // Listing collaborators needs push access; fall back to issues only.
    let collaborators_url = api_url(
        account,
        &format!("/repos/{owner_seg}/{repo_seg}/collaborators?per_page=40"),
    );
    let collaborators: Vec<LoginResponse> =
        match get_json(&agent, &account.token, &collaborators_url) {
            Ok(collaborators) => collaborators,
            Err(GitError::GitHubApi { status: 403, .. }) => Vec::new(),
            Err(err) => return Err(err),
        };

    let mut items: Vec<AutocompleteItem> = issues
        .into_iter()
        .map(|issue| AutocompleteItem {
            key: format!("#{}", issue.number),
            label: format!("#{} {}", issue.number, issue.title),
            subtitle: issue
                .user
                .map(|user| format!("@{}", user.login))
                .unwrap_or_default(),
            insert_text: format!("#{}", issue.number),
            is_issue: true,
        })
        .collect();
    items.extend(collaborators.into_iter().map(|user| AutocompleteItem {
        key: format!("@{}", user.login),
        label: user.login.clone(),
        subtitle: String::new(),
        insert_text: format!("@{}", user.login),
        is_issue: false,
    }));
    Ok(items)
}

#[derive(Deserialize)]
struct UserResponse {
    id: u64,
    login: String,
    name: Option<String>,
    email: Option<String>,
    avatar_url: Option<String>,
}

#[derive(Deserialize)]
struct LoginResponse {
    login: String,
}

#[derive(Deserialize)]
struct RepoResponse {
    full_name: String,
    owner: LoginResponse,
    name: String,
    description: Option<String>,
    clone_url: String,
    ssh_url: String,
    html_url: String,
    #[serde(default)]
    private: bool,
    #[serde(default)]
    fork: bool,
    default_branch: Option<String>,
    updated_at: String,
}

#[derive(Deserialize)]
struct PullRequestResponse {
    number: u64,
    title: String,
    body: Option<String>,
    user: Option<LoginResponse>,
    head: PullRequestRef,
    base: PullRequestRef,
    #[serde(default)]
    draft: bool,
    html_url: String,
    updated_at: String,
}

#[derive(Deserialize)]
struct PullRequestRef {
    #[serde(rename = "ref")]
    name: String,
    #[serde(default)]
    sha: String,
    repo: Option<RepoRefResponse>,
}

#[derive(Deserialize)]
struct RepoRefResponse {
    clone_url: String,
}

#[derive(Deserialize)]
struct CheckRunsResponse {
    #[serde(default)]
    check_runs: Vec<CheckRunResponse>,
}

#[derive(Deserialize)]
struct CheckRunResponse {
    id: u64,
    name: String,
    #[serde(default)]
    status: String,
    conclusion: Option<String>,
    details_url: Option<String>,
    started_at: Option<String>,
    completed_at: Option<String>,
    app: Option<AppResponse>,
}

#[derive(Deserialize)]
struct AppResponse {
    name: String,
}

#[derive(Deserialize)]
struct IssueResponse {
    number: u64,
    title: String,
    user: Option<LoginResponse>,
}

#[derive(Serialize)]
struct CreateRepoRequest<'a> {
    name: &'a str,
    description: &'a str,
    private: bool,
}

#[derive(Serialize)]
struct CreatePullRequestRequest<'a> {
    title: &'a str,
    body: &'a str,
    head: &'a str,
    base: &'a str,
    draft: bool,
}

fn to_pull_request(pull: PullRequestResponse) -> PullRequest {
    PullRequest {
        number: pull.number,
        title: pull.title,
        body: pull.body.unwrap_or_default(),
        author_login: pull.user.map(|user| user.login).unwrap_or_default(),
        head_ref: pull.head.name,
        head_sha: pull.head.sha,
        head_repo_clone_url: pull.head.repo.map(|head_repo| head_repo.clone_url),
        base_ref: pull.base.name,
        draft: pull.draft,
        html_url: pull.html_url,
        updated_at: pull.updated_at,
        ci_status: None,
        checks: Vec::new(),
        stack_parent_number: None,
    }
}

#[derive(Deserialize)]
struct CreatedRepoResponse {
    clone_url: String,
    html_url: String,
}

fn http_agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(15)))
        .http_status_as_error(false)
        .build()
        .into()
}

fn with_headers<B>(request: ureq::RequestBuilder<B>, token: &str) -> ureq::RequestBuilder<B> {
    request
        .header("Authorization", format!("Bearer {token}"))
        .header("Accept", "application/vnd.github+json")
        .header("User-Agent", "graft/0.1")
        .header("X-GitHub-Api-Version", "2022-11-28")
}

fn get_json<T: serde::de::DeserializeOwned>(
    agent: &ureq::Agent,
    token: &str,
    url: &str,
) -> Result<T> {
    let response = with_headers(agent.get(url), token)
        .call()
        .map_err(|err| api_error("GET", url, err))?;
    let body = read_response("GET", url, response)?;
    Ok(serde_json::from_str(&body)?)
}

fn ensure_success(
    method: &str,
    url: &str,
    response: &mut ureq::http::Response<ureq::Body>,
) -> Result<()> {
    let status = response.status().as_u16();
    if (200..300).contains(&status) {
        return Ok(());
    }
    let body = response.body_mut().read_to_string().unwrap_or_default();
    Err(status_error(method, url, status, &body))
}

fn read_response(
    method: &str,
    url: &str,
    mut response: ureq::http::Response<ureq::Body>,
) -> Result<String> {
    ensure_success(method, url, &mut response)?;
    response
        .body_mut()
        .read_to_string()
        .map_err(|err| api_error(method, url, err))
}

fn status_error(method: &str, url: &str, status: u16, body: &str) -> GitError {
    let message = serde_json::from_str::<serde_json::Value>(body)
        .ok()
        .and_then(|value| {
            value
                .get("message")
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|msg| !msg.is_empty())
                .map(str::to_string)
        })
        .unwrap_or_else(|| {
            let trimmed = body.trim();
            if trimmed.is_empty() {
                format!("{method} {url} failed")
            } else {
                trimmed.chars().take(400).collect()
            }
        });
    GitError::GitHubApi { status, message }
}

fn api_url(account: &GitAccount, path: &str) -> String {
    format!("{}{path}", account.endpoint.trim_end_matches('/'))
}

fn api_error(method: &str, url: &str, err: ureq::Error) -> GitError {
    match err {
        ureq::Error::StatusCode(status) => GitError::GitHubApi {
            status,
            message: format!("{method} {url} failed"),
        },
        other => GitError::GitHubApi {
            status: 0,
            message: format!("{method} {url}: {other}"),
        },
    }
}

/// Run `gh auth token`, giving up after 5 seconds.
fn gh_auth_token() -> Option<String> {
    let gh = crate::git::persist::resolve_binary("gh").unwrap_or_else(|| "gh".to_string());
    let mut cmd = Command::new(gh);
    cmd.args(["auth", "token"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = cmd.spawn().ok()?;
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if !status.success() {
                    return None;
                }
                break;
            }
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(50)),
            Ok(None) => {
                child.kill().ok()?;
                child.wait().ok()?;
                return None;
            }
            Err(_) => return None,
        }
    }
    let output = child.wait_with_output().ok()?;
    let token = String::from_utf8(output.stdout).ok()?;
    let token = token.trim().to_string();
    (!token.is_empty()).then_some(token)
}

fn fetch_check_runs(
    agent: &ureq::Agent,
    account: &GitAccount,
    owner: &str,
    repo: &str,
    commit_sha: &str,
) -> Result<Vec<CheckRun>> {
    let owner_seg = encode_path_segment(owner)?;
    let repo_seg = encode_path_segment(repo)?;
    let sha_seg = encode_path_segment(commit_sha)?;
    let url = api_url(
        account,
        &format!("/repos/{owner_seg}/{repo_seg}/commits/{sha_seg}/check-runs?per_page=50"),
    );
    let response: CheckRunsResponse = get_json(agent, &account.token, &url)?;
    Ok(response.check_runs.into_iter().map(to_check_run).collect())
}

fn to_check_run(run: CheckRunResponse) -> CheckRun {
    let app_name = run.app.map(|app| app.name).unwrap_or_default();
    let status = map_check_status(&run.status, run.conclusion.as_deref());
    let duration = duration_secs(run.started_at.as_deref(), run.completed_at.as_deref());
    let workflow_run_id = run
        .details_url
        .as_deref()
        .and_then(workflow_run_id_from_details_url);
    CheckRun {
        id: run.id,
        name: run.name,
        app_name,
        status,
        conclusion: run.conclusion,
        details_url: run.details_url,
        duration_secs: duration,
        workflow_run_id,
        external_id: None,
        is_rerequestable: false,
    }
}

fn map_check_status(status: &str, conclusion: Option<&str>) -> CheckStatus {
    match conclusion.unwrap_or_default() {
        "success" => CheckStatus::Success,
        "failure" | "timed_out" | "startup_failure" | "action_required" => CheckStatus::Failure,
        "cancelled" => CheckStatus::Cancelled,
        "skipped" => CheckStatus::Skipped,
        "neutral" | "stale" => CheckStatus::Neutral,
        _ if status == "completed" => CheckStatus::Neutral,
        _ => CheckStatus::Pending,
    }
}

fn duration_secs(started_at: Option<&str>, completed_at: Option<&str>) -> Option<u64> {
    let started: Timestamp = started_at?.parse().ok()?;
    let completed: Timestamp = completed_at?.parse().ok()?;
    u64::try_from(completed.as_second() - started.as_second()).ok()
}

/// Extract the Actions run id from a check run details URL such as
/// `https://github.com/{owner}/{repo}/actions/runs/{run_id}/job/{job_id}`.
fn workflow_run_id_from_details_url(details_url: &str) -> Option<u64> {
    let (_, run) = details_url.split_once("/actions/runs/")?;
    run.split('/').next()?.parse().ok()
}

/// Most severe check status across a Pull Request, used for its CI badge.
pub(crate) fn rollup_status(checks: &[CheckRun]) -> Option<CheckStatus> {
    checks
        .iter()
        .map(|check| check.status)
        .max_by_key(|status| match *status {
            CheckStatus::Success => 0,
            CheckStatus::Skipped => 1,
            CheckStatus::Neutral => 2,
            CheckStatus::Cancelled => 3,
            CheckStatus::Pending => 4,
            CheckStatus::Failure => 5,
        })
}
