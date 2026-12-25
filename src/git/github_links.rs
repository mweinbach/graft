//! Web URLs for GitHub Desktop's links (View on GitHub, Create PR, Compare, Commit, Issue): pure
//! string building, shared by the native GitHub client (`github.rs`) and its browser twin
//! (`github_web.rs`).

use crate::git::model::RepoHost;

/// Build web URLs for GitHub Desktop actions (View on GitHub, Create PR, Compare, Commit, Issue).
pub fn web_repo_url(owner: &str, repo: &str, enterprise_host: Option<&str>) -> String {
    format!(
        "{}/{}/{}",
        web_base(enterprise_host),
        encode_path_segments(owner),
        encode_path_segments(repo)
    )
}

pub fn web_commit_url(owner: &str, repo: &str, sha: &str, enterprise_host: Option<&str>) -> String {
    format!(
        "{}/{}/{}/commit/{}",
        web_base(enterprise_host),
        encode_path_segments(owner),
        encode_path_segments(repo),
        encode_path_segments(sha)
    )
}

pub fn web_compare_url(
    owner: &str,
    repo: &str,
    branch: &str,
    base: Option<&str>,
    enterprise_host: Option<&str>,
) -> String {
    let base_url = web_base(enterprise_host);
    let owner = encode_path_segments(owner);
    let repo = encode_path_segments(repo);
    let branch = encode_path_segments(branch);
    match base {
        Some(base) if !base.is_empty() => {
            let base = encode_path_segments(base);
            format!("{base_url}/{owner}/{repo}/compare/{base}...{branch}")
        }
        _ => format!("{base_url}/{owner}/{repo}/compare/{branch}"),
    }
}

pub fn web_new_issue_url(owner: &str, repo: &str, enterprise_host: Option<&str>) -> String {
    format!(
        "{}/{}/{}/issues/new",
        web_base(enterprise_host),
        encode_path_segments(owner),
        encode_path_segments(repo)
    )
}

/// Origin web repository URL (`https://cursor.com/codebase/{owner}/{repo}`).
pub fn origin_web_repo_url(owner: &str, repo: &str) -> String {
    format!(
        "https://cursor.com/codebase/{}/{}",
        encode_path_segments(owner),
        encode_path_segments(repo)
    )
}

/// Origin web commit URL (`https://cursor.com/codebase/{owner}/{repo}/commit/{sha}`).
pub fn origin_web_commit_url(owner: &str, repo: &str, sha: &str) -> String {
    format!(
        "https://cursor.com/codebase/{}/{}/commit/{}",
        encode_path_segments(owner),
        encode_path_segments(repo),
        encode_path_segments(sha)
    )
}

/// Origin web pull request URL (`https://cursor.com/codebase/{owner}/{repo}/pull/{number}`).
pub fn origin_web_pull_url(owner: &str, repo: &str, number: u64) -> String {
    format!(
        "https://cursor.com/codebase/{}/{}/pull/{number}",
        encode_path_segments(owner),
        encode_path_segments(repo)
    )
}

/// Origin web compare URL (falls back to repo URL when branch/base are empty).
pub fn origin_web_compare_url(owner: &str, repo: &str, branch: &str, base: Option<&str>) -> String {
    let root = origin_web_repo_url(owner, repo);
    match base.map(str::trim).filter(|b| !b.is_empty()) {
        Some(base) => format!(
            "{root}/compare/{}...{}",
            encode_path_segments(base),
            encode_path_segments(branch)
        ),
        None if !branch.is_empty() => format!("{root}/compare/{}", encode_path_segments(branch)),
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
    let host = enterprise_host
        .map(str::trim)
        .map(|host| {
            let mut stripped = host;
            loop {
                let next = if stripped
                    .get(..8)
                    .is_some_and(|p| p.eq_ignore_ascii_case("https://"))
                {
                    stripped.get(8..)
                } else if stripped
                    .get(..7)
                    .is_some_and(|p| p.eq_ignore_ascii_case("http://"))
                {
                    stripped.get(7..)
                } else {
                    None
                };
                match next {
                    Some(rest) => stripped = rest,
                    None => break,
                }
            }
            let trimmed = stripped.trim_end_matches('/');
            const API_V3: &str = "/api/v3";
            if let Some(prefix_len) = trimmed.len().checked_sub(API_V3.len())
                && trimmed
                    .get(prefix_len..)
                    .is_some_and(|suffix| suffix.eq_ignore_ascii_case(API_V3))
            {
                trimmed[..prefix_len].trim_end_matches('/')
            } else {
                trimmed
            }
        })
        .filter(|host| !host.is_empty());
    match host {
        Some(host) => format!("https://{host}"),
        None => "https://github.com".to_string(),
    }
}

fn push_percent_encoded_segment(out: &mut String, segment: &str) {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    for byte in segment.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(byte as char);
        } else {
            out.push('%');
            out.push(HEX[(byte >> 4) as usize] as char);
            out.push(HEX[(byte & 0x0f) as usize] as char);
        }
    }
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) fn encode_path_segment(segment: &str) -> crate::git::model::Result<String> {
    if segment.is_empty()
        || segment == "."
        || segment == ".."
        || segment.chars().any(char::is_control)
    {
        return Err(crate::git::model::GitError::InvalidInput(format!(
            "invalid path segment: {segment:?}"
        )));
    }
    let mut out = String::with_capacity(segment.len());
    push_percent_encoded_segment(&mut out, segment);
    Ok(out)
}

fn encode_path_segments(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for (idx, segment) in s.split('/').enumerate() {
        if idx > 0 {
            out.push('/');
        }
        match segment {
            "." => out.push_str("%2E"),
            ".." => out.push_str(".%2E"),
            _ => push_percent_encoded_segment(&mut out, segment),
        }
    }
    out
}
