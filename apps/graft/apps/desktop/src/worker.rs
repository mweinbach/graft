//! Background Git & GitHub worker thread + debounced filesystem watcher (`notify`).
//! Keeps all I/O completely off the Rune 120 Hz render thread.
//!
//! In the browser (wasm32) there are no threads, processes or files: the same channels are
//! answered on the UI thread, inside `poll`, by the in-memory demo repository (`web_git.rs`).

use std::collections::HashMap;
use std::path::Path;
#[cfg(not(target_arch = "wasm32"))]
use std::path::PathBuf;
use std::sync::mpsc;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
#[cfg(not(target_arch = "wasm32"))]
use std::time::{Duration, Instant};

use git_core::*;
#[cfg(not(target_arch = "wasm32"))]
use notify::{EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use rune::{Tx, Waker};

use crate::state::{AppState, Banner, BgCommand, BgEvent, BgReply, BgRequest, Foldout};

/// Quiet period a burst of filesystem changes must reach before the UI is told to refresh.
#[cfg(not(target_arch = "wasm32"))]
const FS_DEBOUNCE: Duration = Duration::from_millis(400);
/// How often the worker checks the debounce deadline while a repository is watched.
#[cfg(not(target_arch = "wasm32"))]
const FS_TICK: Duration = Duration::from_millis(50);
/// Commits read per History page, and per side of Compare to Branch.
const COMMIT_PAGE: usize = 100;
// A rejected-push banner clears once either of these successes lands.
const PUSH_SUCCEEDED: &str = "Pushed to origin";
const PULL_SUCCEEDED: &str = "Pulled from origin";

/// Spawn concurrent local and network worker threads and wire channels onto `AppState`.
#[cfg(not(target_arch = "wasm32"))]
pub fn start_worker(s: &mut AppState, waker: Waker) {
    let (cmd_tx, cmd_rx) = mpsc::channel::<BgRequest>();
    let (net_tx, net_rx) = mpsc::channel::<BgRequest>();
    let (event_tx, event_rx) = mpsc::channel::<BgReply>();
    s.bg_tx = Some(cmd_tx);
    s.bg_rx = Some(event_rx);

    let net_events = Events {
        tx: event_tx.clone(),
        waker: waker.clone(),
    };
    let net_spawned = std::thread::Builder::new()
        .name("graft-worker-net".to_string())
        .spawn(move || net_worker_loop(net_rx, net_events));
    if let Err(err) = net_spawned {
        tracing::error!(%err, "failed to spawn graft-worker-net");
    }

    let local_events = Events {
        tx: event_tx,
        waker,
    };
    let local_spawned = std::thread::Builder::new()
        .name("graft-worker-local".to_string())
        .spawn(move || local_worker_loop(cmd_rx, net_tx, local_events));
    if let Err(err) = local_spawned {
        tracing::error!(%err, "failed to spawn graft-worker-local");
    }
}

/// The browser's worker: the same channels, answered by the demo repository (`web_git.rs`) on
/// the UI thread when `poll` drains them. It never needs waking: what asks for it runs in a
/// handler, and Rune polls again after every handler.
#[cfg(target_arch = "wasm32")]
pub fn start_worker(s: &mut AppState, _waker: Waker) {
    let (cmd_tx, cmd_rx) = mpsc::channel::<BgRequest>();
    let (event_tx, event_rx) = mpsc::channel::<BgReply>();
    s.bg_tx = Some(cmd_tx);
    s.bg_rx = Some(event_rx);
    crate::web_git::attach(cmd_rx, event_tx);
}

/// Drain all pending `BgEvent`s on the UI thread inside `poll`. Returns true if visible state changed.
pub fn drain_events(s: &mut AppState, t: f64, tx: &mut Tx) -> bool {
    s.clock_secs = t;

    if let Some(text) = s.pending_clipboard.take() {
        tx.copy(text);
    }

    let toast_count = s.toasts.len();
    s.toasts.retain(|toast| toast.expires_at > t);
    let mut changed = s.toasts.len() != toast_count;
    if changed {
        // Let an expired toast play its exit instead of vanishing between frames.
        tx.animated();
    }

    auto_fetch(s, t);

    // In the browser the demo repository answers here; an answer can ask again (a refresh asks
    // for the selected file's diff), so it runs until it has nothing left, a few rounds at most.
    #[cfg(target_arch = "wasm32")]
    for _ in 0..8 {
        if !crate::web_git::answer() {
            break;
        }
        changed |= apply_pending(s, tx);
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        changed |= apply_pending(s, tx);
    }
    changed
}

/// Returns true for events tied to a specific repository generation.
fn is_repo_scoped_event(event: &BgEvent) -> bool {
    matches!(
        event,
        BgEvent::RepoRefreshed { .. }
            | BgEvent::WorkingDiffLoaded { .. }
            | BgEvent::CommitDetailsLoaded { .. }
            | BgEvent::CommitFileDiffLoaded { .. }
            | BgEvent::StashFileDiffLoaded { .. }
            | BgEvent::StashFilesLoaded { .. }
            | BgEvent::MoreCommitsLoaded { .. }
            | BgEvent::SearchCommitsLoaded { .. }
            | BgEvent::BranchCompareLoaded { .. }
            | BgEvent::MergePreviewLoaded { .. }
            | BgEvent::PullRequestsLoaded(_)
            | BgEvent::CheckRunsLoaded { .. }
            | BgEvent::AutocompleteLoaded(_)
            | BgEvent::ReflogLoaded(_)
            | BgEvent::FileHistoryLoaded { .. }
            | BgEvent::ConflictPreviewLoaded { .. }
            | BgEvent::RemotesLoaded(_)
            | BgEvent::CommitCreated { .. }
            | BgEvent::CommitMessageGenerated(_)
            | BgEvent::CommitMessageFailed(_)
            | BgEvent::PullRequestCreated(_)
            | BgEvent::FsChanged { .. }
            | BgEvent::ActionFailed {
                push_rejected: true,
                ..
            }
    )
}

/// Apply every event waiting on the channel, dropping stale generations and out-of-order diffs.
fn apply_pending(s: &mut AppState, tx: &mut Tx) -> bool {
    let mut replies = Vec::new();
    if let Some(rx) = &s.bg_rx {
        while let Ok(reply) = rx.try_recv() {
            replies.push(reply);
        }
    }
    let mut changed = false;
    for BgReply {
        generation,
        seq,
        event,
    } in replies
    {
        let same_gen = generation == 0 || generation == s.repo_generation;
        if !same_gen && is_repo_scoped_event(&event) {
            continue;
        }
        match &event {
            BgEvent::WorkingDiffLoaded { .. }
                if seq != 0 && seq < s.pending_working_diff_seq.get() =>
            {
                continue;
            }
            BgEvent::CommitFileDiffLoaded { .. }
                if seq != 0 && seq < s.pending_commit_diff_seq.get() =>
            {
                continue;
            }
            BgEvent::StashFileDiffLoaded { .. }
                if seq != 0 && seq < s.pending_stash_diff_seq.get() =>
            {
                continue;
            }
            _ => {}
        }
        changed |= apply_event_with_gen(s, event, same_gen, tx);
    }
    changed
}

/// Apply one `BgEvent` to `AppState`.
#[allow(dead_code)]
pub fn apply_event(s: &mut AppState, ev: BgEvent, tx: &mut Tx) -> bool {
    apply_event_with_gen(s, ev, true, tx)
}

fn apply_event_with_gen(s: &mut AppState, ev: BgEvent, same_gen: bool, tx: &mut Tx) -> bool {
    match ev {
        BgEvent::AppBootstrapped {
            mut store,
            editors,
            shells,
            warning,
        } => {
            if let Some(msg) = warning {
                s.push_toast(msg, true);
            }
            if !s.bootstrapped {
                if !s.store.repositories.is_empty() {
                    for repo in s.store.repositories.drain(..) {
                        if !store
                            .repositories
                            .iter()
                            .any(|existing| existing.id == repo.id)
                        {
                            store.repositories.push(repo);
                        }
                    }
                    if store.selected_repo_id.is_none() {
                        store.selected_repo_id = s.store.selected_repo_id.clone();
                    }
                }
                s.sidebar_width = (store.prefs.sidebar_width as f32).clamp(200.0, 520.0);
                s.commit_files_width = (store.prefs.commit_files_width as f32).clamp(180.0, 460.0);
                s.store = store;
                s.bootstrapped = true;
            }
            s.editors = editors;
            s.shells = shells;
            tx.instant();
            if !s.store.accounts.iter().any(|a| !a.is_origin()) {
                s.send_bg(BgCommand::DiscoverGitHubAccount);
            }
            if !s.store.accounts.iter().any(|a| a.is_origin()) {
                s.send_bg(BgCommand::DiscoverOriginAccount);
            }
            s.request_refresh();
            s.request_github_metadata();
            true
        }
        BgEvent::RepoRefreshed {
            repo_path,
            mut status,
            branches,
            worktrees,
            commits,
            tags,
            remotes,
            gitignore,
            repo_user_name,
            repo_user_email,
            last_fetched_epoch,
        } => {
            if s.active_repo_path().as_deref() != Some(repo_path.as_path()) {
                return false;
            }
            // Line selections belong to file paths, so they survive the snapshot swap.
            let selections: HashMap<String, LineSelection> = s
                .status
                .files
                .iter()
                .map(|file| (file.path.clone(), file.selection.clone()))
                .collect();
            for file in &mut status.files {
                if let Some(selection) = selections.get(&file.path) {
                    file.selection = selection.clone();
                }
            }
            // Preserve lazily loaded stash file lists across refreshes.
            let loaded_stashes: HashMap<String, Vec<FileChange>> = s
                .status
                .stashes
                .iter()
                .filter(|stash| stash.files_loaded)
                .map(|stash| (stash.ref_name.clone(), stash.files.clone()))
                .collect();
            for stash in &mut status.stashes {
                if !stash.files_loaded
                    && let Some(files) = loaded_stashes.get(&stash.ref_name)
                {
                    stash.files = files.clone();
                    stash.files_loaded = true;
                }
            }
            s.status = status;
            s.branches = branches;
            s.worktrees = worktrees;
            s.has_more_commits = commits.len() >= COMMIT_PAGE;
            s.loading_more_commits = false;
            s.history_loading = false;
            s.commits = commits;
            s.tags = tags;
            s.remotes = remotes;
            s.repo_gitignore_cache = gitignore;
            s.repo_user_name_cache = repo_user_name;
            s.repo_user_email_cache = repo_user_email;
            if let Some(epoch) = last_fetched_epoch
                && let Some(selected_id) = s.store.selected_repo_id.clone()
                && let Some(repo) = s
                    .store
                    .repositories
                    .iter_mut()
                    .find(|r| r.id == selected_id)
            {
                repo.last_fetched_epoch = Some(epoch);
            }
            s.diff_revision = s.diff_revision.wrapping_add(1);
            s.status_revision = s.status_revision.wrapping_add(1);
            s.undo_in_flight = false;
            s.stash_in_flight = false;
            s.rebuild_commit_graph();
            if s.status.stashes.is_empty() {
                s.active_stash_index = 0;
                s.viewing_stash = false;
                s.active_stash_file = None;
            } else if s.active_stash_index >= s.status.stashes.len() {
                s.active_stash_index = s.status.stashes.len() - 1;
            }
            if s.foldout == Foldout::Worktrees && s.worktrees.len() <= 1 {
                s.foldout = Foldout::None;
            }
            // A refresh can be the first thing to notice the selected worktree was removed.
            if let Some(active) = s.active_worktree_path.clone()
                && !s.worktrees.iter().any(|worktree| worktree.path == active)
            {
                s.active_worktree_path = None;
            }
            cache_repo_state(s, &repo_path);
            sync_operation_banner(s, tx);
            if s.undo_commit
                .as_ref()
                .is_some_and(|undo| s.status.head_sha.as_deref() != Some(undo.sha.as_str()))
            {
                s.undo_commit = None;
            }
            refresh_changes_selection(s);
            ensure_commit_selection(s);
            true
        }
        BgEvent::WorkingDiffLoaded { path, diff } => {
            if s.viewing_stash || s.active_change_path.as_deref() != Some(path.as_str()) {
                return false;
            }
            s.active_diff = Some(diff);
            s.diff_revision = s.diff_revision.wrapping_add(1);
            true
        }
        BgEvent::CommitDetailsLoaded { details } => {
            let selected = details
                .commits
                .first()
                .is_some_and(|commit| s.selected_commit_shas.contains(&commit.sha));
            if !selected {
                return false;
            }
            let keep = s
                .active_commit_file
                .as_ref()
                .is_some_and(|path| details.files.iter().any(|file| &file.path == path));
            let path = if keep {
                s.active_commit_file.clone()
            } else {
                details.files.first().map(|file| file.path.clone())
            };
            s.commit_details = Some(details);
            s.active_commit_file = path.clone();
            if !keep {
                s.commit_file_diff = None;
            }
            if let Some(path) = &path {
                request_commit_file_diff(s, path);
            }
            true
        }
        BgEvent::CommitFileDiffLoaded { path, diff } => {
            if s.active_commit_file.as_deref() != Some(path.as_str()) {
                return false;
            }
            s.commit_file_diff = Some(diff);
            s.diff_revision = s.diff_revision.wrapping_add(1);
            true
        }
        BgEvent::StashFileDiffLoaded { path, diff } => {
            if !s.viewing_stash || s.active_stash_file.as_deref() != Some(path.as_str()) {
                return false;
            }
            s.active_diff = Some(diff);
            s.diff_revision = s.diff_revision.wrapping_add(1);
            true
        }
        BgEvent::MoreCommitsLoaded { commits, has_more } => {
            s.has_more_commits = has_more;
            s.loading_more_commits = false;
            let mut appended = false;
            for commit in commits {
                if s.commits.iter().any(|existing| existing.sha == commit.sha) {
                    continue;
                }
                s.commits.push(commit);
                appended = true;
            }
            if appended {
                s.rebuild_commit_graph();
            }
            true
        }
        BgEvent::SearchCommitsLoaded { commits } => {
            s.commits = commits;
            s.has_more_commits = false;
            s.history_loading = false;
            s.rebuild_commit_graph();
            ensure_commit_selection(s);
            true
        }
        BgEvent::BranchCompareLoaded { compare } => {
            s.compare_data = Some(compare);
            true
        }
        BgEvent::MergePreviewLoaded { preview } => {
            s.merge_preview = Some(preview);
            true
        }
        BgEvent::CommitCreated { undo } => {
            s.undo_commit = Some(undo);
            s.commit_summary.clear();
            s.commit_description.clear();
            s.amend_mode = false;
            s.commit_error = None;
            true
        }
        BgEvent::Progress(progress) => {
            if s.progress == progress {
                return false;
            }
            s.progress = progress;
            true
        }
        BgEvent::RepoAdded(repo) => {
            let id = repo.id.clone();
            match s
                .store
                .repositories
                .iter_mut()
                .find(|existing| existing.id == id)
            {
                Some(existing) => {
                    // Re-inspecting a repository must not forget preferences only the user sets.
                    let alias = existing.alias.clone();
                    let fork_behavior = existing.fork_behavior;
                    let origin_mirror_status = existing.origin_mirror_status.clone();
                    *existing = repo;
                    existing.alias = alias;
                    existing.fork_behavior = fork_behavior;
                    if existing.origin_mirror_status.is_none() {
                        existing.origin_mirror_status = origin_mirror_status;
                    }
                    s.save_prefs();
                }
                None => {
                    s.store.repositories.push(repo);
                    s.select_repository(id);
                }
            }
            true
        }
        BgEvent::AccountDiscovered(account) => {
            let discovered_origin = account.is_origin();
            let account_id = account.id.clone();
            match s
                .store
                .accounts
                .iter_mut()
                .find(|existing| existing.id == account_id)
            {
                Some(existing) => *existing = account,
                None => s.store.accounts.push(account),
            }
            s.save_prefs();
            if s.pull_requests.is_empty()
                && s.selected_repo()
                    .is_some_and(|repo| repo.is_origin() == discovered_origin)
                && s.account_for_selected_repo()
                    .is_some_and(|acc| acc.id == account_id)
            {
                s.request_github_metadata();
            }
            true
        }
        BgEvent::RemoteReposLoaded(repos) => {
            for repo in repos {
                if let Some(existing) = s.remote_repos.iter_mut().find(|existing| {
                    existing.account_id == repo.account_id && existing.full_name == repo.full_name
                }) {
                    *existing = repo;
                } else {
                    s.remote_repos.push(repo);
                }
            }
            true
        }
        BgEvent::PullRequestsLoaded(pulls) => {
            s.pull_requests = pulls;
            true
        }
        BgEvent::CheckRunsLoaded { sha, runs } => {
            let status = check_rollup(&runs);
            let mut updated = false;
            for pull in s
                .pull_requests
                .iter_mut()
                .filter(|pull| pull.head_sha == sha)
            {
                pull.ci_status = status;
                pull.checks = runs.clone();
                updated = true;
            }
            updated
        }
        BgEvent::AutocompleteLoaded(items) => {
            s.autocomplete_items = items;
            true
        }
        BgEvent::ActionSucceeded { message, refresh } => {
            if same_gen {
                s.undo_in_flight = false;
                s.stash_in_flight = false;
            }
            if !message.is_empty() {
                s.push_toast(message.clone(), false);
                tx.animated();
            }
            if same_gen
                && matches!(s.banner, Banner::PushRejected { .. })
                && (message == PUSH_SUCCEEDED || message == PULL_SUCCEEDED)
            {
                s.banner = Banner::None;
                tx.animated();
            }
            if same_gen && refresh {
                s.request_refresh();
            }
            true
        }
        BgEvent::ActionFailed {
            message,
            push_rejected,
        } => {
            if same_gen {
                s.undo_in_flight = false;
                s.stash_in_flight = false;
            }
            if push_rejected {
                let branch = s.current_branch_name().to_string();
                s.banner = Banner::PushRejected { branch };
            } else {
                if same_gen && message.starts_with("Commit failed:") {
                    s.commit_error = Some(message.clone());
                }
                s.push_toast(message, true);
            }
            tx.animated();
            true
        }
        BgEvent::FsChanged { repo_path } => {
            if s.active_repo_path().as_deref() == Some(repo_path.as_path()) {
                s.request_refresh();
            }
            false
        }
        BgEvent::StashFilesLoaded { stash_ref, files } => {
            let mut updated = false;
            for stash in &mut s.status.stashes {
                if stash.ref_name == stash_ref {
                    stash.files = files.clone();
                    stash.files_loaded = true;
                    updated = true;
                }
            }
            if s.viewing_stash
                && s.active_stash_file.is_none()
                && s.status
                    .stashes
                    .get(s.active_stash_index)
                    .is_some_and(|stash| stash.ref_name == stash_ref)
                && let Some(first) = files.first()
                && let Some(repo_path) = s.active_repo_path()
            {
                let path = first.path.clone();
                s.active_stash_file = Some(path);
                let seq = s.send_bg_tracked(BgCommand::LoadStashFileDiff {
                    repo_path,
                    stash_ref,
                    file: first.clone(),
                    hide_whitespace: s.store.prefs.hide_whitespace_changes,
                });
                s.pending_stash_diff_seq.set(seq);
                updated = true;
            }
            updated
        }
        BgEvent::ReflogLoaded(entries) => {
            s.reflog_entries = entries;
            true
        }
        BgEvent::FileHistoryLoaded { path, commits } => {
            if matches!(&s.dialog, crate::state::Dialog::FileHistory { path: p } if p == &path) {
                s.file_history_commits = commits;
                true
            } else {
                false
            }
        }
        BgEvent::ConflictPreviewLoaded { path, preview } => {
            s.conflict_preview_path = Some(path);
            s.conflict_preview_text = preview;
            true
        }
        BgEvent::RemotesLoaded(remotes) => {
            s.remotes = remotes;
            true
        }
        BgEvent::PullRequestCreated(pr) => {
            if let Some(existing) = s
                .pull_requests
                .iter_mut()
                .find(|existing| existing.number == pr.number)
            {
                *existing = pr;
            } else {
                s.pull_requests.insert(0, pr);
            }
            true
        }
        BgEvent::CommandLogsLoaded(logs) => {
            s.command_logs = logs;
            true
        }
        BgEvent::OriginRepoMetaLoaded {
            repo_id,
            mirror_status,
        } => {
            if let Some(repo) = s.store.repositories.iter_mut().find(|r| r.id == repo_id)
                && repo.origin_mirror_status != mirror_status
            {
                repo.origin_mirror_status = mirror_status;
                s.save_prefs();
                return true;
            }
            false
        }
        BgEvent::OpenCodeModelsLoaded(models) => {
            s.opencode_models = models;
            s.loading_opencode_models = false;
            s.opencode_models_error = None;
            true
        }
        BgEvent::OpenCodeModelsFailed(err) => {
            s.loading_opencode_models = false;
            s.opencode_models_error = Some(err);
            true
        }
        BgEvent::CommitMessageGenerated(msg) => {
            s.generating_commit_message = false;
            s.commit_error = None;
            s.commit_summary.replace_text(msg.summary);
            s.commit_description.replace_text(msg.description);
            true
        }
        BgEvent::CommitMessageFailed(err) => {
            s.generating_commit_message = false;
            s.commit_error = Some(err.clone());
            s.push_toast(err, true);
            tx.animated();
            true
        }
    }
}

/// Ask the worker for a periodic fetch once the configured interval has elapsed. The browser's
/// demo repository has no remote to fetch from.
fn auto_fetch(s: &mut AppState, t: f64) {
    let enabled = s.store.prefs.background_fetch_enabled;
    let interval = s.store.prefs.background_fetch_interval_secs;
    if !enabled
        || interval == 0
        || s.fixture_mode
        || s.bg_tx.is_none()
        || cfg!(target_arch = "wasm32")
    {
        return;
    }
    if s.selected_repo().is_none_or(|r| r.remote_url.is_none()) {
        return;
    }
    if t - s.last_auto_fetch_secs < interval as f64 {
        return;
    }
    let Some(repo_path) = s.active_repo_path() else {
        return;
    };
    s.last_auto_fetch_secs = t;
    s.send_bg(BgCommand::Fetch { repo_path });
}

/// Keep the Changes tab pointed at a file that still exists and reload its diff.
fn refresh_changes_selection(s: &mut AppState) {
    s.selected_change_paths
        .retain(|path| s.status.files.iter().any(|file| &file.path == path));
    if s.viewing_stash {
        return;
    }
    let path = s
        .active_change_path
        .clone()
        .filter(|path| s.status.files.iter().any(|file| &file.path == path))
        .or_else(|| s.status.files.first().map(|file| file.path.clone()));
    if s.active_change_path.as_deref() != path.as_deref()
        && let Some(path) = &path
    {
        s.selected_change_paths.insert(path.clone());
    }
    s.active_change_path = path.clone();
    match path {
        Some(path) => request_working_diff(s, &path),
        None => s.active_diff = None,
    }
}

/// Keep a commit selected, loading its details when the current one left the history.
fn ensure_commit_selection(s: &mut AppState) {
    let selected = s
        .selected_commit_shas
        .first()
        .is_some_and(|sha| s.commits.iter().any(|commit| &commit.sha == sha));
    if selected {
        return;
    }
    s.selected_commit_shas.clear();
    s.commit_details = None;
    s.active_commit_file = None;
    s.commit_file_diff = None;
    if let Some(sha) = s.commits.first().map(|commit| commit.sha.clone()) {
        s.select_commit(sha, false, false);
    }
}

/// Store the snapshot's branch and dirtiness on the repository the list foldout shows.
fn cache_repo_state(s: &mut AppState, repo_path: &Path) {
    let branch = s.status.current_branch.clone().unwrap_or_default();
    let ahead = s.status.ahead_behind.ahead;
    let behind = s.status.ahead_behind.behind;
    let dirty = !s.status.files.is_empty();
    let index = s
        .store
        .repositories
        .iter()
        .position(|repo| repo.path == repo_path)
        .or_else(|| {
            let selected = s.store.selected_repo_id.as_ref()?;
            s.store
                .repositories
                .iter()
                .position(|repo| &repo.id == selected)
        });
    let Some(index) = index else {
        return;
    };
    let repo = &mut s.store.repositories[index];
    repo.cached_dirty = dirty;
    repo.cached_branch = branch;
    repo.cached_ahead = ahead;
    repo.cached_behind = behind;
}

/// Mirror an in-progress merge, rebase, cherry-pick or revert into the top banner.
fn sync_operation_banner(s: &mut AppState, tx: &mut Tx) {
    let banner = match &s.status.operation {
        RepoOperationState::None | RepoOperationState::Bisecting => None,
        RepoOperationState::Merging { conflicts, .. } => {
            Some(operation_banner("Merge", "committing the merge", conflicts))
        }
        RepoOperationState::Rebasing { conflicts, .. } => Some(operation_banner(
            "Rebase",
            "continuing the rebase",
            conflicts,
        )),
        RepoOperationState::CherryPicking { conflicts, .. } => Some(operation_banner(
            "Cherry-pick",
            "continuing the cherry-pick",
            conflicts,
        )),
        RepoOperationState::Reverting { conflicts, .. } => Some(operation_banner(
            "Revert",
            "continuing the revert",
            conflicts,
        )),
    };
    match banner {
        Some(banner) => {
            if s.banner != banner {
                s.banner = banner;
                tx.animated();
            }
        }
        None => {
            if matches!(s.banner, Banner::OperationInProgress { .. }) {
                s.banner = Banner::None;
                tx.animated();
            }
        }
    }
}

/// Banner describing an in-progress operation and how many files still conflict.
fn operation_banner(title: &str, action: &str, conflicts: &[ConflictFile]) -> Banner {
    let count = conflicts.len();
    let subtitle = if count == 0 {
        "No conflicted files.".to_string()
    } else {
        format!(
            "Resolve {count} conflicted file{} before {action}.",
            if count == 1 { "" } else { "s" }
        )
    };
    Banner::OperationInProgress {
        title: format!("{title} in progress"),
        subtitle,
        conflict_count: count,
    }
}

/// Worst conclusion across a commit's check runs, mirroring the API rollup.
fn check_rollup(runs: &[CheckRun]) -> Option<CheckStatus> {
    runs.iter()
        .map(|run| run.status)
        .max_by_key(|status| match *status {
            CheckStatus::Success => 0,
            CheckStatus::Skipped => 1,
            CheckStatus::Neutral => 2,
            CheckStatus::Cancelled => 3,
            CheckStatus::Pending => 4,
            CheckStatus::Failure => 5,
        })
}

/// Ask the worker for the diff of the file the Changes pane shows.
fn request_working_diff(s: &AppState, path: &str) {
    let Some(repo_path) = s.active_repo_path() else {
        return;
    };
    let Some(file) = s
        .status
        .files
        .iter()
        .find(|file| file.path == path)
        .cloned()
    else {
        return;
    };
    let seq = s.send_bg_tracked(BgCommand::LoadWorkingDiff {
        repo_path,
        file,
        hide_whitespace: s.store.prefs.hide_whitespace_changes,
        context_lines: s.context_lines_for(path),
        force_large: s.force_large_paths.contains(path),
    });
    s.pending_working_diff_seq.set(seq);
}

/// Ask the worker for the diff of the file the commit detail pane shows.
fn request_commit_file_diff(s: &AppState, path: &str) {
    let Some(repo_path) = s.active_repo_path() else {
        return;
    };
    let Some(details) = s.commit_details.as_ref() else {
        return;
    };
    let Some(file) = details.files.iter().find(|file| file.path == path).cloned() else {
        return;
    };
    let seq = s.send_bg_tracked(BgCommand::LoadCommitFileDiff {
        repo_path,
        commit_shas: details
            .commits
            .iter()
            .map(|commit| commit.sha.clone())
            .collect(),
        file,
        hide_whitespace: s.store.prefs.hide_whitespace_history,
        context_lines: s.context_lines_for(path),
        force_large: false,
    });
    s.pending_commit_diff_seq.set(seq);
}

/// Commands that hit remote git servers or the GitHub API and run on `graft-worker-net`
/// so slow network I/O never stalls local status/diffs or filesystem watching.
#[cfg(not(target_arch = "wasm32"))]
fn is_network_command(cmd: &BgCommand) -> bool {
    matches!(
        cmd,
        BgCommand::Fetch { .. }
            | BgCommand::Pull { .. }
            | BgCommand::Push { .. }
            | BgCommand::CloneRepo { .. }
            | BgCommand::PublishRepo { .. }
            | BgCommand::DiscoverGitHubAccount
            | BgCommand::AuthenticateAccount { .. }
            | BgCommand::FetchRemoteRepos { .. }
            | BgCommand::FetchPullRequests { .. }
            | BgCommand::FetchCheckRuns { .. }
            | BgCommand::RerunWorkflow { .. }
            | BgCommand::FetchAutocomplete { .. }
            | BgCommand::CreatePullRequest { .. }
            | BgCommand::PushTag { .. }
            | BgCommand::CheckoutPullRequest { .. }
            | BgCommand::DiscoverOriginAccount
            | BgCommand::LoginOriginBrowser { .. }
            | BgCommand::RerunCheckRun { .. }
            | BgCommand::FetchOriginRepoMeta { .. }
            | BgCommand::OriginSyncMirror { .. }
            | BgCommand::OriginPushLocal { .. }
            | BgCommand::OriginRepoDoctor { .. }
            | BgCommand::OriginStackAction { .. }
            | BgCommand::FetchOpenCodeModels { .. }
            | BgCommand::GenerateCommitMessage { .. }
    )
}

/// Local worker lane: handles fast local git commands, forwards network commands, and polls fs watcher.
#[cfg(not(target_arch = "wasm32"))]
fn local_worker_loop(cmd_rx: Receiver<BgRequest>, net_tx: Sender<BgRequest>, events: Events) {
    let (signal_tx, signal_rx) = mpsc::channel::<()>();
    let mut watched: Option<WatchedRepo> = None;

    loop {
        let request = if watched.is_some() {
            match cmd_rx.recv_timeout(FS_TICK) {
                Ok(req) => Some(req),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => break,
            }
        } else {
            match cmd_rx.recv() {
                Ok(req) => Some(req),
                Err(_) => break,
            }
        };

        if let Some(req) = request {
            if is_network_command(&req.cmd) {
                if let Err(err) = net_tx.send(req) {
                    tracing::warn!(%err, "network worker channel closed");
                }
            } else {
                let reply = events.ctx(req.generation, req.seq);
                run_command(req.cmd, reply, &mut watched, &signal_tx);
            }
        }

        let mut notified = false;
        while signal_rx.try_recv().is_ok() {
            notified = true;
        }
        if let Some(watched) = watched.as_mut() {
            if notified {
                watched.dirty = true;
                watched.last_event = Instant::now();
            }
            if watched.settled() {
                events.send(
                    0,
                    0,
                    BgEvent::FsChanged {
                        repo_path: watched.path.clone(),
                    },
                );
            }
        }
    }
}

/// Network worker lane: executes remote git and GitHub API calls concurrently with the local lane.
#[cfg(not(target_arch = "wasm32"))]
fn net_worker_loop(net_rx: Receiver<BgRequest>, events: Events) {
    let (dummy_tx, _dummy_rx) = mpsc::channel::<()>();
    let mut dummy_watched: Option<WatchedRepo> = None;
    while let Ok(req) = net_rx.recv() {
        let reply = events.ctx(req.generation, req.seq);
        run_command(req.cmd, reply, &mut dummy_watched, &dummy_tx);
    }
}

/// Execute one command, emitting the events it produces tagged with the request's envelope.
#[cfg(not(target_arch = "wasm32"))]
fn run_command(
    cmd: BgCommand,
    events: ReplyCtx<'_>,
    watched: &mut Option<WatchedRepo>,
    signals: &Sender<()>,
) {
    match cmd {
        BgCommand::BootstrapApp {
            initial_path,
            explicit,
        } => {
            let (mut store, warning) = persist::load_store_checked();
            let editors = persist::detect_external_editors();
            let shells = persist::detect_external_shells();
            if let Some(p) = initial_path
                && p.exists()
                && let Ok(repo) = remote_ops::inspect_local_repository(&p)
            {
                let id = repo.id.clone();
                if !store.repositories.iter().any(|r| r.id == id) {
                    store.repositories.insert(0, repo);
                }
                if explicit || store.selected_repo_id.is_none() {
                    store.selected_repo_id = Some(id);
                }
            }
            events.send(BgEvent::AppBootstrapped {
                store,
                editors,
                shells,
                warning,
            });
        }
        BgCommand::RefreshRepo {
            repo_path,
            default_branch,
            all_branches,
        } => match refresh_event(&repo_path, &default_branch, all_branches) {
            Ok(event) => events.send(event),
            Err(err) => events.send(failure(&err)),
        },
        BgCommand::LoadWorkingDiff {
            repo_path,
            file,
            hide_whitespace,
            context_lines,
            force_large,
        } => {
            let path = file.path.clone();
            match diff::read_working_tree_diff(
                &repo_path,
                &file,
                hide_whitespace,
                context_lines,
                force_large,
            ) {
                Ok(diff) => events.send(BgEvent::WorkingDiffLoaded { path, diff }),
                Err(err) => events.send(failure(&err)),
            }
        }
        BgCommand::LoadCommitDetails { repo_path, commits } => {
            match history::read_commit_details(&repo_path, &commits) {
                Ok(details) => events.send(BgEvent::CommitDetailsLoaded { details }),
                Err(err) => events.send(failure(&err)),
            }
        }
        BgCommand::LoadCommitFileDiff {
            repo_path,
            commit_shas,
            file,
            hide_whitespace,
            context_lines,
            force_large,
        } => {
            let path = file.path.clone();
            match diff::read_commit_file_diff(
                &repo_path,
                &commit_shas,
                &file,
                hide_whitespace,
                context_lines,
                force_large,
            ) {
                Ok(diff) => events.send(BgEvent::CommitFileDiffLoaded { path, diff }),
                Err(err) => events.send(failure(&err)),
            }
        }
        BgCommand::LoadStashFileDiff {
            repo_path,
            stash_ref,
            file,
            hide_whitespace,
        } => {
            let path = file.path.clone();
            match diff::read_stash_file_diff(&repo_path, &stash_ref, &file, hide_whitespace) {
                Ok(diff) => events.send(BgEvent::StashFileDiffLoaded { path, diff }),
                Err(err) => events.send(failure(&err)),
            }
        }
        BgCommand::LoadMoreCommits {
            repo_path,
            skip,
            search_query,
            all_branches,
        } => match history::read_commits_with_options(
            &repo_path,
            None,
            skip,
            COMMIT_PAGE,
            search_query.as_deref(),
            all_branches,
        ) {
            Ok(commits) => {
                let has_more = commits.len() >= COMMIT_PAGE;
                events.send(BgEvent::MoreCommitsLoaded { commits, has_more });
            }
            Err(err) => events.send(failure(&err)),
        },
        BgCommand::SearchCommits { repo_path, query } => {
            match history::read_commits(&repo_path, None, 0, COMMIT_PAGE, Some(&query)) {
                Ok(commits) => events.send(BgEvent::SearchCommitsLoaded { commits }),
                Err(err) => events.send(failure(&err)),
            }
        }
        BgCommand::CompareBranch {
            repo_path,
            base_branch,
        } => match history::compare_branch(&repo_path, &base_branch, COMMIT_PAGE) {
            Ok(compare) => events.send(BgEvent::BranchCompareLoaded { compare }),
            Err(err) => events.send(failure(&err)),
        },
        BgCommand::CreateCommit { repo_path, req } => {
            match commit_ops::create_commit(&repo_path, &req) {
                Ok(undo) => {
                    events.send(BgEvent::CommitCreated { undo });
                    events.send(BgEvent::ActionSucceeded {
                        message: "Committed changes".to_string(),
                        refresh: true,
                    });
                }
                Err(err) => events.send(BgEvent::ActionFailed {
                    message: format!("Commit failed: {err}"),
                    push_rejected: false,
                }),
            }
        }
        BgCommand::UndoLastCommit { repo_path } => {
            report(events, commit_ops::undo_last_commit(&repo_path), "");
        }
        BgCommand::RevertCommit { repo_path, sha } => {
            report(
                events,
                commit_ops::revert_commit(&repo_path, &sha),
                "Reverted commit",
            );
        }
        BgCommand::ResetToCommit {
            repo_path,
            sha,
            mode,
        } => {
            report(
                events,
                commit_ops::reset_to_commit(&repo_path, &sha, mode),
                "Reset to commit",
            );
        }
        BgCommand::CheckoutCommit { repo_path, sha } => {
            report(
                events,
                commit_ops::checkout_commit(&repo_path, &sha),
                "Checked out commit",
            );
        }
        BgCommand::CherryPick {
            repo_path,
            target_branch,
            shas,
        } => {
            report(
                events,
                commit_ops::cherry_pick_commits(&repo_path, &target_branch, &shas),
                "Cherry-picked commits",
            );
        }
        BgCommand::SquashCommits {
            repo_path,
            target_sha,
            source_shas,
            summary,
            description,
        } => {
            report(
                events,
                commit_ops::squash_commits(
                    &repo_path,
                    &target_sha,
                    &source_shas,
                    &summary,
                    &description,
                ),
                "Squashed commits",
            );
        }
        BgCommand::ReorderCommits {
            repo_path,
            moved_shas,
            before_sha,
        } => {
            report(
                events,
                commit_ops::reorder_commits(&repo_path, &moved_shas, before_sha.as_deref()),
                "Reordered commits",
            );
        }
        BgCommand::CreateBranch {
            repo_path,
            name,
            start_point,
        } => {
            report(
                events,
                branch_ops::create_branch(&repo_path, &name, start_point.as_deref()),
                "Created branch",
            );
        }
        BgCommand::SwitchBranch {
            repo_path,
            name,
            is_remote,
            stash_first,
        } => {
            report(
                events,
                branch_ops::switch_branch(&repo_path, &name, is_remote, stash_first),
                "Switched branch",
            );
        }
        BgCommand::RenameBranch {
            repo_path,
            old_name,
            new_name,
        } => {
            report(
                events,
                branch_ops::rename_branch(&repo_path, &old_name, &new_name),
                "Renamed branch",
            );
        }
        BgCommand::DeleteBranch {
            repo_path,
            name,
            force,
            delete_remote,
        } => {
            report(
                events,
                branch_ops::delete_branch(&repo_path, &name, force, delete_remote),
                "Deleted branch",
            );
        }
        BgCommand::PreviewMerge {
            repo_path,
            source_branch,
        } => match branch_ops::preview_merge(&repo_path, &source_branch) {
            Ok(preview) => events.send(BgEvent::MergePreviewLoaded { preview }),
            Err(err) => events.send(failure(&err)),
        },
        BgCommand::MergeBranch {
            repo_path,
            source_branch,
            squash,
        } => {
            report(
                events,
                branch_ops::merge_branch(&repo_path, &source_branch, squash),
                "Merged branch",
            );
        }
        BgCommand::RebaseBranch {
            repo_path,
            base_branch,
        } => {
            report(
                events,
                branch_ops::rebase_branch(&repo_path, &base_branch),
                "Rebased branch",
            );
        }
        BgCommand::ContinueOp { repo_path, op } => {
            let result = stage_resolved_conflicts(&repo_path)
                .and_then(|()| branch_ops::continue_operation(&repo_path, &op));
            report(events, result, "");
        }
        BgCommand::AbortOp { repo_path, op } => {
            report(events, branch_ops::abort_operation(&repo_path, &op), "");
        }
        BgCommand::ResolveConflict {
            repo_path,
            path,
            use_theirs,
        } => {
            report(
                events,
                branch_ops::resolve_conflict_side(&repo_path, &path, use_theirs),
                "",
            );
        }
        BgCommand::DiscardFiles {
            repo_path,
            files,
            permanently,
        } => {
            report(
                events,
                commit_ops::discard_files(&repo_path, &files, permanently),
                "Discarded changes",
            );
        }
        BgCommand::DiscardSelectedLines {
            repo_path,
            file,
            selection,
        } => {
            report(
                events,
                commit_ops::discard_selected_lines(&repo_path, &file, &selection),
                "Discarded selected lines",
            );
        }
        BgCommand::DiscardAll { repo_path } => {
            report(
                events,
                commit_ops::discard_all_changes(&repo_path),
                "Discarded all changes",
            );
        }
        BgCommand::CheckoutPullRequest {
            repo_path,
            number,
            head_ref,
            head_sha,
            head_repo_clone_url,
        } => {
            report(
                events,
                branch_ops::checkout_pull_request(
                    &repo_path,
                    number,
                    &head_ref,
                    &head_sha,
                    head_repo_clone_url.as_deref(),
                ),
                "Checked out pull request",
            );
        }
        BgCommand::IgnorePattern { repo_path, pattern } => {
            report(
                events,
                commit_ops::ignore_pattern(&repo_path, &pattern),
                "Updated .gitignore",
            );
        }
        BgCommand::StashAll {
            repo_path,
            branch_name,
        } => {
            report(
                events,
                commit_ops::stash_all_changes(&repo_path, &branch_name),
                "Stashed changes",
            );
        }
        BgCommand::RestoreStash {
            repo_path,
            index,
            drop_after,
        } => {
            report(
                events,
                commit_ops::restore_stash(&repo_path, index, drop_after),
                "Restored stash",
            );
        }
        BgCommand::DropStash { repo_path, index } => {
            report(
                events,
                commit_ops::drop_stash(&repo_path, index),
                "Deleted stash",
            );
        }
        BgCommand::CreateTag {
            repo_path,
            name,
            target_sha,
            message,
        } => {
            report(
                events,
                commit_ops::create_tag(&repo_path, &name, &target_sha, message.as_deref()),
                "Created tag",
            );
        }
        BgCommand::DeleteTag {
            repo_path,
            name,
            delete_remote,
        } => {
            report(
                events,
                commit_ops::delete_tag(&repo_path, &name, delete_remote),
                "Deleted tag",
            );
        }
        BgCommand::CreateWorktree {
            repo_path,
            target_path,
            branch_name,
            create_new_branch,
            start_point,
        } => {
            report(
                events,
                branch_ops::create_worktree(
                    &repo_path,
                    &target_path,
                    &branch_name,
                    create_new_branch,
                    start_point.as_deref(),
                ),
                "Created worktree",
            );
        }
        BgCommand::RenameWorktree {
            repo_path,
            old_path,
            new_name,
        } => {
            let run_path = worktree_command_path(&repo_path, &old_path);
            report(
                events,
                branch_ops::rename_worktree(&run_path, &old_path, &new_name),
                "Renamed worktree",
            );
        }
        BgCommand::DeleteWorktree {
            repo_path,
            path,
            force,
        } => {
            let run_path = worktree_command_path(&repo_path, &path);
            report(
                events,
                branch_ops::delete_worktree(&run_path, &path, force),
                "Removed worktree",
            );
        }
        BgCommand::ToggleLockWorktree {
            repo_path,
            path,
            lock,
        } => {
            let message = if lock {
                "Locked worktree"
            } else {
                "Unlocked worktree"
            };
            report(
                events,
                branch_ops::set_worktree_locked(&repo_path, &path, lock, None),
                message,
            );
        }
        BgCommand::Fetch { repo_path } => {
            let result = run_with_progress(events, |progress| {
                remote_ops::fetch(&repo_path, true, progress)
            });
            report(events, result, "");
        }
        BgCommand::Pull { repo_path, rebase } => {
            let result = run_with_progress(events, |progress| {
                remote_ops::pull(&repo_path, rebase, progress)
            });
            report(events, result, PULL_SUCCEEDED);
        }
        BgCommand::Push {
            repo_path,
            branch,
            set_upstream,
            force_with_lease,
        } => {
            let result = run_with_progress(events, |progress| {
                remote_ops::push(
                    &repo_path,
                    &branch,
                    set_upstream,
                    force_with_lease,
                    false,
                    progress,
                )
            });
            report(events, result, PUSH_SUCCEEDED);
        }
        BgCommand::CloneRepo {
            url,
            destination,
            token,
        } => {
            let result = run_with_progress(events, |progress| {
                remote_ops::clone_repository(&url, &destination, token.as_deref(), progress)
            });
            match result {
                Ok(repo) => {
                    events.send(BgEvent::RepoAdded(repo));
                    events.send(BgEvent::ActionSucceeded {
                        message: "Cloned repository".to_string(),
                        refresh: false,
                    });
                }
                Err(err) => events.send(failure(&err)),
            }
        }
        BgCommand::InitRepo { opts } => match remote_ops::init_repository(&opts) {
            Ok(repo) => {
                events.send(BgEvent::RepoAdded(repo));
                events.send(BgEvent::ActionSucceeded {
                    message: "Created repository".to_string(),
                    refresh: false,
                });
            }
            Err(err) => events.send(failure(&err)),
        },
        BgCommand::AddLocalRepo { path } => match remote_ops::inspect_local_repository(&path) {
            Ok(repo) => events.send(BgEvent::RepoAdded(repo)),
            Err(err) => events.send(failure(&err)),
        },
        BgCommand::PublishRepo {
            account,
            repo_path,
            opts,
        } => match github::publish_repository(&account, &repo_path, &opts) {
            Ok(_url) => {
                if let Ok(repo) = remote_ops::inspect_local_repository(&repo_path) {
                    events.send(BgEvent::RepoAdded(repo));
                }
                events.send(BgEvent::ActionSucceeded {
                    message: "Published repository".to_string(),
                    refresh: false,
                });
            }
            Err(err) => events.send(failure(&err)),
        },
        BgCommand::SaveRepoSettings {
            repo_path,
            remote_url,
            gitignore,
            user_name,
            user_email,
        } => {
            report(
                events,
                save_repo_settings(&repo_path, &remote_url, &gitignore, &user_name, &user_email),
                "",
            );
        }
        BgCommand::DiscoverGitHubAccount => {
            if let Some(account) = github::discover_gh_cli_account() {
                events.send(BgEvent::AccountDiscovered(account));
            }
        }
        BgCommand::AuthenticateAccount {
            endpoint,
            token,
            is_enterprise,
        } => match github::authenticate_token(&endpoint, &token, is_enterprise) {
            Ok(account) => events.send(BgEvent::AccountDiscovered(account)),
            Err(err) => events.send(failure(&err)),
        },
        BgCommand::FetchRemoteRepos { account } => match github::list_user_repos(&account) {
            Ok(repos) => events.send(BgEvent::RemoteReposLoaded(repos)),
            Err(err) => events.send(failure(&err)),
        },
        BgCommand::FetchPullRequests {
            account,
            owner,
            repo,
        } => {
            // Metadata refreshes run in the background; a failure must not toast over the user.
            if let Ok(pulls) = github::list_pull_requests(&account, &owner, &repo) {
                events.send(BgEvent::PullRequestsLoaded(pulls));
            }
        }
        BgCommand::FetchCheckRuns {
            account,
            owner,
            repo,
            sha,
        } => match github::list_check_runs(&account, &owner, &repo, &sha) {
            Ok(runs) => events.send(BgEvent::CheckRunsLoaded { sha, runs }),
            Err(err) => events.send(failure(&err)),
        },
        BgCommand::RerunWorkflow {
            account,
            owner,
            repo,
            run_id,
            failed_only,
        } => {
            report(
                events,
                github::rerun_workflow(&account, &owner, &repo, run_id, failed_only),
                "Re-ran workflow",
            );
        }
        BgCommand::FetchAutocomplete {
            account,
            owner,
            repo,
        } => {
            if let Ok(items) = github::fetch_autocomplete_items(&account, &owner, &repo) {
                events.send(BgEvent::AutocompleteLoaded(items));
            }
        }
        BgCommand::WatchRepo { repo_path } => {
            let already_watching = watched
                .as_ref()
                .is_some_and(|current| current.path == repo_path);
            if !already_watching {
                *watched = WatchedRepo::start(repo_path, signals.clone());
            }
        }
        BgCommand::LoadStashFiles {
            repo_path,
            stash_ref,
        } => match commit_ops::load_stash_files(&repo_path, &stash_ref) {
            Ok(files) => events.send(BgEvent::StashFilesLoaded { stash_ref, files }),
            Err(err) => events.send(failure(&err)),
        },
        BgCommand::PreviewRebase {
            repo_path,
            base_branch,
        } => match branch_ops::preview_rebase(&repo_path, &base_branch) {
            Ok(preview) => events.send(BgEvent::MergePreviewLoaded { preview }),
            Err(err) => events.send(failure(&err)),
        },
        BgCommand::ResolveConflictWith {
            repo_path,
            path,
            mode,
        } => {
            report(
                events,
                branch_ops::resolve_conflict_with(&repo_path, &path, mode),
                "Resolved conflict",
            );
        }
        BgCommand::PruneWorktrees { repo_path } => match branch_ops::prune_worktrees(&repo_path) {
            Ok(message) => events.send(BgEvent::ActionSucceeded {
                message,
                refresh: true,
            }),
            Err(err) => events.send(failure(&err)),
        },
        BgCommand::RewordCommit {
            repo_path,
            sha,
            summary,
            description,
        } => {
            report(
                events,
                commit_ops::reword_commit(&repo_path, &sha, &summary, &description),
                "Updated commit message",
            );
        }
        BgCommand::DropCommit { repo_path, sha } => {
            report(
                events,
                commit_ops::drop_commit(&repo_path, &sha),
                "Dropped commit",
            );
        }
        BgCommand::FixupCommit {
            repo_path,
            source_sha,
            target_sha,
        } => {
            report(
                events,
                commit_ops::fixup_commit(&repo_path, &source_sha, &target_sha),
                "Fixed up commit",
            );
        }
        BgCommand::LoadReflog { repo_path } => match commit_ops::read_reflog(&repo_path, 100) {
            Ok(entries) => events.send(BgEvent::ReflogLoaded(entries)),
            Err(err) => events.send(failure(&err)),
        },
        BgCommand::LoadFileHistory { repo_path, path } => {
            match history::read_file_history(&repo_path, &path, 100) {
                Ok(commits) => events.send(BgEvent::FileHistoryLoaded { path, commits }),
                Err(err) => events.send(failure(&err)),
            }
        }
        BgCommand::LoadConflictPreview { repo_path, path } => {
            match history::read_conflict_preview(&repo_path, &path, 120) {
                Ok(preview) => events.send(BgEvent::ConflictPreviewLoaded { path, preview }),
                Err(err) => events.send(failure(&err)),
            }
        }
        BgCommand::ListRemotes { repo_path } => match remote_ops::list_remotes(&repo_path) {
            Ok(remotes) => events.send(BgEvent::RemotesLoaded(remotes)),
            Err(err) => events.send(failure(&err)),
        },
        BgCommand::AddRemote {
            repo_path,
            name,
            url,
        } => {
            report(
                events,
                remote_ops::add_remote(&repo_path, &name, &url),
                "Added remote",
            );
        }
        BgCommand::SetRemoteUrl {
            repo_path,
            name,
            url,
        } => {
            report(
                events,
                remote_ops::set_remote_url(&repo_path, &name, &url),
                "Updated remote URL",
            );
        }
        BgCommand::RemoveRemote { repo_path, name } => {
            report(
                events,
                remote_ops::remove_remote(&repo_path, &name),
                "Removed remote",
            );
        }
        BgCommand::PushTag {
            repo_path,
            remote,
            tag,
        } => {
            report(
                events,
                remote_ops::push_tag(&repo_path, &remote, &tag),
                "Pushed tag",
            );
        }
        BgCommand::CreatePullRequest {
            account,
            owner,
            repo,
            opts,
        } => match github::create_pull_request(&account, &owner, &repo, &opts) {
            Ok(pr) => {
                let message = format!("Created PR #{}", pr.number);
                events.send(BgEvent::PullRequestCreated(pr));
                events.send(BgEvent::ActionSucceeded {
                    message,
                    refresh: false,
                });
            }
            Err(err) => events.send(failure(&err)),
        },
        BgCommand::LoadCommandLogs => {
            events.send(BgEvent::CommandLogsLoaded(git_exec::recent_command_logs()));
        }
        BgCommand::ClearCommandLogs => {
            git_exec::clear_command_logs();
            events.send(BgEvent::CommandLogsLoaded(Vec::new()));
        }
        BgCommand::DiscoverOriginAccount => {
            if let Some(account) = origin::discover_origin_cli_account() {
                events.send(BgEvent::AccountDiscovered(account));
            }
        }
        BgCommand::LoginOriginBrowser { hostname } => {
            match origin::login_browser(hostname.as_deref()) {
                Ok(account) => {
                    let message = format!("Signed in to Origin as {}", account.login);
                    events.send(BgEvent::AccountDiscovered(account));
                    events.send(BgEvent::ActionSucceeded {
                        message,
                        refresh: false,
                    });
                }
                Err(err) => events.send(failure(&err)),
            }
        }
        BgCommand::RerunCheckRun {
            account,
            owner,
            repo,
            check_run_id,
        } => {
            report(
                events,
                origin::rerequest_check_run(&account, &owner, &repo, &check_run_id),
                "Re-requested check run",
            );
        }
        BgCommand::FetchOriginRepoMeta {
            account,
            repo_id,
            owner,
            repo,
        } => {
            if let Ok(mirror_status) = origin::get_repo_mirror_status(&account, &owner, &repo) {
                events.send(BgEvent::OriginRepoMetaLoaded {
                    repo_id,
                    mirror_status,
                });
            }
        }
        BgCommand::OriginSyncMirror { account, repo_path } => {
            match origin::sync_mirror(account.as_ref(), &repo_path) {
                Ok(_) => events.send(BgEvent::ActionSucceeded {
                    message: "Synced Origin mirror".to_string(),
                    refresh: true,
                }),
                Err(err) => events.send(failure(&err)),
            }
        }
        BgCommand::OriginPushLocal { account, repo_path } => {
            match origin::push_local(account.as_ref(), &repo_path) {
                Ok(_) => events.send(BgEvent::ActionSucceeded {
                    message: "Pushed origin/* branches to Origin /local".to_string(),
                    refresh: true,
                }),
                Err(err) => events.send(failure(&err)),
            }
        }
        BgCommand::OriginRepoDoctor { account, repo_path } => {
            match origin::run_repo_doctor(account.as_ref(), &repo_path) {
                Ok(_) => {
                    if let Ok(repo) = remote_ops::inspect_local_repository(&repo_path) {
                        events.send(BgEvent::RepoAdded(repo));
                    }
                    events.send(BgEvent::ActionSucceeded {
                        message: "Updated repository remotes with origin repo doctor".to_string(),
                        refresh: true,
                    });
                }
                Err(err) => events.send(failure(&err)),
            }
        }
        BgCommand::OriginStackAction {
            account,
            repo_path,
            subcmd,
        } => match origin::stack_action(account.as_ref(), &repo_path, &subcmd) {
            Ok(_) => events.send(BgEvent::ActionSucceeded {
                message: format!("origin stack {subcmd} finished"),
                refresh: true,
            }),
            Err(err) => events.send(failure(&err)),
        },
        BgCommand::FetchOpenCodeModels { repo_path } => {
            match opencode::list_models(repo_path.as_deref()) {
                Ok(models) => events.send(BgEvent::OpenCodeModelsLoaded(models)),
                Err(err) => events.send(BgEvent::OpenCodeModelsFailed(err.to_string())),
            }
        }
        BgCommand::GenerateCommitMessage {
            repo_path,
            files,
            branch,
            model,
        } => match opencode::generate_commit_message(&repo_path, &files, &branch, &model) {
            Ok(msg) => events.send(BgEvent::CommitMessageGenerated(msg)),
            Err(err) => events.send(BgEvent::CommitMessageFailed(err.to_string())),
        },
    }
}

/// Read everything the Changes and History panes need for one repository snapshot.
#[cfg(not(target_arch = "wasm32"))]
fn refresh_event(repo_path: &Path, default_branch: &str, all_branches: bool) -> Result<BgEvent> {
    Ok(BgEvent::RepoRefreshed {
        repo_path: repo_path.to_path_buf(),
        status: status::read_status(repo_path)?,
        branches: branch_ops::list_branches(repo_path, default_branch)?,
        worktrees: branch_ops::list_worktrees(repo_path)?,
        commits: history::read_commits_with_options(
            repo_path,
            None,
            0,
            COMMIT_PAGE,
            None,
            all_branches,
        )?,
        tags: commit_ops::list_tags(repo_path)?,
        remotes: remote_ops::list_remotes(repo_path).unwrap_or_default(),
        gitignore: remote_ops::read_gitignore(repo_path),
        repo_user_name: git_exec::get_config(Some(repo_path), "user.name").unwrap_or_default(),
        repo_user_email: git_exec::get_config(Some(repo_path), "user.email").unwrap_or_default(),
        last_fetched_epoch: fetch_head_epoch(repo_path),
    })
}

/// Last fetch timestamp from `.git/FETCH_HEAD`'s modification time (also works for linked worktrees
/// and fetches triggered outside Graft).
#[cfg(not(target_arch = "wasm32"))]
fn fetch_head_epoch(repo_path: &Path) -> Option<i64> {
    let git_dir = git_exec::resolve_git_dir(repo_path).ok()?;
    let modified = std::fs::metadata(git_dir.join("FETCH_HEAD"))
        .ok()?
        .modified()
        .ok()?;
    let secs = modified
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_secs();
    i64::try_from(secs).ok()
}

/// Apply the Repository Settings dialog: origin URL, `.gitignore` and repository identity.
#[cfg(not(target_arch = "wasm32"))]
fn save_repo_settings(
    repo_path: &Path,
    remote_url: &str,
    gitignore: &str,
    user_name: &str,
    user_email: &str,
) -> Result<()> {
    if !remote_url.trim().is_empty() {
        remote_ops::set_origin_url(repo_path, remote_url.trim())?;
    }
    remote_ops::write_gitignore(repo_path, gitignore)?;
    if user_name.trim().is_empty() {
        git_exec::unset_config(Some(repo_path), "user.name")?;
    } else {
        git_exec::set_config(Some(repo_path), "user.name", user_name.trim())?;
    }
    if user_email.trim().is_empty() {
        git_exec::unset_config(Some(repo_path), "user.email")?;
    } else {
        git_exec::set_config(Some(repo_path), "user.email", user_email.trim())?;
    }
    Ok(())
}

/// Stage conflicted files already resolved in an editor; `--continue` refuses unstaged work.
#[cfg(not(target_arch = "wasm32"))]
fn stage_resolved_conflicts(repo_path: &Path) -> Result<()> {
    let status = status::read_status(repo_path)?;
    for file in status
        .files
        .iter()
        .filter(|file| file.status == FileStatusKind::Conflicted && file.conflict_markers == 0)
    {
        git_exec::run_git(
            repo_path,
            &["add", "--", &file.path],
            git_exec::DEFAULT_TIMEOUT,
        )?;
    }
    Ok(())
}

/// Directory a worktree delete or move runs from: the main worktree when it targets the checkout
/// we are in, since git cannot remove or move the directory its own process runs in.
#[cfg(not(target_arch = "wasm32"))]
fn worktree_command_path(repo_path: &Path, target: &Path) -> PathBuf {
    if repo_path != target {
        return repo_path.to_path_buf();
    }
    branch_ops::list_worktrees(repo_path)
        .ok()
        .and_then(|worktrees| worktrees.into_iter().find(|worktree| worktree.is_main))
        .map(|worktree| worktree.path)
        .unwrap_or_else(|| repo_path.to_path_buf())
}

/// Send the outcome of a command that only reports success or failure.
#[cfg(not(target_arch = "wasm32"))]
fn report<T>(events: ReplyCtx<'_>, result: Result<T>, message: &str) {
    match result {
        Ok(_) => events.send(BgEvent::ActionSucceeded {
            message: message.to_string(),
            refresh: true,
        }),
        Err(err) => events.send(failure(&err)),
    }
}

/// Map a core error to the failure event the UI understands.
#[cfg(not(target_arch = "wasm32"))]
fn failure(err: &GitError) -> BgEvent {
    BgEvent::ActionFailed {
        message: err.to_string(),
        push_rejected: matches!(err, GitError::PushRejectedNeedsPull { .. }),
    }
}

/// Run a network operation, streaming its progress into the UI until it ends.
#[cfg(not(target_arch = "wasm32"))]
fn run_with_progress<T>(
    events: ReplyCtx<'_>,
    run: impl FnOnce(&mut dyn FnMut(GitProgress)) -> Result<T>,
) -> Result<T> {
    let mut progress = |progress: GitProgress| events.send(BgEvent::Progress(Some(progress)));
    let result = run(&mut progress);
    events.send(BgEvent::Progress(None));
    result
}

/// Events on the way to the UI thread; every send wakes a resting app.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone)]
struct Events {
    tx: Sender<BgReply>,
    waker: Waker,
}

#[cfg(not(target_arch = "wasm32"))]
impl Events {
    fn send(&self, generation: u64, seq: u64, event: BgEvent) {
        if self
            .tx
            .send(BgReply {
                generation,
                seq,
                event,
            })
            .is_ok()
        {
            (self.waker)();
        }
    }

    fn ctx(&self, generation: u64, seq: u64) -> ReplyCtx<'_> {
        ReplyCtx {
            events: self,
            generation,
            seq,
        }
    }
}

/// Lightweight sender bound to one incoming request's generation and sequence number.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy)]
struct ReplyCtx<'a> {
    events: &'a Events,
    generation: u64,
    seq: u64,
}

#[cfg(not(target_arch = "wasm32"))]
impl ReplyCtx<'_> {
    fn send(&self, event: BgEvent) {
        self.events.send(self.generation, self.seq, event);
    }
}

/// The repository currently being watched, with its debounce window.
#[cfg(not(target_arch = "wasm32"))]
struct WatchedRepo {
    path: PathBuf,
    /// Kept alive for as long as the repository is watched.
    _watcher: RecommendedWatcher,
    dirty: bool,
    last_event: Instant,
}

#[cfg(not(target_arch = "wasm32"))]
impl WatchedRepo {
    /// Start watching `path`, ignoring churn that cannot change what the UI shows.
    fn start(path: PathBuf, signals: Sender<()>) -> Option<Self> {
        let handler = move |result: notify::Result<notify::Event>| {
            let Ok(event) = result else {
                return;
            };
            if matches!(event.kind, EventKind::Access(_)) {
                return;
            }
            if !event.paths.is_empty() && event.paths.iter().all(|path| is_ignored_path(path)) {
                return;
            }
            // The worker ignores signals once its receiver is gone.
            _ = signals.send(());
        };
        let mut watcher = match notify::recommended_watcher(handler) {
            Ok(watcher) => watcher,
            Err(err) => {
                tracing::warn!(%err, "failed to create filesystem watcher");
                return None;
            }
        };
        if let Err(err) = watcher.watch(&path, RecursiveMode::Recursive) {
            tracing::warn!(%err, path = %path.display(), "failed to watch repository");
            return None;
        }
        if let Ok(git_dir) = git_exec::resolve_git_dir(&path)
            && git_dir.exists()
            && !git_dir.starts_with(&path)
            && let Err(err) = watcher.watch(&git_dir, RecursiveMode::Recursive)
        {
            tracing::warn!(
                %err,
                git_dir = %git_dir.display(),
                "failed to watch linked worktree git dir"
            );
        }
        Some(Self {
            path,
            _watcher: watcher,
            dirty: false,
            last_event: Instant::now(),
        })
    }

    /// True once the changes have been quiet for the debounce window.
    fn settled(&mut self) -> bool {
        if !self.dirty || self.last_event.elapsed() < FS_DEBOUNCE {
            return false;
        }
        self.dirty = false;
        true
    }
}

/// Paths that never change what the UI shows: build output, dependencies, loose objects and
/// the index git rewrites on every status (which would otherwise refresh in a loop).
#[cfg(not(target_arch = "wasm32"))]
fn is_ignored_path(path: &Path) -> bool {
    let mut in_git_dir = false;
    for component in path.components() {
        let part = component.as_os_str();
        if part == "target"
            || part == "node_modules"
            || part == "dist"
            || part == ".next"
            || part == ".turbo"
            || part == "build"
            || part == "__pycache__"
            || part == ".venv"
        {
            return true;
        }
        if part == ".git" {
            in_git_dir = true;
        } else if in_git_dir
            && (part == "objects"
                || part == "index"
                || part == "index.lock"
                || part == "FETCH_HEAD"
                || part == "logs"
                || part == "COMMIT_EDITMSG"
                || part == "ORIG_HEAD")
        {
            return true;
        }
    }
    false
}
