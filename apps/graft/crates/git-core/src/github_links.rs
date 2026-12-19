//! Web URLs for GitHub Desktop's links (View on GitHub, Create PR, Compare, Commit, Issue): pure
//! string building, shared by the native GitHub client (`github.rs`) and its browser twin
//! (`github_web.rs`).

use crate::model::RepoHost;

/// Build web URLs for GitHub Desktop actions (View on GitHub, Create PR, Compare, Commit, Issue).
pub fn web_repo_url(owner: &str, repo: &str, enterprise_host: Option<&str>) -> String {
    format!("{}/{owner}/{repo}", web_base(enterprise_host))
}

pub fn web_commit_url(owner: &str, repo: &str, sha: &str, enterprise_host: Option<&str>) -> String {
    format!("{}/{owner}/{repo}/commit/{sha}", web_base(enterprise_host))
}

pub fn web_compare_url(
    owner: &str,
    repo: &str,
    branch: &str,
    base: Option<&str>,
    enterprise_host: Option<&str>,
) -> String {
    let base_url = web_base(enterprise_host);
    match base {
        Some(base) if !base.is_empty() => {
            format!("{base_url}/{owner}/{repo}/compare/{base}...{branch}")
        }
        _ => format!("{base_url}/{owner}/{repo}/compare/{branch}"),
    }
}

pub fn web_new_issue_url(owner: &str, repo: &str, enterprise_host: Option<&str>) -> String {
    format!("{}/{owner}/{repo}/issues/new", web_base(enterprise_host))
}

/// Origin web repository URL (`https://cursor.com/codebase/{owner}/{repo}`).
pub fn origin_web_repo_url(owner: &str, repo: &str) -> String {
    format!("https://cursor.com/codebase/{owner}/{repo}")
}

/// Origin web commit URL (`https://cursor.com/codebase/{owner}/{repo}/commit/{sha}`).
pub fn origin_web_commit_url(owner: &str, repo: &str, sha: &str) -> String {
    format!("https://cursor.com/codebase/{owner}/{repo}/commit/{sha}")
}

/// Origin web pull request URL (`https://cursor.com/codebase/{owner}/{repo}/pull/{number}`).
pub fn origin_web_pull_url(owner: &str, repo: &str, number: u64) -> String {
    format!("https://cursor.com/codebase/{owner}/{repo}/pull/{number}")
}

/// Origin web compare URL (falls back to repo URL when branch/base are empty).
pub fn origin_web_compare_url(owner: &str, repo: &str, branch: &str, base: Option<&str>) -> String {
    let root = origin_web_repo_url(owner, repo);
    match base.map(str::trim).filter(|b| !b.is_empty()) {
        Some(base) => format!("{root}/compare/{base}...{branch}"),
        None if !branch.is_empty() => format!("{root}/compare/{branch}"),
        None => root,
    }
}

pub fn web_repo_url_for_host(host: &RepoHost) -> Option<String> {
    match host {
        RepoHost::GitHub {
            owner,
            name,
            enterprise_host,
        } => Some(web_repo_url(owner, name, enterprise_host.as_deref())),
        RepoHost::Origin { owner, name, .. } => Some(origin_web_repo_url(owner, name)),
        RepoHost::Other => None,
    }
}

pub fn web_commit_url_for_host(host: &RepoHost, sha: &str) -> Option<String> {
    match host {
        RepoHost::GitHub {
            owner,
            name,
            enterprise_host,
        } => Some(web_commit_url(owner, name, sha, enterprise_host.as_deref())),
        RepoHost::Origin { owner, name, .. } => Some(origin_web_commit_url(owner, name, sha)),
        RepoHost::Other => None,
    }
}

pub fn web_compare_url_for_host(
    host: &RepoHost,
    branch: &str,
    base: Option<&str>,
) -> Option<String> {
    match host {
        RepoHost::GitHub {
            owner,
            name,
            enterprise_host,
        } => Some(web_compare_url(
            owner,
            name,
            branch,
            base,
            enterprise_host.as_deref(),
        )),
        RepoHost::Origin { owner, name, .. } => {
            Some(origin_web_compare_url(owner, name, branch, base))
        }
        RepoHost::Other => None,
    }
}

/// Returns `None` for Origin, which does not have an issue tracker.
pub fn web_new_issue_url_for_host(host: &RepoHost) -> Option<String> {
    match host {
        RepoHost::GitHub {
            owner,
            name,
            enterprise_host,
        } => Some(web_new_issue_url(owner, name, enterprise_host.as_deref())),
        RepoHost::Origin { .. } | RepoHost::Other => None,
    }
}

fn web_base(enterprise_host: Option<&str>) -> String {
    match enterprise_host
        .map(str::trim)
        .filter(|host| !host.is_empty())
    {
        Some(host) => format!("https://{}", host.trim_end_matches('/')),
        None => "https://github.com".to_string(),
    }
}
