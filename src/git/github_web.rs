//! Browser twin of `github.rs`: only the pure web URL builders survive on wasm32.

pub use crate::git::github_links::{
    origin_web_commit_url, origin_web_compare_url, origin_web_pull_url, origin_web_repo_url,
    web_commit_url, web_commit_url_for_host, web_compare_url, web_compare_url_for_host,
    web_new_issue_url, web_new_issue_url_for_host, web_repo_url, web_repo_url_for_host,
};
