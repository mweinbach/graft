use std::borrow::Cow;
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::git::branch_ops;
use crate::git::commit_ops;
use crate::git::diff;
use crate::git::git_exec::{self, DEFAULT_TIMEOUT};
use crate::git::github_links;
use crate::git::history;
use crate::git::model::{
    AppPrefs, BranchKind, CheckRun, CheckStatus, Commit, CommitRequest, ConflictResolution,
    DEFAULT_OPENCODE_MODEL, DiffLineKind, FileChange, FileDiffKind, FileStatusKind, ForgeKind,
    GitAccount, GitError, LineSelection, PullRequest, RepoHost, RepoOperationState, Repository,
    StashEntry,
};
use crate::git::remote_ops;
use crate::git::status;

static NEXT_TEMP_ID: AtomicU64 = AtomicU64::new(1);

struct TempRepo {
    path: PathBuf,
    extras: Vec<PathBuf>,
}

impl TempRepo {
    fn new(name: &str) -> Self {
        let id = NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("graft-test-{name}-{}-{id}", std::process::id()));
        if path.exists() {
            drop(fs::remove_dir_all(&path));
        }
        fs::create_dir_all(&path).expect("create temp repo dir");
        let repo = Self {
            path,
            extras: Vec::new(),
        };
        repo.git(&["init", "-b", "main"]);
        repo.git(&["config", "user.name", "Test User"]);
        repo.git(&["config", "user.email", "test@example.com"]);
        repo.git(&["config", "commit.gpgsign", "false"]);
        repo
    }

    fn path(&self) -> &Path {
        &self.path
    }

    fn sibling_path(&mut self, suffix: &str) -> PathBuf {
        let id = NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed);
        let p =
            std::env::temp_dir().join(format!("graft-test-{suffix}-{}-{id}", std::process::id()));
        self.extras.push(p.clone());
        p
    }

    fn git(&self, args: &[&str]) -> String {
        let out = git_exec::run_git(&self.path, args, DEFAULT_TIMEOUT)
            .unwrap_or_else(|e| panic!("git {args:?} failed: {e}"));
        out.stdout_str().trim().to_string()
    }

    fn write(&self, rel: &str, content: &str) {
        let full = self.path.join(rel);
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent).expect("create parent dirs");
        }
        fs::write(&full, content).expect("write file");
    }

    fn read(&self, rel: &str) -> String {
        fs::read_to_string(self.path.join(rel)).expect("read file")
    }
}

impl Drop for TempRepo {
    fn drop(&mut self) {
        for extra in &self.extras {
            if extra.exists() {
                drop(fs::remove_dir_all(extra));
            }
        }
        if self.path.exists() {
            drop(fs::remove_dir_all(&self.path));
        }
    }
}

fn make_commit(sha: &str, parents: &[&str]) -> Commit {
    Commit {
        sha: sha.to_string(),
        short_sha: sha.chars().take(7).collect(),
        parent_shas: parents.iter().map(|s| (*s).to_string()).collect(),
        summary: format!("commit {sha}"),
        body: String::new(),
        author_name: "Author".to_string(),
        author_email: "a@example.com".to_string(),
        author_timestamp: 1_700_000_000,
        committer_name: "Author".to_string(),
        committer_email: "a@example.com".to_string(),
        committer_timestamp: 1_700_000_000,
        co_authors: Vec::new(),
        tags: Vec::new(),
        refs: Vec::new(),
        is_unpushed: false,
    }
}

// ---------------------------------------------------------------------------
// Unit tests (no subprocesses)
// ---------------------------------------------------------------------------

#[test]
fn validate_ref_name_accepts_and_rejects() {
    let valid = [
        "main",
        "feat/foo-bar_1",
        "v1.0.0",
        "HEAD",
        "0123456789abcdef0123456789abcdef01234567",
        "origin/main",
    ];
    for name in valid {
        assert!(
            git_exec::validate_ref_name(name).is_ok(),
            "expected valid ref name: {name:?}"
        );
    }

    let invalid = [
        "",
        "   ",
        "-b",
        "--upload-pack=x",
        "a..b",
        "a@{0}",
        "a//b",
        ".hidden",
        "foo.lock",
        "foo/",
        "a:b",
        "a~1",
        "a^2",
        "@",
        "a\x00b",
    ];
    for name in invalid {
        assert!(
            git_exec::validate_ref_name(name).is_err(),
            "expected invalid ref name: {name:?}"
        );
    }
}

#[test]
fn parse_github_remote_variants() {
    assert_eq!(
        git_exec::parse_github_remote("https://github.com/o/r.git"),
        RepoHost::GitHub {
            owner: "o".to_string(),
            name: "r".to_string(),
            enterprise_host: None,
        }
    );
    assert_eq!(
        git_exec::parse_github_remote("http://ghe.local/o/r"),
        RepoHost::GitHub {
            owner: "o".to_string(),
            name: "r".to_string(),
            enterprise_host: Some("ghe.local".to_string()),
        }
    );
    assert_eq!(
        git_exec::parse_github_remote("ssh://git@github.com/o/r.git"),
        RepoHost::GitHub {
            owner: "o".to_string(),
            name: "r".to_string(),
            enterprise_host: None,
        }
    );
    assert_eq!(
        git_exec::parse_github_remote("git@github.com:o/r.git"),
        RepoHost::GitHub {
            owner: "o".to_string(),
            name: "r".to_string(),
            enterprise_host: None,
        }
    );
    // Paths that are not valid owner/repo URLs fall back to RepoHost::Other.
    assert_eq!(
        git_exec::parse_github_remote("file:///tmp/some/local/repo"),
        RepoHost::Other
    );
    assert_eq!(
        git_exec::parse_github_remote("/local/path/repo"),
        RepoHost::Other
    );
    assert_eq!(
        git_exec::parse_github_remote("https://example.com/a/b/c"),
        RepoHost::Other
    );
}

#[test]
fn parse_git_progress_line_percentages() {
    let (title, frac) = git_exec::parse_git_progress_line("Receiving objects:  45% (12/27)")
        .expect("progress line should parse");
    assert_eq!(title, "Receiving objects");
    let frac = frac.expect("percentage expected");
    assert!((frac - 0.45).abs() < 1e-4, "got {frac}");

    let (title, frac) =
        git_exec::parse_git_progress_line("remote: Compressing objects: 100% (10/10), done.")
            .expect("remote progress line should parse");
    assert_eq!(title, "Compressing objects");
    assert_eq!(frac, Some(1.0));

    let (title, frac) = git_exec::parse_git_progress_line("Enumerating objects: 42")
        .expect("indeterminate count line should parse");
    assert_eq!(title, "Enumerating objects: 42");
    assert_eq!(frac, None);

    assert_eq!(git_exec::parse_git_progress_line("plain message"), None);
    assert_eq!(git_exec::parse_git_progress_line(": 50%"), None);
}

#[test]
fn parse_porcelain_v2_z_headers_and_entries() {
    let mut bytes = Vec::new();
    let push = |buf: &mut Vec<u8>, s: &str| {
        buf.extend_from_slice(s.as_bytes());
        buf.push(0);
    };
    push(
        &mut bytes,
        "# branch.oid abcdef1234567890abcdef1234567890abcdef12",
    );
    push(&mut bytes, "# branch.head main");
    push(&mut bytes, "# branch.upstream origin/main");
    push(&mut bytes, "# branch.ab +3 -2");
    push(
        &mut bytes,
        "1 .M N... 100644 100644 100644 1111111 2222222 modified.txt",
    );
    push(
        &mut bytes,
        "2 R. N... 100644 100644 100644 1111111 1111111 R100 new name.txt",
    );
    push(&mut bytes, "old name.txt");
    push(
        &mut bytes,
        "u UU N... 100644 100644 100644 100644 1111111 2222222 3333333 conflict.txt",
    );
    push(&mut bytes, "? untracked.txt");

    let parsed = status::parse_porcelain_v2_z(&bytes, Path::new("/repo"));
    assert_eq!(
        parsed.head_sha.as_deref(),
        Some("abcdef1234567890abcdef1234567890abcdef12")
    );
    assert_eq!(parsed.current_branch.as_deref(), Some("main"));
    assert_eq!(parsed.upstream.as_deref(), Some("origin/main"));
    assert_eq!(parsed.ahead_behind.ahead, 3);
    assert_eq!(parsed.ahead_behind.behind, 2);
    assert!(!parsed.is_detached);
    assert!(!parsed.is_unborn);

    let find = |p: &str| {
        parsed
            .files
            .iter()
            .find(|f| f.path == p)
            .expect("file missing")
    };

    let modified = find("modified.txt");
    assert_eq!(modified.status, FileStatusKind::Modified);
    assert_eq!(modified.staged_status, None);
    assert_eq!(modified.unstaged_status, Some('M'));

    let renamed = find("new name.txt");
    assert_eq!(renamed.status, FileStatusKind::Renamed);
    assert_eq!(renamed.old_path.as_deref(), Some("old name.txt"));
    assert_eq!(renamed.staged_status, Some('R'));
    assert_eq!(renamed.unstaged_status, None);

    let conflict = find("conflict.txt");
    assert_eq!(conflict.status, FileStatusKind::Conflicted);
    assert_eq!(conflict.staged_status, Some('U'));
    assert_eq!(conflict.unstaged_status, Some('U'));

    let untracked = find("untracked.txt");
    assert_eq!(untracked.status, FileStatusKind::Untracked);
}

#[test]
fn parse_unified_diff_and_eof_expand_flags() {
    let raw = "\
diff --git a/file.txt b/file.txt
--- a/file.txt
+++ b/file.txt
@@ -5,3 +5,4 @@ fn example()
 line5
-line6
+line6_mod
+line6_extra
 line7
";
    let d_no_eof = diff::parse_unified_diff(raw, "file.txt", None, FileStatusKind::Modified);
    assert_eq!(d_no_eof.additions, 2);
    assert_eq!(d_no_eof.deletions, 1);
    let FileDiffKind::Text { hunks, .. } = &d_no_eof.kind else {
        panic!("expected text diff");
    };
    assert_eq!(hunks.len(), 1);
    let h = &hunks[0];
    assert!(h.can_expand_up);
    assert!(!h.can_expand_down);
    assert_eq!(h.lines.len(), 5);
    assert_eq!(h.lines[0].kind, DiffLineKind::Context);
    assert_eq!(
        (h.lines[0].old_line, h.lines[0].new_line),
        (Some(5), Some(5))
    );
    assert_eq!(h.lines[1].kind, DiffLineKind::Removed);
    assert_eq!((h.lines[1].old_line, h.lines[1].new_line), (Some(6), None));
    assert_eq!(h.lines[2].kind, DiffLineKind::Added);
    assert_eq!((h.lines[2].old_line, h.lines[2].new_line), (None, Some(6)));
    assert_eq!(h.lines[3].kind, DiffLineKind::Added);
    assert_eq!((h.lines[3].old_line, h.lines[3].new_line), (None, Some(7)));
    assert_eq!(h.lines[4].kind, DiffLineKind::Context);
    assert_eq!(
        (h.lines[4].old_line, h.lines[4].new_line),
        (Some(7), Some(8))
    );

    // With more lines after line 8, can_expand_down is true.
    let d_more = diff::parse_unified_diff_with_eof(
        raw,
        "file.txt",
        None,
        FileStatusKind::Modified,
        Some(20),
    );
    let FileDiffKind::Text { hunks, .. } = &d_more.kind else {
        panic!("expected text diff");
    };
    assert!(hunks[0].can_expand_down);

    // Exactly at EOF (new_start=5, new_count=4 -> hunk ends at line 8).
    let d_at_eof =
        diff::parse_unified_diff_with_eof(raw, "file.txt", None, FileStatusKind::Modified, Some(8));
    let FileDiffKind::Text { hunks, .. } = &d_at_eof.kind else {
        panic!("expected text diff");
    };
    assert!(!hunks[0].can_expand_down);
}

#[test]
fn build_partial_patch_subset_quoting_and_delete() {
    let raw = "\
diff --git a/f.txt b/f.txt
--- a/f.txt
+++ b/f.txt
@@ -1,2 +1,4 @@
 keep
+first
+second
 end
";
    let parsed = diff::parse_unified_diff(raw, "f.txt", None, FileStatusKind::Modified);
    let mut selected = BTreeSet::new();
    selected.insert(1); // "+first"
    let patch = diff::build_partial_patch(&parsed, &LineSelection::Partial(selected), false)
        .expect("partial patch");
    assert!(patch.contains("+first\n"));
    assert!(!patch.contains("+second\n"));
    assert!(patch.contains(" keep\n"));
    assert!(patch.contains(" end\n"));

    // Path containing spaces and quotes must be quoted in headers.
    let special_path = "dir/my \"quoted\" file.txt";
    let quoted_diff = diff::parse_unified_diff(raw, special_path, None, FileStatusKind::Modified);
    let quoted_patch =
        diff::build_partial_patch(&quoted_diff, &LineSelection::All, false).expect("quoted patch");
    assert!(quoted_patch.contains("\"a/dir/my \\\"quoted\\\" file.txt\""));
    assert!(quoted_patch.contains("\"b/dir/my \\\"quoted\\\" file.txt\""));

    // Deleted file with LineSelection::All emits deleted file mode and +++ /dev/null.
    let del_raw = "\
diff --git a/gone.txt b/gone.txt
deleted file mode 100755
--- a/gone.txt
+++ /dev/null
@@ -1,2 +0,0 @@
-line1
-line2
";
    let del_diff = diff::parse_unified_diff(del_raw, "gone.txt", None, FileStatusKind::Deleted);
    let del_patch =
        diff::build_partial_patch(&del_diff, &LineSelection::All, false).expect("delete patch");
    assert!(del_patch.contains("deleted file mode 100755\n"));
    assert!(del_patch.contains("+++ /dev/null\n"));
    assert!(del_patch.contains("@@ -1,2 +0,0 @@\n"));
}

#[test]
fn compute_commit_graph_linear_merge_and_branching() {
    // Linear: c3 -> c2 -> c1
    let linear = [
        make_commit("c3", &["c2"]),
        make_commit("c2", &["c1"]),
        make_commit("c1", &[]),
    ];
    let rows = history::compute_commit_graph(&linear);
    assert_eq!(rows.len(), 3);
    for row in &rows {
        assert_eq!(row.lane, 0);
        assert_eq!(row.width_lanes, 1);
        assert!(!row.is_merge);
    }

    // Merge commit: m -> (p1, p2), then p1 -> base, p2 -> base, base
    let merged = [
        make_commit("m", &["p1", "p2"]),
        make_commit("p1", &["base"]),
        make_commit("p2", &["base"]),
        make_commit("base", &[]),
    ];
    let rows = history::compute_commit_graph(&merged);
    assert_eq!(rows.len(), 4);
    assert!(rows[0].is_merge);
    assert_eq!(rows[0].lane, 0);
    assert_eq!(rows[0].width_lanes, 2);
    assert_eq!(rows[1].lane, 0);
    assert_eq!(rows[2].lane, 1);
    // Both parents converge back onto base in lane 0.
    assert_eq!(rows[3].lane, 0);
}

#[test]
fn line_selection_toggle_range_and_normalize() {
    let all = [1, 2, 4];
    assert_eq!(
        LineSelection::normalize(BTreeSet::new(), &all),
        LineSelection::None
    );
    assert_eq!(
        LineSelection::normalize(BTreeSet::from([1, 2, 4]), &all),
        LineSelection::All
    );
    assert_eq!(
        LineSelection::normalize(BTreeSet::from([1, 4]), &all),
        LineSelection::Partial(BTreeSet::from([1, 4]))
    );

    let mut sel = LineSelection::All;
    sel.toggle_line(2, &all);
    assert_eq!(sel, LineSelection::Partial(BTreeSet::from([1, 4])));
    sel.toggle_line(2, &all);
    assert_eq!(sel, LineSelection::All);

    sel.set_range(&[1, 2, 4], false, &all);
    assert_eq!(sel, LineSelection::None);
    sel.set_range(&[1, 4], true, &all);
    assert_eq!(sel, LineSelection::Partial(BTreeSet::from([1, 4])));
    sel.set_range(&[2], true, &all);
    assert_eq!(sel, LineSelection::All);
}

#[test]
fn serde_backwards_compat_default_fields() {
    let prefs_json = serde_json::json!({
        "theme": "Dark",
        "diff_mode": "Unified",
        "hide_whitespace_changes": false,
        "hide_whitespace_history": false,
        "show_diff_checkmarks": true,
        "prefer_absolute_dates": false,
        "confirm_discard_changes": true,
        "confirm_discard_changes_permanently": true,
        "confirm_force_push": true,
        "confirm_undo_commit": false,
        "confirm_branch_delete": true,
        "confirm_stash_overwrite": true,
        "confirm_repo_removal": true,
        "background_fetch_enabled": true,
        "background_fetch_interval_secs": 300,
        "selected_editor_id": "cursor",
        "selected_shell_id": "terminal",
        "default_branch_name": "main",
        "git_user_name": "",
        "git_user_email": "",
        "clone_base_dir": "/tmp",
        "sidebar_width": 260,
        "commit_files_width": 240,
        "repo_prefs": {}
    });
    let prefs: AppPrefs = serde_json::from_value(prefs_json).expect("deserialize AppPrefs");
    assert!(prefs.show_commit_graph);
    assert!(!prefs.changes_tree_view);
    assert!(!prefs.history_tree_view);
    assert!(!prefs.history_all_branches);
    assert!(!prefs.diff_wrap_lines);
    assert_eq!(prefs.window_width, None);
    assert_eq!(prefs.window_height, None);
    assert_eq!(prefs.opencode_model, DEFAULT_OPENCODE_MODEL);

    let commit_json = serde_json::json!({
        "sha": "abc",
        "short_sha": "abc",
        "parent_shas": [],
        "summary": "init",
        "body": "",
        "author_name": "A",
        "author_email": "a@example.com",
        "author_timestamp": 0,
        "committer_name": "A",
        "committer_email": "a@example.com",
        "committer_timestamp": 0,
        "co_authors": [],
        "tags": [],
        "is_unpushed": false
    });
    let commit: Commit = serde_json::from_value(commit_json).expect("deserialize Commit");
    assert!(commit.refs.is_empty());

    let stash_json = serde_json::json!({
        "index": 0,
        "ref_name": "stash@{0}",
        "branch_name": "main",
        "message": "wip",
        "timestamp": 0,
        "files": []
    });
    let stash: StashEntry = serde_json::from_value(stash_json).expect("deserialize StashEntry");
    assert!(!stash.files_loaded);

    let repo_json = serde_json::json!({
        "id": "/tmp/repo",
        "path": "/tmp/repo",
        "name": "repo",
        "alias": null,
        "host": { "GitHub": { "owner": "o", "name": "r", "enterprise_host": null } },
        "remote_url": "https://github.com/o/r.git",
        "is_private": false,
        "is_fork": false,
        "parent_full_name": null,
        "fork_behavior": "ContributeToParent",
        "default_branch": "main",
        "missing": false,
        "last_opened_epoch": 0,
        "last_fetched_epoch": null
    });
    let repo: Repository = serde_json::from_value(repo_json).expect("deserialize Repository");
    assert_eq!(repo.origin_mirror_status, None);
    assert!(!repo.is_origin());

    let account_json = serde_json::json!({
        "id": "1",
        "login": "octocat",
        "name": "Octo Cat",
        "email": "octo@example.com",
        "endpoint": "https://api.github.com",
        "avatar_url": null,
        "is_enterprise": false
    });
    let account: GitAccount = serde_json::from_value(account_json).expect("deserialize GitAccount");
    assert_eq!(account.forge, ForgeKind::default());
    assert!(!account.is_origin());

    let pr_json = serde_json::json!({
        "number": 42,
        "title": "PR title",
        "body": "",
        "author_login": "octocat",
        "head_ref": "feat",
        "head_sha": "deadbeef",
        "head_repo_clone_url": null,
        "base_ref": "main",
        "draft": false,
        "html_url": "https://github.com/o/r/pull/42",
        "updated_at": "2026-01-01T00:00:00Z",
        "ci_status": null,
        "checks": []
    });
    let pr: PullRequest = serde_json::from_value(pr_json).expect("deserialize PullRequest");
    assert_eq!(pr.stack_parent_number, None);

    let check_json = serde_json::json!({
        "id": 7,
        "name": "ci",
        "app_name": "GitHub Actions",
        "status": "Success",
        "conclusion": "success",
        "details_url": null,
        "duration_secs": 12,
        "workflow_run_id": 99
    });
    let check: CheckRun = serde_json::from_value(check_json).expect("deserialize CheckRun");
    assert_eq!(check.external_id, None);
    assert!(!check.is_rerequestable);
}

#[test]
fn origin_host_and_remote_parsing() {
    for host in [
        "origin.cursor.com",
        "ORIGIN.CURSOR.COM",
        "origin-staging.cursor.com",
        "origin-test.cursor.com",
        "us.origin.cursor.com",
        "dev.origin-staging.cursor.com",
        "eu.origin-test.cursor.com",
    ] {
        assert!(
            git_exec::is_origin_host(host),
            "expected origin host: {host}"
        );
    }
    for host in [
        "github.com",
        "cursor.com",
        "notorigin.cursor.com",
        "origin.cursor.com.evil.example",
    ] {
        assert!(
            !git_exec::is_origin_host(host),
            "expected non-origin host: {host}"
        );
    }

    let cases = [
        (
            "https://origin.cursor.com/acme/widget.git",
            "acme",
            "widget",
            "origin.cursor.com",
        ),
        (
            "https://origin.cursor.com/git/acme/widget.git",
            "acme",
            "widget",
            "origin.cursor.com",
        ),
        (
            "https://origin.cursor.com/acme/widget.git/local",
            "acme",
            "widget",
            "origin.cursor.com",
        ),
        (
            "https://origin.cursor.com/git/acme/widget.git/local/",
            "acme",
            "widget",
            "origin.cursor.com",
        ),
        (
            "git@origin.cursor.com:acme/widget.git",
            "acme",
            "widget",
            "origin.cursor.com",
        ),
        (
            "ssh://git@origin.cursor.com/acme/widget.git",
            "acme",
            "widget",
            "origin.cursor.com",
        ),
        (
            "https://ORIGIN-STAGING.CURSOR.COM/team/app.git",
            "team",
            "app",
            "origin-staging.cursor.com",
        ),
    ];
    for (url, owner, name, host) in cases {
        assert_eq!(
            git_exec::parse_github_remote(url),
            RepoHost::Origin {
                owner: owner.to_string(),
                name: name.to_string(),
                host: host.to_string(),
            },
            "url: {url}"
        );
    }
}

#[test]
fn forge_web_urls_for_host() {
    let origin = RepoHost::Origin {
        owner: "acme".to_string(),
        name: "widget".to_string(),
        host: "origin.cursor.com".to_string(),
    };
    assert_eq!(
        github_links::web_repo_url_for_host(&origin).as_deref(),
        Some("https://cursor.com/codebase/acme/widget")
    );
    assert_eq!(
        github_links::web_commit_url_for_host(&origin, "abc123").as_deref(),
        Some("https://cursor.com/codebase/acme/widget/commit/abc123")
    );
    assert_eq!(
        github_links::web_compare_url_for_host(&origin, "feat", Some("main")).as_deref(),
        Some("https://cursor.com/codebase/acme/widget/compare/main...feat")
    );
    assert_eq!(github_links::web_new_issue_url_for_host(&origin), None);

    let gh = RepoHost::GitHub {
        owner: "acme".to_string(),
        name: "widget".to_string(),
        enterprise_host: None,
    };
    assert_eq!(
        github_links::web_repo_url_for_host(&gh).as_deref(),
        Some("https://github.com/acme/widget")
    );
    assert_eq!(
        github_links::web_commit_url_for_host(&gh, "abc123").as_deref(),
        Some("https://github.com/acme/widget/commit/abc123")
    );
    assert_eq!(
        github_links::web_compare_url_for_host(&gh, "feat", Some("main")).as_deref(),
        Some("https://github.com/acme/widget/compare/main...feat")
    );
    assert_eq!(
        github_links::web_new_issue_url_for_host(&gh).as_deref(),
        Some("https://github.com/acme/widget/issues/new")
    );

    assert_eq!(github_links::web_repo_url_for_host(&RepoHost::Other), None);
    assert_eq!(
        github_links::web_new_issue_url_for_host(&RepoHost::Other),
        None
    );
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn origin_parse_pulls_and_check_runs() {
    let pulls_json = r#"{
        "pullRequests": [
            {
                "id": "pr_17",
                "number": "17",
                "state": "open",
                "draft": true,
                "title": "Stacked PR",
                "body": "Body text",
                "head": { "ref": "feat/part-2", "sha": "aaa111" },
                "base": { "ref": "feat/part-1", "sha": "bbb222" },
                "author": { "user": { "handle": "alice", "displayName": "Alice", "email": "alice@example.com" } },
                "updatedAt": "2026-12-01T12:00:00Z",
                "webUrl": "https://cursor.com/codebase/acme/widget/pull/17",
                "stack": { "id": "stk_1", "parentPullRequest": { "id": "pr_16", "number": "16" } }
            },
            {
                "id": "pr_18",
                "number": 18,
                "title": "Bot PR",
                "head": { "ref": "bot/bump", "sha": "ccc333" },
                "base": { "ref": "main", "sha": "ddd444" },
                "author": { "app": { "displayName": "Cursor Bot" } },
                "updatedAt": "2026-12-02T12:00:00Z"
            },
            {
                "id": "pr_19",
                "number": "19",
                "title": "Service account PR",
                "head": { "ref": "ci/fix", "sha": "eee555" },
                "base": { "ref": "main", "sha": "fff666" },
                "author": { "serviceAccount": { "displayName": "CI Service" } },
                "updatedAt": "2026-12-03T12:00:00Z"
            }
        ]
    }"#;

    let pulls = crate::git::origin::parse_pulls_json("acme", "widget", pulls_json)
        .expect("parse origin pulls");
    assert_eq!(pulls.len(), 3);
    assert_eq!(pulls[0].number, 17);
    assert!(pulls[0].draft);
    assert_eq!(pulls[0].author_login, "alice");
    assert_eq!(pulls[0].stack_parent_number, Some(16));
    assert_eq!(
        pulls[0].html_url,
        "https://cursor.com/codebase/acme/widget/pull/17"
    );

    assert_eq!(pulls[1].number, 18);
    assert_eq!(pulls[1].author_login, "Cursor Bot");
    assert_eq!(pulls[1].stack_parent_number, None);
    assert_eq!(
        pulls[1].html_url,
        "https://cursor.com/codebase/acme/widget/pull/18"
    );

    assert_eq!(pulls[2].number, 19);
    assert_eq!(pulls[2].author_login, "CI Service");

    let checks_json = r#"{
        "checkRuns": [
            {
                "id": "cr_rerequested",
                "name": "build",
                "status": "rerequested",
                "conclusion": "failure",
                "isRerequestable": true,
                "actor": { "app": { "displayName": "Origin Actions" } }
            },
            {
                "id": "cr_failing",
                "name": "lint",
                "status": "failing",
                "conclusion": "success",
                "isRerequestable": false
            },
            {
                "id": "cr_timeout",
                "name": "e2e",
                "status": "completed",
                "conclusion": "timed_out",
                "startedAt": "2026-12-01T12:00:00Z",
                "completedAt": "2026-12-01T12:02:30Z",
                "isRerequestable": true,
                "actor": { "user": { "displayName": "Alice" } }
            }
        ]
    }"#;

    let checks =
        crate::git::origin::parse_check_runs_json(checks_json).expect("parse origin checks");
    assert_eq!(checks.len(), 3);

    assert_eq!(checks[0].status, CheckStatus::Pending);
    assert_eq!(checks[0].conclusion, None);
    assert_eq!(checks[0].external_id.as_deref(), Some("cr_rerequested"));
    assert!(checks[0].is_rerequestable);
    assert_eq!(checks[0].app_name, "Origin Actions");

    assert_eq!(checks[1].status, CheckStatus::Pending);
    assert_eq!(checks[1].conclusion, None);
    assert_eq!(checks[1].app_name, "Origin CI");

    assert_eq!(checks[2].status, CheckStatus::Failure);
    assert_eq!(checks[2].conclusion.as_deref(), Some("timed_out"));
    assert_eq!(checks[2].duration_secs, Some(150));
    assert!(checks[2].is_rerequestable);
    assert_eq!(checks[2].app_name, "Alice");
    assert_eq!(checks[2].workflow_run_id, None);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn opencode_parse_model_ref() {
    use crate::git::opencode::{ModelRef, format_model_ref, parse_model_ref};

    assert_eq!(
        parse_model_ref("opencode/deepseek-v4.1-flash-ultra-fast#low"),
        Some(ModelRef {
            provider_id: "opencode".into(),
            id: "deepseek-v4.1-flash-ultra-fast".into(),
            variant: Some("low".into()),
        })
    );
    assert_eq!(
        parse_model_ref(
            "console-fireworks-ai/accounts/fireworks/routers/deepseek-flash-latest#low"
        ),
        Some(ModelRef {
            provider_id: "console-fireworks-ai".into(),
            id: "accounts/fireworks/routers/deepseek-flash-latest".into(),
            variant: Some("low".into()),
        })
    );
    assert_eq!(
        parse_model_ref("console-fireworks-ai/accounts/fireworks/routers/deepseek-flash-latest"),
        Some(ModelRef {
            provider_id: "console-fireworks-ai".into(),
            id: "accounts/fireworks/routers/deepseek-flash-latest".into(),
            variant: None,
        })
    );
    assert_eq!(
        parse_model_ref("opencode/gpt-5#"),
        Some(ModelRef {
            provider_id: "opencode".into(),
            id: "gpt-5".into(),
            variant: None,
        })
    );
    assert_eq!(parse_model_ref("deepseek-only"), None);
    assert_eq!(parse_model_ref("/model-id"), None);
    assert_eq!(parse_model_ref("opencode/"), None);
    assert_eq!(parse_model_ref("opencode/#low"), None);
    assert_eq!(
        format_model_ref("opencode", "deepseek-v4.1-flash-ultra-fast", Some("low")),
        "opencode/deepseek-v4.1-flash-ultra-fast#low"
    );
    assert_eq!(
        format_model_ref("opencode", "gpt-5", None),
        "opencode/gpt-5"
    );
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn opencode_parse_commit_message_cases() {
    use crate::git::opencode::parse_commit_message;

    let single = parse_commit_message("Add model picker in settings.").expect("single line");
    assert_eq!(single.summary, "Add model picker in settings");
    assert_eq!(single.description, "");

    let with_body = parse_commit_message(
        "Refine diff truncation\n\n- Cut on UTF-8 char boundaries\n- Omit lockfile contents\n",
    )
    .expect("summary with body");
    assert_eq!(with_body.summary, "Refine diff truncation");
    assert_eq!(
        with_body.description,
        "- Cut on UTF-8 char boundaries\n- Omit lockfile contents"
    );

    let fenced =
        parse_commit_message("```\nFix crash on empty diff.\n\nGuard against zero hunks.\n```")
            .expect("fenced block");
    assert_eq!(fenced.summary, "Fix crash on empty diff");
    assert_eq!(fenced.description, "Guard against zero hunks.");

    let prefixed = parse_commit_message(
        "Summary: \"Handle rename patches.\"\n\nDescription: Pass both old and new paths.",
    )
    .expect("prefixed output");
    assert_eq!(prefixed.summary, "Handle rename patches");
    assert_eq!(prefixed.description, "Pass both old and new paths.");

    assert!(parse_commit_message("   \n\n  ").is_err());
    assert!(parse_commit_message("Summary: \"\"").is_err());
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn opencode_parse_models_json_filters_dedups_and_sorts() {
    use crate::git::opencode::parse_models_json;

    let json = r#"{
        "location": {},
        "data": [
            { "id": "zeta", "providerID": "anthropic", "type": "chat", "name": "Zeta", "enabled": true },
            { "id": "deepseek-chat", "providerID": "anthropic", "type": "chat", "name": "DeepSeek Chat", "enabled": true },
            { "id": "img-1", "providerID": "opencode", "type": "image", "name": "Image Model", "enabled": true },
            { "id": "off-1", "providerID": "opencode", "type": "chat", "name": "Disabled", "enabled": false },
            { "id": "alpha", "providerID": "opencode", "type": "chat", "name": "Alpha", "enabled": true },
            { "id": "deepseek-v4.1-flash-free", "providerID": "opencode", "type": "chat", "name": "DeepSeek V4.1 Flash Free", "enabled": true },
            { "id": "deepseek-v4.1-flash-ultra-fast", "providerID": "opencode", "type": "chat", "name": "DeepSeek V4.1 Flash Ultra Fast", "enabled": true, "variants": [{ "id": "low" }, { "id": "high" }] },
            { "id": "deepseek-v4.1-flash-ultra-fast", "providerID": "opencode", "type": "chat", "name": "Duplicate", "enabled": true },
            { "id": "go-other", "providerID": "opencode-go", "type": "chat", "name": "Go Other", "enabled": true },
            { "id": "go-deepseek", "providerID": "opencode-go", "type": "chat", "name": "Go DeepSeek", "enabled": true }
        ]
    }"#;

    let models = parse_models_json(json).expect("parse models json");
    let keys: Vec<String> = models.iter().map(|m| m.key()).collect();
    assert_eq!(
        keys,
        vec![
            "opencode/deepseek-v4.1-flash-ultra-fast",
            "opencode/deepseek-v4.1-flash-free",
            "opencode/alpha",
            "opencode-go/go-deepseek",
            "opencode-go/go-other",
            "anthropic/deepseek-chat",
            "anthropic/zeta",
        ]
    );
    assert_eq!(models[0].variants, vec!["low", "high"]);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn opencode_is_lockfile_detection() {
    use crate::git::opencode::is_lockfile;

    assert!(is_lockfile("apps/graft/Cargo.lock"));
    assert!(is_lockfile("pnpm-lock.yaml"));
    assert!(is_lockfile("web/package-lock.json"));
    assert!(is_lockfile("go.sum"));
    assert!(!is_lockfile("src/main.rs"));
    assert!(!is_lockfile("Cargo.toml"));
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn opencode_prefs_default_model() {
    let prefs = AppPrefs::default();
    assert_eq!(prefs.opencode_model, DEFAULT_OPENCODE_MODEL);
}

#[test]
fn validate_ref_name_rejects_component_dot_lock_and_space() {
    let invalid = [
        "a/.hidden/b",
        "a/foo.lock/b",
        "refs/.foo",
        "has space",
        "a\tb",
        "a/b.lock/c",
    ];
    for name in invalid {
        assert!(
            git_exec::validate_ref_name(name).is_err(),
            "expected invalid ref name: {name:?}"
        );
    }
    assert!(
        git_exec::validate_ref_name("feat/a.b-c_1").is_ok(),
        "expected valid ref name"
    );
}

#[test]
fn redact_text_and_arg_list_scrub_secrets() {
    let clean = git_exec::redact_text("plain git output without secrets");
    assert!(matches!(
        clean,
        Cow::Borrowed("plain git output without secrets")
    ));

    assert_eq!(
        git_exec::redact_text("https://alice:s3cr3t@github.com/org/repo.git"),
        "https://<redacted>@github.com/org/repo.git"
    );
    assert_eq!(
        git_exec::redact_text("http://token@example.com/org/repo.git"),
        "http://<redacted>@example.com/org/repo.git"
    );
    assert_eq!(
        git_exec::redact_text("ssh://git@example.com/org/repo.git"),
        "ssh://<redacted>@example.com/org/repo.git"
    );

    assert_eq!(
        git_exec::redact_text("Authorization: Basic dXNlcjpwYXNz"),
        "Authorization: <redacted>"
    );
    assert_eq!(
        git_exec::redact_text("Authorization: Bearer tok_header_123\ndone"),
        "Authorization: <redacted>\ndone"
    );
    assert_eq!(
        git_exec::redact_text("rejected Bearer tok_inline_456; retry"),
        "rejected Bearer <redacted>; retry"
    );

    assert_eq!(
        git_exec::arg_list(&[
            "-c",
            "http.extraHeader",
            "Authorization: Basic xyz",
            "fetch"
        ]),
        ["-c", "<redacted>", "<redacted>", "fetch"]
    );
    assert_eq!(
        git_exec::arg_list(&["fetch", "--token", "ghp_secret123", "origin"]),
        ["fetch", "<redacted>", "<redacted>", "origin"]
    );
}

#[test]
fn github_links_normalize_enterprise_host_and_encode_segments() {
    assert_eq!(
        github_links::web_repo_url(
            "my org",
            "repo%1?a#b",
            Some("  HTTPS://http://ghe.example.com/// "),
        ),
        "https://ghe.example.com/my%20org/repo%251%3Fa%23b"
    );
    assert_eq!(
        github_links::web_repo_url("acme", "widget", Some("HTTP://HTTPS://")),
        "https://github.com/acme/widget"
    );
    assert_eq!(
        github_links::web_compare_url(
            "acme",
            "widget",
            "feat/a b?c#d%e",
            Some("release/1.0 #2"),
            Some("HTTPS://ghe.example.com/"),
        ),
        "https://ghe.example.com/acme/widget/compare/release/1.0%20%232...feat/a%20b%3Fc%23d%25e"
    );
    assert_eq!(
        github_links::web_new_issue_url("acme", "my repo", Some("http://HTTP://ghe.example.com/")),
        "https://ghe.example.com/acme/my%20repo/issues/new"
    );
    assert_eq!(
        github_links::origin_web_compare_url("acme", "widget", "feat/a b?c#d%e", Some("main/1 2")),
        "https://cursor.com/codebase/acme/widget/compare/main/1%202...feat/a%20b%3Fc%23d%25e"
    );
    assert_eq!(
        github_links::origin_web_compare_url("acme", "widget", "feat/x y", None),
        "https://cursor.com/codebase/acme/widget/compare/feat/x%20y"
    );
    assert_eq!(
        github_links::origin_web_compare_url("acme", "widget", "", None),
        "https://cursor.com/codebase/acme/widget"
    );
}

#[test]
fn line_selection_normalize_drops_stale_indices() {
    let all = [2, 5];
    assert_eq!(
        LineSelection::normalize(BTreeSet::from([0, 1, 9]), &all),
        LineSelection::None
    );
    assert_eq!(
        LineSelection::normalize(BTreeSet::from([1, 2, 99]), &all),
        LineSelection::Partial(BTreeSet::from([2]))
    );
    assert_eq!(
        LineSelection::normalize(BTreeSet::from([2, 5, 10]), &all),
        LineSelection::All
    );
    assert_eq!(
        LineSelection::normalize(BTreeSet::from([0, 2]), &[]),
        LineSelection::None
    );
}

#[test]
fn build_partial_patch_new_mode_copied_and_eof_demotion() {
    let new_raw = "\
diff --git a/run.sh b/run.sh
new file mode 100755
--- /dev/null
+++ b/run.sh
@@ -0,0 +1,2 @@
+#!/bin/sh
+echo hi
";
    let new_diff = diff::parse_unified_diff(new_raw, "run.sh", None, FileStatusKind::New);
    let new_patch =
        diff::build_partial_patch(&new_diff, &LineSelection::All, false).expect("new file patch");
    assert!(new_patch.contains("new file mode 100755\n"));
    assert!(new_patch.contains("--- /dev/null\n"));
    assert!(new_patch.contains("+++ b/run.sh\n"));
    assert!(new_patch.contains("@@ -0,0 +1,2 @@\n"));

    let copy_raw = "\
diff --git a/src.txt b/dst.txt
similarity index 90%
copy from src.txt
copy to dst.txt
--- a/src.txt
+++ b/dst.txt
@@ -1,2 +1,3 @@
 same
+extra
 end
";
    let copy_diff = diff::parse_unified_diff(
        copy_raw,
        "dst.txt",
        Some("src.txt".to_string()),
        FileStatusKind::Copied,
    );
    for invert in [false, true] {
        let patch = diff::build_partial_patch(&copy_diff, &LineSelection::All, invert)
            .expect("copied file patch");
        assert!(patch.starts_with("diff --git a/dst.txt b/dst.txt\n"));
        assert!(patch.contains("--- a/dst.txt\n"));
        assert!(patch.contains("+++ b/dst.txt\n"));
        assert!(!patch.contains("src.txt"));
    }

    let eof_raw = "\
diff --git a/eof.txt b/eof.txt
--- a/eof.txt
+++ b/eof.txt
@@ -1,1 +1,1 @@
-old
\\ No newline at end of file
+new
";
    let eof_diff = diff::parse_unified_diff(eof_raw, "eof.txt", None, FileStatusKind::Modified);
    // flat_index 0 is "-old" (no_newline), flat_index 1 is "+new".
    let eof_patch = diff::build_partial_patch(
        &eof_diff,
        &LineSelection::Partial(BTreeSet::from([1])),
        false,
    )
    .expect("eof demotion patch");
    assert!(
        eof_patch.contains("@@ -1,1 +1,2 @@\n-old\n\\ No newline at end of file\n+old\n+new\n"),
        "unexpected eof demotion patch:\n{eof_patch}"
    );
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn opencode_parse_commit_message_multibyte_prefixes() {
    use crate::git::opencode::parse_commit_message;

    let cases = [
        ("İ: fix bug\n\nBody", "İ: fix bug", "Body"),
        ("ßummary: test", "ßummary: test", ""),
        ("Title\n\nİdescription: body", "Title", "İdescription: body"),
        ("Title\n\n日本語 body", "Title", "日本語 body"),
    ];
    for (raw, expected_summary, expected_description) in cases {
        let parsed = parse_commit_message(raw).expect("multibyte commit message should parse");
        assert_eq!(parsed.summary, expected_summary);
        assert_eq!(parsed.description, expected_description);
    }
}

#[test]
fn validate_relative_path_normalizes_and_rejects_escapes() {
    assert_eq!(
        commit_ops::validate_relative_path("./sub/file.txt").expect("valid relative path"),
        PathBuf::from("sub/file.txt")
    );
    for invalid in ["", ".", "..", "../outside", "a/../b", "/etc/passwd"] {
        let res = commit_ops::validate_relative_path(invalid);
        assert!(
            matches!(res, Err(GitError::InvalidInput(_))),
            "expected InvalidInput for {invalid:?}, got {res:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// Integration tests (isolated temporary git repositories)
// ---------------------------------------------------------------------------

#[test]
fn init_commit_amend_undo() {
    let repo = TempRepo::new("init-commit-amend-undo");
    repo.write("hello.txt", "hello\n");

    let st = status::read_status(repo.path()).expect("read status");
    assert!(st.is_unborn);
    assert_eq!(st.files.len(), 1);
    assert_eq!(st.files[0].path, "hello.txt");

    let first = commit_ops::create_commit(
        repo.path(),
        &CommitRequest {
            summary: "Initial commit".to_string(),
            description: String::new(),
            co_authors: Vec::new(),
            amend: false,
            files: st.files,
        },
    )
    .expect("first commit");

    let commits = history::read_commits(repo.path(), None, 0, 10, None).expect("read commits");
    assert_eq!(commits.len(), 1);
    assert!(
        commits[0].refs.iter().any(|r| r.contains("main")),
        "expected HEAD/main in refs: {:?}",
        commits[0].refs
    );

    commit_ops::reword_commit(repo.path(), &first.sha, "Reworded initial", "body line")
        .expect("reword HEAD");
    let commits = history::read_commits(repo.path(), None, 0, 10, None).expect("read commits");
    assert_eq!(commits[0].summary, "Reworded initial");
    assert_eq!(commits[0].body, "body line");
    let root_sha = commits[0].sha.clone();

    repo.write("second.txt", "two\n");
    let st2 = status::read_status(repo.path()).expect("status 2");
    commit_ops::create_commit(
        repo.path(),
        &CommitRequest {
            summary: "Second commit".to_string(),
            description: String::new(),
            co_authors: Vec::new(),
            amend: false,
            files: st2.files,
        },
    )
    .expect("second commit");

    commit_ops::undo_last_commit(repo.path()).expect("undo second commit");
    let commits = history::read_commits(repo.path(), None, 0, 10, None).expect("after undo");
    assert_eq!(commits.len(), 1);
    assert_eq!(commits[0].sha, root_sha);

    // Detach HEAD at root commit and verify undo_last_commit returns Err.
    commit_ops::checkout_commit(repo.path(), &root_sha).expect("detach at root");
    let err = commit_ops::undo_last_commit(repo.path()).expect_err("undo detached root must fail");
    assert!(matches!(err, GitError::InvalidInput(_)), "got {err:?}");
}

#[test]
fn partial_staging_and_index_restore() {
    let repo = TempRepo::new("partial-staging");
    repo.write("notes.txt", "a\nb\nc\nd\ne\nf\ng\nh\n");
    let st = status::read_status(repo.path()).expect("status init");
    commit_ops::create_commit(
        repo.path(),
        &CommitRequest {
            summary: "base".to_string(),
            description: String::new(),
            co_authors: Vec::new(),
            amend: false,
            files: st.files,
        },
    )
    .expect("base commit");

    // Modify two separated sections so git produces two hunks.
    repo.write("notes.txt", "a_changed\nb\nc\nd\ne\nf\ng\nh_changed\n");
    let mut st = status::read_status(repo.path()).expect("status modified");
    let mut file = st.files.remove(0);
    let file_diff = diff::read_working_tree_diff(repo.path(), &file, false, 3, true)
        .expect("read working diff");
    let diffable = file_diff.diffable_line_indices();
    assert!(
        diffable.len() >= 4,
        "expected >=4 diffable lines, got {diffable:?}"
    );

    // Select only the first hunk's removed+added lines (a -> a_changed).
    let selected: BTreeSet<usize> = diffable.into_iter().take(2).collect();
    file.selection = LineSelection::Partial(selected);

    commit_ops::create_commit(
        repo.path(),
        &CommitRequest {
            summary: "first section only".to_string(),
            description: String::new(),
            co_authors: Vec::new(),
            amend: false,
            files: vec![file],
        },
    )
    .expect("partial commit");

    let head_content = repo.git(&["show", "HEAD:notes.txt"]);
    assert!(head_content.contains("a_changed"));
    assert!(!head_content.contains("h_changed"));

    let wt_content = repo.read("notes.txt");
    assert!(wt_content.contains("a_changed"));
    assert!(wt_content.contains("h_changed"));

    // Pre-stage a separate file, then fail create_commit with an empty summary.
    // The previously staged index entry must be restored.
    repo.write("staged.txt", "keep staged\n");
    repo.git(&["add", "staged.txt"]);
    repo.write("other.txt", "other\n");
    let other_file = FileChange {
        path: "other.txt".to_string(),
        old_path: None,
        status: FileStatusKind::Untracked,
        staged_status: None,
        unstaged_status: None,
        is_submodule: false,
        conflict_markers: 0,
        additions: 0,
        deletions: 0,
        selection: LineSelection::All,
    };

    let err = commit_ops::create_commit(
        repo.path(),
        &CommitRequest {
            summary: "   ".to_string(),
            description: String::new(),
            co_authors: Vec::new(),
            amend: false,
            files: vec![other_file],
        },
    )
    .expect_err("empty summary commit must fail");
    assert!(matches!(err, GitError::CommandFailed { .. }), "got {err:?}");

    let staged_names = repo.git(&["diff", "--cached", "--name-only"]);
    assert_eq!(staged_names, "staged.txt");
}

#[test]
fn cherry_pick_non_merge_and_merge() {
    let repo = TempRepo::new("cherry-pick");
    repo.write("base.txt", "base\n");
    repo.git(&["add", "."]);
    repo.git(&["commit", "-m", "base"]);

    branch_ops::create_branch(repo.path(), "feature", None).expect("create feature");
    repo.write("feat.txt", "feature line\n");
    repo.git(&["add", "feat.txt"]);
    repo.git(&["commit", "-m", "feat commit"]);
    let regular_sha = repo.git(&["rev-parse", "HEAD"]);

    // Also create a merge commit on another branch to cherry-pick with -m 1.
    branch_ops::create_branch(repo.path(), "sub", None).expect("create sub");
    repo.write("sub.txt", "sub line\n");
    repo.git(&["add", "sub.txt"]);
    repo.git(&["commit", "-m", "sub commit"]);

    branch_ops::switch_branch(repo.path(), "feature", false, false).expect("switch feature");
    repo.write("feat2.txt", "feat2\n");
    repo.git(&["add", "feat2.txt"]);
    repo.git(&["commit", "-m", "feat2 commit"]);
    repo.git(&["merge", "--no-ff", "sub", "-m", "merge sub into feature"]);
    let merge_sha = repo.git(&["rev-parse", "HEAD"]);

    // Cherry-pick the regular commit onto main (must NOT pass -m 1).
    commit_ops::cherry_pick_commits(repo.path(), "main", &[regular_sha])
        .expect("cherry-pick regular commit");
    assert_eq!(repo.read("feat.txt"), "feature line\n");

    // Cherry-pick the merge commit onto main (must pass -m 1 and succeed).
    commit_ops::cherry_pick_commits(repo.path(), "main", &[merge_sha])
        .expect("cherry-pick merge commit");
    assert_eq!(repo.read("sub.txt"), "sub line\n");
}

#[test]
fn conflict_continue_and_resolve_both() {
    let repo = TempRepo::new("conflict-resolve-both");
    repo.write("shared.txt", "header\n");
    repo.git(&["add", "shared.txt"]);
    repo.git(&["commit", "-m", "base"]);

    branch_ops::create_branch(repo.path(), "side", None).expect("create side");
    repo.write("shared.txt", "from side\n");
    repo.git(&["add", "shared.txt"]);
    repo.git(&["commit", "-m", "side change"]);

    branch_ops::switch_branch(repo.path(), "main", false, false).expect("switch main");
    repo.write("shared.txt", "from main\n");
    repo.git(&["add", "shared.txt"]);
    repo.git(&["commit", "-m", "main change"]);

    let err =
        branch_ops::merge_branch(repo.path(), "side", false).expect_err("expected merge conflict");
    assert!(
        matches!(err, GitError::Conflict { count: 1, .. }),
        "expected Conflict(1), got {err:?}"
    );

    let preview = history::read_conflict_preview(repo.path(), "shared.txt", 20)
        .expect("read conflict preview");
    assert!(
        preview.contains("<<<<<<<"),
        "preview missing markers: {preview}"
    );

    branch_ops::resolve_conflict_with(repo.path(), "shared.txt", ConflictResolution::Both)
        .expect("resolve both");

    let st = status::read_status(repo.path()).expect("status during merge");
    assert!(
        matches!(st.operation, RepoOperationState::Merging { .. }),
        "expected Merging state, got {:?}",
        st.operation
    );
    branch_ops::continue_operation(repo.path(), &st.operation).expect("continue merge");

    let resolved = repo.read("shared.txt");
    assert!(resolved.contains("from main"));
    assert!(resolved.contains("from side"));
    assert!(!resolved.contains("<<<<<<<"));

    let after = status::read_status(repo.path()).expect("status after merge");
    assert_eq!(after.operation, RepoOperationState::None);
}

#[test]
fn stash_lazy_list_and_untracked_diff() {
    let repo = TempRepo::new("stash-lazy");
    repo.write("tracked.txt", "original\n");
    repo.git(&["add", "tracked.txt"]);
    repo.git(&["commit", "-m", "init"]);

    repo.write("tracked.txt", "modified\n");
    repo.write("untracked.txt", "brand new\n");

    commit_ops::stash_all_changes(repo.path(), "main").expect("stash all");
    let stashes = commit_ops::list_stashes(repo.path()).expect("list stashes");
    assert_eq!(stashes.len(), 1);
    assert!(!stashes[0].files_loaded);
    assert!(stashes[0].files.is_empty());
    assert_eq!(stashes[0].branch_name, "main");

    let files =
        commit_ops::load_stash_files(repo.path(), &stashes[0].ref_name).expect("load stash files");
    assert_eq!(files.len(), 2);

    let tracked = files
        .iter()
        .find(|f| f.path == "tracked.txt")
        .expect("tracked file in stash");
    let untracked = files
        .iter()
        .find(|f| f.path == "untracked.txt")
        .expect("untracked file in stash");

    let tracked_diff =
        diff::read_stash_file_diff(repo.path(), &stashes[0].ref_name, tracked, false)
            .expect("tracked stash diff");
    assert!(tracked_diff.raw_patch.contains("+modified"));

    let untracked_diff =
        diff::read_stash_file_diff(repo.path(), &stashes[0].ref_name, untracked, false)
            .expect("untracked stash diff");
    assert!(untracked_diff.raw_patch.contains("+brand new"));

    // Restore without dropping keeps the stash entry.
    commit_ops::restore_stash(repo.path(), 0, false).expect("apply stash");
    assert_eq!(repo.read("tracked.txt"), "modified\n");
    assert_eq!(repo.read("untracked.txt"), "brand new\n");
    assert_eq!(commit_ops::list_stashes(repo.path()).unwrap().len(), 1);

    commit_ops::drop_stash(repo.path(), 0).expect("drop stash");
    assert!(commit_ops::list_stashes(repo.path()).unwrap().is_empty());
}

#[test]
fn remotes_crud_and_unset_config() {
    let repo = TempRepo::new("remotes-config");
    remote_ops::add_remote(repo.path(), "upstream", "https://github.com/org/repo.git")
        .expect("add remote");
    let remotes = remote_ops::list_remotes(repo.path()).expect("list remotes");
    assert_eq!(remotes.len(), 1);
    assert_eq!(remotes[0].name, "upstream");
    assert_eq!(remotes[0].fetch_url, "https://github.com/org/repo.git");

    remote_ops::set_remote_url(repo.path(), "upstream", "https://github.com/org/repo2.git")
        .expect("set remote url");
    let remotes = remote_ops::list_remotes(repo.path()).expect("list remotes 2");
    assert_eq!(remotes[0].fetch_url, "https://github.com/org/repo2.git");

    remote_ops::remove_remote(repo.path(), "upstream").expect("remove remote");
    assert!(remote_ops::list_remotes(repo.path()).unwrap().is_empty());

    git_exec::set_config(Some(repo.path()), "graft.testkey", "hello").expect("set config");
    assert_eq!(
        git_exec::get_config(Some(repo.path()), "graft.testkey").as_deref(),
        Some("hello")
    );
    git_exec::unset_config(Some(repo.path()), "graft.testkey").expect("unset config");
    assert_eq!(
        git_exec::get_config(Some(repo.path()), "graft.testkey"),
        None
    );
    // Unsetting an absent key is a no-op.
    git_exec::unset_config(Some(repo.path()), "graft.testkey").expect("unset missing config");
}

#[test]
fn reflog_and_file_history() {
    let repo = TempRepo::new("reflog-file-history");
    repo.write("old.txt", "line 1\nline 2\nline 3\n");
    repo.git(&["add", "old.txt"]);
    repo.git(&["commit", "-m", "add old"]);

    repo.git(&["mv", "old.txt", "new.txt"]);
    repo.git(&["commit", "-m", "rename to new"]);

    let hist = history::read_file_history(repo.path(), "new.txt", 10).expect("file history");
    assert_eq!(hist.len(), 2, "expected rename to be followed: {hist:?}");
    assert_eq!(hist[0].summary, "rename to new");
    assert_eq!(hist[1].summary, "add old");

    let reflog = commit_ops::read_reflog(repo.path(), 10).expect("reflog");
    assert!(!reflog.is_empty());
}

#[test]
fn worktree_strip_prefix_and_prune() {
    let mut repo = TempRepo::new("worktree-prefix");
    repo.write("README.md", "# test\n");
    repo.git(&["add", "README.md"]);
    repo.git(&["commit", "-m", "init"]);

    let wt_path = repo.sibling_path("wt-readme-fix");
    let created = branch_ops::create_worktree(repo.path(), &wt_path, "readme-fix", true, None)
        .expect("create worktree");
    // Must use strip_prefix("refs/heads/"), not trim_start_matches.
    assert_eq!(created.branch.as_deref(), Some("readme-fix"));

    let worktrees = branch_ops::list_worktrees(repo.path()).expect("list worktrees");
    let found = worktrees
        .iter()
        .find(|w| w.branch.as_deref() == Some("readme-fix"))
        .expect("worktree readme-fix missing");
    assert!(!found.missing);

    fs::remove_dir_all(&wt_path).expect("remove worktree dir manually");
    let pruned = branch_ops::prune_worktrees(repo.path()).expect("prune worktrees");
    assert!(!pruned.is_empty());
    let after = branch_ops::list_worktrees(repo.path()).expect("list after prune");
    assert!(
        after
            .iter()
            .all(|w| w.branch.as_deref() != Some("readme-fix"))
    );
}

#[test]
fn command_log_records_and_redacts() {
    let repo = TempRepo::new("cmd-log");
    let secret = "super-secret-token-value-98765";
    let header = format!("http.extraheader=Authorization: Bearer {secret}");
    let marker_key = format!("graft.marker-{}", std::process::id());
    let _ = git_exec::run_git_allow_fail(
        repo.path(),
        &["-c", &header, "config", "--local", &marker_key, "1"],
        DEFAULT_TIMEOUT,
    )
    .expect("run logged git command");

    let logs = git_exec::recent_command_logs();
    assert!(!logs.is_empty());
    let entry = logs
        .iter()
        .find(|e| e.command.contains(&marker_key))
        .expect("expected logged command containing marker key");
    assert!(
        entry.command.contains("<redacted>"),
        "expected redacted arg in {:?}",
        entry.command
    );
    assert!(
        !entry.command.contains(secret),
        "secret leaked into log: {:?}",
        entry.command
    );
}

#[test]
fn classify_failure_non_push_rejected() {
    let repo = TempRepo::new("non-push-rejected");
    repo.write("target.txt", "actual content\n");
    repo.git(&["add", "target.txt"]);
    repo.git(&["commit", "-m", "init"]);

    let patch = "\
diff --git a/target.txt b/target.txt
--- a/target.txt
+++ b/target.txt
@@ -1 +1 @@
-nonexistent line
+replacement line
";
    repo.write("bad.patch", patch);

    let err = git_exec::run_git(
        repo.path(),
        &["apply", "--reject", "bad.patch"],
        DEFAULT_TIMEOUT,
    )
    .expect_err("bad patch should fail");

    match err {
        GitError::PushRejectedNeedsPull { .. } => {
            panic!("non-push command with 'rejected' stderr must not map to PushRejectedNeedsPull");
        }
        GitError::CommandFailed { stderr, .. } => {
            assert!(
                stderr.to_lowercase().contains("rejected"),
                "expected 'rejected' in git apply --reject stderr, got: {stderr}"
            );
        }
        other => panic!("unexpected error variant: {other:?}"),
    }
}

fn make_file_change(path: &str, status: FileStatusKind) -> FileChange {
    FileChange {
        path: path.to_string(),
        old_path: None,
        status,
        staged_status: None,
        unstaged_status: None,
        is_submodule: false,
        conflict_markers: 0,
        additions: 0,
        deletions: 0,
        selection: LineSelection::All,
    }
}

#[test]
fn discard_files_rejects_escape_and_removes_only_symlink() {
    let mut repo = TempRepo::new("discard-escape");
    let outside_dir = repo.sibling_path("discard-outside");
    fs::create_dir_all(&outside_dir).expect("create outside dir");
    let outside_file = outside_dir.join("escape.txt");
    fs::write(&outside_file, "keep me").expect("write outside file");

    let outside_dir_name = outside_dir
        .file_name()
        .and_then(|name| name.to_str())
        .expect("utf8 outside dir name")
        .to_string();
    let rel_escape = format!("../{outside_dir_name}/escape.txt");
    let abs_escape = outside_file.to_string_lossy().into_owned();

    for bad_path in ["../escape.txt", rel_escape.as_str(), abs_escape.as_str()] {
        let res = commit_ops::discard_files(
            repo.path(),
            &[make_file_change(bad_path, FileStatusKind::Untracked)],
            true,
        );
        assert!(
            matches!(res, Err(GitError::InvalidInput(_))),
            "expected InvalidInput for {bad_path:?}, got {res:?}"
        );
    }
    assert_eq!(
        fs::read_to_string(&outside_file).expect("read outside file"),
        "keep me"
    );

    #[cfg(unix)]
    {
        let missing_target = outside_dir.join("does-not-exist");
        let dangling = repo.path().join("dangling");
        std::os::unix::fs::symlink(&missing_target, &dangling).expect("create dangling symlink");
        let err = commit_ops::discard_files(
            repo.path(),
            &[make_file_change(
                "dangling/child.txt",
                FileStatusKind::Untracked,
            )],
            true,
        )
        .expect_err("dangling symlink ancestor must be rejected");
        assert!(matches!(err, GitError::InvalidInput(_)), "got {err:?}");

        let link_path = repo.path().join("link-to-outside.txt");
        std::os::unix::fs::symlink(&outside_file, &link_path).expect("create symlink");
        commit_ops::discard_files(
            repo.path(),
            &[make_file_change(
                "link-to-outside.txt",
                FileStatusKind::Untracked,
            )],
            true,
        )
        .expect("discard untracked symlink");
        assert!(
            fs::symlink_metadata(&link_path).is_err(),
            "symlink inside repo should be removed"
        );
        assert_eq!(
            fs::read_to_string(&outside_file).expect("read outside target"),
            "keep me"
        );
    }
}

#[test]
fn resolve_conflict_both_rejects_traversal_and_symlink() {
    let mut repo = TempRepo::new("resolve-conflict-escape");
    let outside_dir = repo.sibling_path("resolve-outside");
    fs::create_dir_all(&outside_dir).expect("create outside dir");
    let outside_file = outside_dir.join("outside.txt");
    let original = "<<<<<<< HEAD\nours\n=======\ntheirs\n>>>>>>> side\n";
    fs::write(&outside_file, original).expect("write outside file");

    let outside_dir_name = outside_dir
        .file_name()
        .and_then(|name| name.to_str())
        .expect("utf8 outside dir name")
        .to_string();
    let rel_escape = format!("../{outside_dir_name}/outside.txt");

    for bad_path in ["../outside.txt", rel_escape.as_str()] {
        let res =
            branch_ops::resolve_conflict_with(repo.path(), bad_path, ConflictResolution::Both);
        assert!(
            matches!(res, Err(GitError::InvalidInput(_))),
            "expected InvalidInput for {bad_path:?}, got {res:?}"
        );
    }

    #[cfg(unix)]
    {
        let link_path = repo.path().join("conflict-link.txt");
        std::os::unix::fs::symlink(&outside_file, &link_path).expect("create symlink");
        let err = branch_ops::resolve_conflict_with(
            repo.path(),
            "conflict-link.txt",
            ConflictResolution::Both,
        )
        .expect_err("symlink conflict resolution must be rejected");
        assert!(matches!(err, GitError::InvalidInput(_)), "got {err:?}");
    }

    assert_eq!(
        fs::read_to_string(&outside_file).expect("read outside file"),
        original
    );
}

#[test]
fn rename_worktree_rejects_invalid_names() {
    let mut repo = TempRepo::new("rename-wt-invalid");
    let old_path = repo.sibling_path("wt-old");
    for name in ["", ".", "..", "a/b", "a\\b", "-bad"] {
        let res = branch_ops::rename_worktree(repo.path(), &old_path, name);
        assert!(
            matches!(res, Err(GitError::InvalidInput(_))),
            "expected InvalidInput for worktree name {name:?}, got {res:?}"
        );
    }
}

#[test]
fn conflict_preview_rejects_escape_symlink_and_caps_size() {
    let mut repo = TempRepo::new("conflict-preview-escape");
    let outside_dir = repo.sibling_path("conflict-preview-outside");
    fs::create_dir_all(&outside_dir).expect("create outside dir");
    let outside_file = outside_dir.join("outside.txt");
    fs::write(&outside_file, "secret outside\n").expect("write outside file");

    let outside_dir_name = outside_dir
        .file_name()
        .and_then(|name| name.to_str())
        .expect("utf8 outside dir name")
        .to_string();
    let rel_escape = format!("../{outside_dir_name}/outside.txt");

    for bad_path in ["", "/etc/hosts", "../outside.txt", rel_escape.as_str()] {
        let res = history::read_conflict_preview(repo.path(), bad_path, 20);
        assert!(
            matches!(res, Err(GitError::InvalidInput(_))),
            "expected InvalidInput for {bad_path:?}, got {res:?}"
        );
    }

    #[cfg(unix)]
    {
        let link_path = repo.path().join("link.txt");
        std::os::unix::fs::symlink(&outside_file, &link_path).expect("create symlink");
        let err = history::read_conflict_preview(repo.path(), "link.txt", 20)
            .expect_err("symlink preview must be rejected");
        assert!(matches!(err, GitError::InvalidInput(_)), "got {err:?}");
    }

    let mut large = String::from("<<<<<<< HEAD\nours line\n=======\ntheirs line\n>>>>>>> branch\n");
    for _ in 0..5000 {
        large.push_str("padding-line-0123456789abcdef-0123456789abcdef-0123456789abcde!\n");
    }
    large.push_str("TAIL_SENTINEL_PAST_256KIB\n");
    assert!(large.len() > 256 * 1024);
    repo.write("huge.txt", &large);

    let short_preview = history::read_conflict_preview(repo.path(), "huge.txt", 10)
        .expect("read large conflict preview");
    assert!(short_preview.contains("<<<<<<< HEAD"));
    assert!(short_preview.contains("theirs line"));
    assert!(short_preview.lines().count() <= 10);
    assert!(short_preview.len() <= 256 * 1024);

    let capped_preview = history::read_conflict_preview(repo.path(), "huge.txt", 10_000)
        .expect("read capped conflict preview");
    assert!(capped_preview.contains("<<<<<<< HEAD"));
    assert!(capped_preview.len() <= 256 * 1024);
    assert!(!capped_preview.contains("TAIL_SENTINEL_PAST_256KIB"));
}

#[test]
fn run_git_allow_fail_bounded_truncates_and_preserves_small() {
    let repo = TempRepo::new("bounded-git-output");
    let big = vec![b'a'; 4096];
    fs::write(repo.path().join("big.bin"), &big).expect("write big blob");
    fs::write(repo.path().join("small.bin"), b"hello").expect("write small blob");
    repo.git(&["add", "big.bin", "small.bin"]);
    repo.git(&["commit", "-m", "add blobs"]);

    let (big_out, big_truncated) = git_exec::run_git_allow_fail_bounded(
        repo.path(),
        &["cat-file", "blob", "HEAD:big.bin"],
        DEFAULT_TIMEOUT,
        64,
    )
    .expect("run bounded git on big blob");
    assert!(big_truncated);
    assert_eq!(big_out.stdout.len(), 64);
    assert_eq!(big_out.stdout.as_slice(), &big[..64]);

    let (small_out, small_truncated) = git_exec::run_git_allow_fail_bounded(
        repo.path(),
        &["cat-file", "blob", "HEAD:small.bin"],
        DEFAULT_TIMEOUT,
        64,
    )
    .expect("run bounded git on small blob");
    assert!(!small_truncated);
    assert_eq!(small_out.exit_code, 0);
    assert_eq!(small_out.stdout.as_slice(), b"hello".as_slice());
}

#[test]
fn create_commit_rejects_conflicts_and_restores_unborn_index() {
    let conflict_repo = TempRepo::new("commit-rejects-conflict");
    conflict_repo.write("shared.txt", "base\n");
    conflict_repo.git(&["add", "shared.txt"]);
    conflict_repo.git(&["commit", "-m", "base"]);

    branch_ops::create_branch(conflict_repo.path(), "side", None).expect("create side");
    conflict_repo.write("shared.txt", "from side\n");
    conflict_repo.git(&["add", "shared.txt"]);
    conflict_repo.git(&["commit", "-m", "side"]);

    branch_ops::switch_branch(conflict_repo.path(), "main", false, false).expect("switch main");
    conflict_repo.write("shared.txt", "from main\n");
    conflict_repo.git(&["add", "shared.txt"]);
    conflict_repo.git(&["commit", "-m", "main"]);

    let merge_err = branch_ops::merge_branch(conflict_repo.path(), "side", false)
        .expect_err("expected merge conflict");
    assert!(
        matches!(merge_err, GitError::Conflict { count: 1, .. }),
        "got {merge_err:?}"
    );

    let commit_err = commit_ops::create_commit(
        conflict_repo.path(),
        &CommitRequest {
            summary: "should fail".to_string(),
            description: String::new(),
            co_authors: Vec::new(),
            amend: false,
            files: Vec::new(),
        },
    )
    .expect_err("commit during conflict must fail");
    assert!(
        matches!(commit_err, GitError::Conflict { count: 1, .. }),
        "expected Conflict(1), got {commit_err:?}"
    );

    let unborn = TempRepo::new("commit-unborn-restore");
    unborn.write("staged.txt", "keep staged\n");
    unborn.git(&["add", "staged.txt"]);
    unborn.write("other.txt", "other\n");

    let err = commit_ops::create_commit(
        unborn.path(),
        &CommitRequest {
            summary: "   ".to_string(),
            description: String::new(),
            co_authors: Vec::new(),
            amend: false,
            files: vec![make_file_change("other.txt", FileStatusKind::Untracked)],
        },
    )
    .expect_err("blank summary commit must fail");
    assert!(
        matches!(err, GitError::CommandFailed { .. }),
        "expected CommandFailed, got {err:?}"
    );

    assert_eq!(
        unborn.git(&["diff", "--cached", "--name-only"]),
        "staged.txt"
    );
    let st = status::read_status(unborn.path()).expect("read status after failed unborn commit");
    assert!(st.is_unborn);
    let staged = st
        .files
        .iter()
        .find(|f| f.path == "staged.txt")
        .expect("staged.txt present");
    assert_eq!(staged.staged_status, Some('A'));
}

#[test]
fn history_short_sha_search_respects_branch_scope_and_origin_url_trims() {
    let repo = TempRepo::new("history-sha-scope");
    repo.write("base.txt", "base\n");
    repo.git(&["add", "base.txt"]);
    repo.git(&["commit", "-m", "base commit"]);

    branch_ops::create_branch(repo.path(), "other", None).expect("create other branch");
    repo.write("other.txt", "only on other\n");
    repo.git(&["add", "other.txt"]);
    repo.git(&["commit", "-m", "other branch commit"]);
    let other_sha = repo.git(&["rev-parse", "HEAD"]);
    let short_sha = repo.git(&["rev-parse", "--short", "HEAD"]);

    branch_ops::switch_branch(repo.path(), "main", false, false).expect("switch back to main");

    let on_main = history::read_commits_with_options(
        repo.path(),
        None,
        0,
        10,
        Some(short_sha.as_str()),
        false,
    )
    .expect("search short sha on main");
    assert!(
        on_main.is_empty(),
        "expected empty on main, got {on_main:?}"
    );

    let on_other = history::read_commits_with_options(
        repo.path(),
        Some("other"),
        0,
        10,
        Some(short_sha.as_str()),
        false,
    )
    .expect("search short sha on other");
    assert_eq!(on_other.len(), 1);
    assert_eq!(on_other[0].sha, other_sha);

    let on_all = history::read_commits_with_options(
        repo.path(),
        None,
        0,
        10,
        Some(short_sha.as_str()),
        true,
    )
    .expect("search short sha across all branches");
    assert_eq!(on_all.len(), 1);
    assert_eq!(on_all[0].sha, other_sha);

    remote_ops::set_origin_url(repo.path(), "  https://github.com/org/first.git \t\n")
        .expect("set initial origin url");
    assert_eq!(
        remote_ops::get_origin_url(repo.path()).as_deref(),
        Some("https://github.com/org/first.git")
    );

    remote_ops::set_origin_url(repo.path(), "\n  https://github.com/org/second.git  ")
        .expect("update origin url");
    assert_eq!(
        remote_ops::get_origin_url(repo.path()).as_deref(),
        Some("https://github.com/org/second.git")
    );
}

#[test]
fn count_conflict_markers_rejects_escapes_symlinks_and_counts_regular() {
    let mut repo = TempRepo::new("count-markers");
    let outside_dir = repo.sibling_path("count-markers-outside");
    fs::create_dir_all(&outside_dir).expect("create outside dir");
    let outside_file = outside_dir.join("outside.txt");
    let conflicted = "<<<<<<< HEAD\na\n=======\nb\n>>>>>>> side\nmid\n<<<<<<< HEAD\nc\n=======\nd\n>>>>>>> side\n";
    fs::write(&outside_file, conflicted).expect("write outside file");

    let outside_dir_name = outside_dir
        .file_name()
        .and_then(|name| name.to_str())
        .expect("utf8 outside dir name")
        .to_string();
    let rel_escape = format!("../{outside_dir_name}/outside.txt");
    let abs_outside = outside_file.to_str().expect("utf8 outside file path");

    assert_eq!(status::count_conflict_markers(repo.path(), ".."), 0);
    assert_eq!(status::count_conflict_markers(repo.path(), &rel_escape), 0);
    assert_eq!(status::count_conflict_markers(repo.path(), abs_outside), 0);

    #[cfg(unix)]
    {
        let link = repo.path().join("link.txt");
        std::os::unix::fs::symlink(&outside_file, &link).expect("create symlink");
        assert_eq!(status::count_conflict_markers(repo.path(), "link.txt"), 0);
    }

    repo.write("regular.txt", conflicted);
    assert_eq!(
        status::count_conflict_markers(repo.path(), "regular.txt"),
        2
    );
}

#[test]
fn redact_args_redacts_git_config_sensitive_value() {
    assert_eq!(
        git_exec::arg_list(&[
            "config",
            "--global",
            "--",
            "github.token",
            "ghp_secretvalue123",
        ]),
        ["config", "--global", "--", "<redacted>", "<redacted>"]
    );
    assert_eq!(
        git_exec::arg_list(&[
            "config",
            "--local",
            "http.extraHeader",
            "Authorization: Bearer secret",
        ]),
        ["config", "--local", "<redacted>", "<redacted>"]
    );
    assert_eq!(
        git_exec::arg_list(&["config", "--get", "--", "user.name"]),
        ["config", "--get", "--", "user.name"]
    );
}

#[test]
fn redact_text_scrubs_query_basic_forge_tokens_and_borrows_prose() {
    assert_eq!(
        git_exec::redact_text("https://example.com/api?token=sec1&access_token=sec2&keep=1"),
        "https://example.com/api?token=<redacted>&access_token=<redacted>&keep=1"
    );
    assert_eq!(
        git_exec::redact_text("auth: Basic dXNlcjpwYXNz retry"),
        "auth: Basic <redacted> retry"
    );
    assert_eq!(
        git_exec::redact_text("tokens ghp_1234567890abcd and oit_abcdefghijkl"),
        "tokens <redacted> and <redacted>"
    );
    for prose in [
        "basic git usage",
        "basic authentication failed",
        "Basic validation",
    ] {
        let redacted = git_exec::redact_text(prose);
        assert!(
            matches!(redacted, Cow::Borrowed(s) if s == prose),
            "expected borrowed prose for {prose:?}, got {redacted:?}"
        );
    }
}

#[test]
fn parse_github_remote_uppercase_ipv6_and_file_scheme() {
    assert_eq!(
        git_exec::parse_github_remote("HTTPS://github.com/o/r.git"),
        RepoHost::GitHub {
            owner: "o".to_string(),
            name: "r".to_string(),
            enterprise_host: None,
        }
    );
    assert_eq!(
        git_exec::parse_github_remote("https://[::1]:8443/o/r.git"),
        RepoHost::GitHub {
            owner: "o".to_string(),
            name: "r".to_string(),
            enterprise_host: Some("[::1]".to_string()),
        }
    );
    assert_eq!(
        git_exec::parse_github_remote("file:///tmp/a@b:o/r"),
        RepoHost::Other
    );
    assert_eq!(
        git_exec::parse_github_remote("https://[::1]bad/o/r.git"),
        RepoHost::Other
    );
}

#[test]
fn parse_git_progress_line_rejects_out_of_range_percentage() {
    for line in [
        "Receiving objects: 250% (25/10)",
        "Receiving objects: 101% (101/100)",
    ] {
        let parsed = git_exec::parse_git_progress_line(line);
        assert!(
            matches!(parsed, Some((_, None))),
            "expected indeterminate line for {line:?}, got {parsed:?}"
        );
    }
    assert_eq!(
        git_exec::parse_git_progress_line("Receiving objects: -5% (1/10)"),
        None
    );
}

#[test]
fn build_partial_patch_invert_deleted_and_rejects_multi_section() {
    let del_raw = "\
diff --git a/gone.sh b/gone.sh
deleted file mode 100755
--- a/gone.sh
+++ /dev/null
@@ -1,2 +0,0 @@
-#!/bin/sh
-echo bye
";
    let del_diff = diff::parse_unified_diff(del_raw, "gone.sh", None, FileStatusKind::Deleted);
    let restored = diff::build_partial_patch(&del_diff, &LineSelection::All, true)
        .expect("inverted deleted patch");
    assert!(
        restored.contains("new file mode 100755\n"),
        "got:\n{restored}"
    );
    assert!(restored.contains("--- /dev/null\n"), "got:\n{restored}");
    assert!(restored.contains("+++ b/gone.sh\n"), "got:\n{restored}");
    assert!(
        restored.contains("+#!/bin/sh\n+echo bye\n"),
        "got:\n{restored}"
    );

    let multi_raw = "\
diff --git a/one.txt b/one.txt
--- a/one.txt
+++ b/one.txt
@@ -1 +1 @@
-a
+b
diff --git a/two.txt b/two.txt
--- a/two.txt
+++ b/two.txt
@@ -1 +1 @@
-c
+d
";
    let multi_diff = diff::parse_unified_diff(multi_raw, "one.txt", None, FileStatusKind::Modified);
    assert_eq!(
        diff::build_partial_patch(&multi_diff, &LineSelection::All, false),
        None
    );
}

#[test]
fn build_partial_patch_escapes_control_chars_in_path() {
    let path = "dir/bell\x07bs\x08ctrl\x01.txt";
    let raw = "\
diff --git a/f.txt b/f.txt
--- a/f.txt
+++ b/f.txt
@@ -1 +1 @@
-old
+new
";
    let parsed = diff::parse_unified_diff(raw, path, None, FileStatusKind::Modified);
    let patch =
        diff::build_partial_patch(&parsed, &LineSelection::All, false).expect("escaped patch");
    let expected_a = "\"a/dir/bell\\abs\\bctrl\\001.txt\"";
    let expected_b = "\"b/dir/bell\\abs\\bctrl\\001.txt\"";
    assert!(
        patch.contains(&format!("diff --git {expected_a} {expected_b}\n")),
        "got:\n{patch}"
    );
    assert!(
        patch.contains(&format!("--- {expected_a}\n")),
        "got:\n{patch}"
    );
    assert!(
        patch.contains(&format!("+++ {expected_b}\n")),
        "got:\n{patch}"
    );
}

#[test]
fn create_commit_partial_staged_new_file() {
    let repo = TempRepo::new("partial-staged-new");
    repo.write("base.txt", "base\n");
    repo.git(&["add", "base.txt"]);
    repo.git(&["commit", "-m", "base"]);

    repo.write("new.txt", "line1\nline2\nline3\n");
    repo.git(&["add", "new.txt"]);

    let st = status::read_status(repo.path()).expect("read status");
    let mut file = st
        .files
        .into_iter()
        .find(|f| f.path == "new.txt")
        .expect("new.txt in status");
    assert_eq!(file.status, FileStatusKind::New);

    let file_diff = diff::read_working_tree_diff(repo.path(), &file, false, 3, true)
        .expect("read working tree diff");
    let first = *file_diff
        .diffable_line_indices()
        .first()
        .expect("at least one diffable line");
    file.selection = LineSelection::Partial(BTreeSet::from([first]));

    commit_ops::create_commit(
        repo.path(),
        &CommitRequest {
            summary: "commit first line".to_string(),
            description: String::new(),
            co_authors: Vec::new(),
            amend: false,
            files: vec![file],
        },
    )
    .expect("partial commit of staged new file");

    assert_eq!(repo.git(&["show", "HEAD:new.txt"]), "line1");
    assert_eq!(repo.read("new.txt"), "line1\nline2\nline3\n");
}

#[test]
fn discard_files_removes_staged_new_on_unborn_repo() {
    let repo = TempRepo::new("discard-unborn-new");
    repo.write("first.txt", "hello\n");
    repo.git(&["add", "first.txt"]);

    let st = status::read_status(repo.path()).expect("read unborn status");
    assert!(st.is_unborn);
    let file = st
        .files
        .into_iter()
        .find(|f| f.path == "first.txt")
        .expect("first.txt in status");
    assert_eq!(file.status, FileStatusKind::New);

    commit_ops::discard_files(repo.path(), &[file], true).expect("discard staged new file");

    assert!(!repo.path().join("first.txt").exists());
    assert!(repo.git(&["ls-files"]).is_empty());
    let after = status::read_status(repo.path()).expect("read status after discard");
    assert!(
        after.files.is_empty(),
        "expected empty status, got {:?}",
        after.files
    );
}

#[test]
fn squash_and_reword_reject_merge_range_and_blank_summary() {
    let repo = TempRepo::new("squash-reword-merge");
    repo.write("base.txt", "base\n");
    repo.git(&["add", "base.txt"]);
    repo.git(&["commit", "-m", "base"]);

    branch_ops::create_branch(repo.path(), "side", None).expect("create side");
    repo.write("side.txt", "side\n");
    repo.git(&["add", "side.txt"]);
    repo.git(&["commit", "-m", "side"]);

    repo.git(&["checkout", "main"]);
    repo.write("main.txt", "main\n");
    repo.git(&["add", "main.txt"]);
    repo.git(&["commit", "-m", "main"]);
    let main_sha = repo.git(&["rev-parse", "HEAD"]);

    repo.git(&["merge", "--no-ff", "side", "-m", "merge side"]);
    repo.write("after.txt", "after\n");
    repo.git(&["add", "after.txt"]);
    repo.git(&["commit", "-m", "after"]);
    let after_sha = repo.git(&["rev-parse", "HEAD"]);

    let blank_err = commit_ops::squash_commits(
        repo.path(),
        &main_sha,
        std::slice::from_ref(&after_sha),
        "   ",
        "",
    )
    .expect_err("blank summary must be rejected");
    assert!(
        matches!(blank_err, GitError::InvalidInput(_)),
        "expected InvalidInput, got {blank_err:?}"
    );

    let merge_squash_err = commit_ops::squash_commits(
        repo.path(),
        &main_sha,
        std::slice::from_ref(&after_sha),
        "combined",
        "",
    )
    .expect_err("squash across merge must be rejected");
    assert!(
        matches!(merge_squash_err, GitError::InvalidInput(_)),
        "expected InvalidInput, got {merge_squash_err:?}"
    );

    let reword_err = commit_ops::reword_commit(repo.path(), &main_sha, "reworded", "")
        .expect_err("reword across merge must be rejected");
    assert!(
        matches!(reword_err, GitError::InvalidInput(_)),
        "expected InvalidInput, got {reword_err:?}"
    );

    assert_eq!(repo.git(&["rev-parse", "HEAD"]), after_sha);
}

#[test]
fn revert_commit_reverts_merge_with_mainline_1() {
    let repo = TempRepo::new("revert-merge");
    repo.write("main.txt", "main\n");
    repo.git(&["add", "main.txt"]);
    repo.git(&["commit", "-m", "main"]);

    branch_ops::create_branch(repo.path(), "side", None).expect("create side");
    repo.write("side.txt", "side\n");
    repo.git(&["add", "side.txt"]);
    repo.git(&["commit", "-m", "side"]);

    repo.git(&["checkout", "main"]);
    repo.git(&["merge", "--no-ff", "side", "-m", "merge side"]);
    let merge_sha = repo.git(&["rev-parse", "HEAD"]);

    commit_ops::revert_commit(repo.path(), &merge_sha).expect("revert merge commit");

    assert!(!repo.path().join("side.txt").exists());
    assert!(repo.path().join("main.txt").exists());
    let subject = repo.git(&["log", "-1", "--format=%s"]);
    assert!(
        subject.starts_with("Revert "),
        "unexpected revert subject: {subject:?}"
    );
}

#[test]
fn delete_branch_remote_rejects_local_dot_and_current_branch() {
    let repo = TempRepo::new("delete-branch-remote");
    repo.write("file.txt", "init\n");
    repo.git(&["add", "file.txt"]);
    repo.git(&["commit", "-m", "init"]);

    branch_ops::create_branch(repo.path(), "topic", None).expect("create topic");
    repo.git(&["checkout", "main"]);
    repo.git(&["config", "branch.topic.remote", "."]);
    repo.git(&["config", "branch.topic.merge", "refs/heads/main"]);
    repo.git(&["config", "branch.main.remote", "origin"]);
    repo.git(&["config", "branch.main.merge", "refs/heads/main"]);

    let dot_err = branch_ops::delete_branch(repo.path(), "topic", false, true)
        .expect_err("local dot remote must be rejected");
    assert!(
        matches!(&dot_err, GitError::InvalidInput(msg) if msg.contains("does not track a remote branch")),
        "unexpected error for topic: {dot_err:?}"
    );
    assert_eq!(
        repo.git(&["rev-parse", "--verify", "refs/heads/topic"]),
        repo.git(&["rev-parse", "HEAD"])
    );

    let head_err = branch_ops::delete_branch(repo.path(), "main", false, true)
        .expect_err("checked-out branch must be rejected");
    assert!(
        matches!(&head_err, GitError::InvalidInput(msg) if msg.contains("currently checked-out branch")),
        "unexpected error for main: {head_err:?}"
    );
}

#[test]
fn resolve_conflict_both_ignores_non_markers_and_side_handles_au_ua() {
    // Part A: `ConflictResolution::Both` preserves 8-char `<<<<<<<<` and `>>>>>>>foo`.
    let repo = TempRepo::new("resolve-conflict-non-markers");
    let content = "\
before
<<<<<<< HEAD
ours line
<<<<<<<<
=======
>>>>>>>foo
theirs line
>>>>>>> side
after
";
    repo.write("conflict.txt", content);
    branch_ops::resolve_conflict_with(repo.path(), "conflict.txt", ConflictResolution::Both)
        .expect("resolve both");
    assert_eq!(
        repo.read("conflict.txt"),
        "before\nours line\n<<<<<<<<\n>>>>>>>foo\ntheirs line\nafter\n"
    );

    // Part B: rename/rename (1to2) produces `AU` (`ours.txt`) and `UA` (`theirs.txt`).
    let setup_au_ua = |name: &str| {
        let r = TempRepo::new(name);
        r.write("orig.txt", "line1\nline2\nline3\n");
        r.git(&["add", "orig.txt"]);
        r.git(&["commit", "-m", "base"]);

        branch_ops::create_branch(r.path(), "side", None).expect("create side");
        r.git(&["mv", "orig.txt", "theirs.txt"]);
        r.git(&["commit", "-m", "rename to theirs"]);

        r.git(&["checkout", "main"]);
        r.git(&["mv", "orig.txt", "ours.txt"]);
        r.git(&["commit", "-m", "rename to ours"]);

        let merge_err =
            branch_ops::merge_branch(r.path(), "side", false).expect_err("expected conflict");
        assert!(
            matches!(merge_err, GitError::Conflict { .. }),
            "expected Conflict, got {merge_err:?}"
        );
        let porcelain = r.git(&["status", "--porcelain=v1"]);
        assert!(porcelain.contains("AU ours.txt"), "got:\n{porcelain}");
        assert!(porcelain.contains("UA theirs.txt"), "got:\n{porcelain}");
        r
    };

    let remove_repo = setup_au_ua("resolve-au-ua-remove");
    branch_ops::resolve_conflict_side(remove_repo.path(), "ours.txt", true)
        .expect("remove AU with theirs");
    assert!(!remove_repo.path().join("ours.txt").exists());
    branch_ops::resolve_conflict_side(remove_repo.path(), "theirs.txt", false)
        .expect("remove UA with ours");
    assert!(!remove_repo.path().join("theirs.txt").exists());
    let unmerged = remove_repo.git(&["ls-files", "-u", "--", "ours.txt", "theirs.txt"]);
    assert!(unmerged.is_empty(), "expected resolved, got:\n{unmerged}");

    let keep_repo = setup_au_ua("resolve-au-ua-keep");
    branch_ops::resolve_conflict_side(keep_repo.path(), "ours.txt", false)
        .expect("keep AU with ours");
    assert_eq!(keep_repo.read("ours.txt"), "line1\nline2\nline3\n");
    branch_ops::resolve_conflict_side(keep_repo.path(), "theirs.txt", true)
        .expect("keep UA with theirs");
    assert_eq!(keep_repo.read("theirs.txt"), "line1\nline2\nline3\n");
    let unmerged = keep_repo.git(&["ls-files", "-u", "--", "ours.txt", "theirs.txt"]);
    assert!(unmerged.is_empty(), "expected resolved, got:\n{unmerged}");
}

#[test]
fn github_links_api_v3_encode_segment_and_lockfile_case() {
    assert_eq!(
        github_links::web_repo_url("acme", "widget", Some("https://ghe.example.com/api/v3/")),
        "https://ghe.example.com/acme/widget"
    );
    assert_eq!(
        github_links::web_repo_url("acme", "widget", Some("https://ghe.example.com/API/V3")),
        "https://ghe.example.com/acme/widget"
    );

    for bad in ["", ".", ".."] {
        let err = github_links::encode_path_segment(bad)
            .expect_err("invalid path segment must be rejected");
        assert!(
            matches!(err, GitError::InvalidInput(_)),
            "expected InvalidInput for {bad:?}, got {err:?}"
        );
    }
    assert_eq!(
        github_links::encode_path_segment("a/b?c#d").expect("encode segment"),
        "a%2Fb%3Fc%23d"
    );

    #[cfg(not(target_arch = "wasm32"))]
    {
        assert!(crate::git::opencode::is_lockfile("CARGO.LOCK"));
        assert!(crate::git::opencode::is_lockfile("sub/cargo.lock"));
        assert!(crate::git::opencode::is_lockfile("win\\CARGO.LOCK"));
    }
}

#[test]
fn list_branches_parses_1f_delimiter_symref_and_tab_author() {
    let repo = TempRepo::new("list-branches-1f");
    repo.write("init.txt", "init\n");
    repo.git(&["add", "init.txt"]);
    git_exec::run_git_with_stdin_env(
        repo.path(),
        &["commit", "-m", "initial"],
        None,
        &[("GIT_AUTHOR_NAME", "Jane\tDoe")],
        DEFAULT_TIMEOUT,
    )
    .expect("commit with tab author");

    repo.git(&["branch", "foo/HEAD"]);
    let head_sha = repo.git(&["rev-parse", "HEAD"]);
    repo.git(&["update-ref", "refs/remotes/origin/main", &head_sha]);
    repo.git(&[
        "symbolic-ref",
        "refs/remotes/origin/HEAD",
        "refs/remotes/origin/main",
    ]);

    let branches = branch_ops::list_branches(repo.path(), "main").expect("list branches");

    let main = branches
        .iter()
        .find(|b| b.name == "main" && b.kind == BranchKind::Local)
        .expect("local main branch present");
    assert!(main.is_head);
    assert!(main.is_default);
    assert_eq!(main.tip_author, "Jane\tDoe");

    let foo_head = branches
        .iter()
        .find(|b| b.name == "foo/HEAD" && b.kind == BranchKind::Local)
        .expect("local foo/HEAD branch preserved");
    assert!(!foo_head.is_head);
    assert!(!foo_head.is_default);

    assert!(
        branches
            .iter()
            .any(|b| b.name == "origin/main" && b.kind == BranchKind::Remote),
        "remote origin/main missing from {branches:?}"
    );
    assert!(
        !branches.iter().any(|b| {
            b.kind == BranchKind::Remote && (b.name == "origin/HEAD" || b.name == "origin")
        }),
        "remote symref origin/HEAD must be excluded: {branches:?}"
    );
    assert_eq!(branches.len(), 3, "unexpected branches: {branches:?}");
}
