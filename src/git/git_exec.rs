//! Bounded Git subprocess runner with timeout, progress parsing, and safe environment.

use std::borrow::Cow;
use std::collections::VecDeque;
use std::io::{Read, Write};
#[cfg(windows)]
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::{Child, ChildStdin, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use crate::git::model::{GitCommandLog, GitError, GitProgress, RepoHost, Result};

pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);
pub const NETWORK_TIMEOUT: Duration = Duration::from_secs(300);

/// How often the wait loops check for child exit and timeout expiry.
const POLL_INTERVAL: Duration = Duration::from_millis(5);

/// Windows `CREATE_NO_WINDOW` process creation flag: no console window ever flashes.
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Argument substrings that make an argument secret, and must not reach error messages.
const SENSITIVE_ARG_MARKERS: &[&str] = &["extraheader", "authorization", "credential", "token"];
/// Query-string parameter names whose values are scrubbed by `redact_text`.
const SENSITIVE_QUERY_PARAMS: &[&[u8]] = &[
    b"token",
    b"access_token",
    b"private_token",
    b"api_key",
    b"apikey",
    b"client_secret",
];
/// Known raw forge token prefixes scrubbed by `redact_text`.
const FORGE_TOKEN_PREFIXES: &[&str] = &[
    "ghp_",
    "gho_",
    "ghu_",
    "ghs_",
    "ghr_",
    "github_pat_",
    "oit_",
];
const MIN_BASIC_TOKEN_LEN: usize = 8;
const MIN_FORGE_TOKEN_BODY_LEN: usize = 10;

const MAX_PIPE_BYTES: usize = 64 * 1024 * 1024;
const MAX_STDERR_PIPE_BYTES: usize = 4 * 1024 * 1024;
const MAX_PROGRESS_LINE_BYTES: usize = 64 * 1024;
const MIN_READER_JOIN_WAIT: Duration = Duration::from_millis(500);
const MAX_READER_JOIN_WAIT: Duration = Duration::from_secs(5);

const MAX_COMMAND_LOGS: usize = 200;
const MAX_LOG_STDERR_CHARS: usize = 2000;
const MAX_LOG_STDOUT_CHARS: usize = 400;
const MAX_LOG_STDOUT_EXTEND_BYTES: usize = 1024;

static NEXT_LOG_ID: AtomicU64 = AtomicU64::new(1);
static COMMAND_LOGS: OnceLock<Mutex<VecDeque<GitCommandLog>>> = OnceLock::new();

#[derive(Clone, Debug)]
pub struct GitOutput {
    pub stdout: Vec<u8>,
    pub stderr: String,
    pub exit_code: i32,
}

impl GitOutput {
    pub fn stdout_str(&self) -> std::borrow::Cow<'_, str> {
        String::from_utf8_lossy(&self.stdout)
    }
}

/// Run a git command in `repo_path` with `timeout`, failing on non-zero exit.
pub fn run_git(repo_path: &Path, args: &[&str], timeout: Duration) -> Result<GitOutput> {
    let output = run_git_allow_fail(repo_path, args, timeout)?;
    if output.exit_code != 0 {
        return Err(classify_failure(args, &output));
    }
    Ok(output)
}

/// Run a git command allowing non-zero exit codes (returns `GitOutput` directly).
pub fn run_git_allow_fail(repo_path: &Path, args: &[&str], timeout: Duration) -> Result<GitOutput> {
    exec_git(repo_path, args, None, &[], timeout)
}

/// Run a git command allowing non-zero exit codes while capping stdout at `max_stdout_bytes`.
/// Returns `(output, truncated)`. When stdout exceeds `max_stdout_bytes`, the child is
/// terminated cleanly and `truncated` is `true`.
pub(crate) fn run_git_allow_fail_bounded(
    repo_path: &Path,
    args: &[&str],
    timeout: Duration,
    max_stdout_bytes: usize,
) -> Result<(GitOutput, bool)> {
    let started_at = Instant::now();
    let mut cmd = git_command(args, &[]);
    cmd.current_dir(repo_path);
    let mut child = cmd.spawn()?;

    let limit_hit = Arc::new(AtomicBool::new(false));
    let stdout = child
        .stdout
        .take()
        .map(|pipe| spawn_bounded_reader(pipe, max_stdout_bytes, Arc::clone(&limit_hit)));
    let stderr = child
        .stderr
        .take()
        .map(|pipe| spawn_reader(pipe, MAX_STDERR_PIPE_BYTES));

    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => {}
            Err(err) => {
                kill_and_reap(&mut child);
                drop(stdout);
                drop(stderr);
                return Err(err.into());
            }
        }
        if limit_hit.load(Ordering::Acquire) {
            kill_and_reap(&mut child);
            break None;
        }
        if start.elapsed() >= timeout {
            kill_and_reap(&mut child);
            drop(stdout);
            drop(stderr);
            return Err(GitError::Timeout {
                cmd: command_label(args),
                secs: timeout.as_secs(),
            });
        }
        thread::sleep(POLL_INTERVAL);
    };

    let join_deadline = reader_join_deadline(start, timeout);
    let Some(status) = status else {
        drop(stderr);
        let mut stdout = stdout
            .and_then(|rx| join_reader_bounded(rx, join_deadline).ok())
            .unwrap_or_default();
        stdout.truncate(max_stdout_bytes);
        return Ok((
            GitOutput {
                stdout,
                stderr: String::new(),
                exit_code: 0,
            },
            true,
        ));
    };

    let mut stdout = match stdout {
        Some(rx) => join_reader_bounded(rx, join_deadline)?,
        None => Vec::new(),
    };
    let stderr = match stderr {
        Some(rx) => join_reader_bounded(rx, join_deadline)?,
        None => Vec::new(),
    };
    let truncated = stdout.len() > max_stdout_bytes;
    if truncated {
        stdout.truncate(max_stdout_bytes);
    }
    let output = GitOutput {
        stdout,
        stderr: String::from_utf8_lossy(&stderr).into_owned(),
        exit_code: status.code().unwrap_or(-1),
    };
    if !truncated {
        record_command_log(
            Some(repo_path),
            args,
            output.exit_code,
            started_at.elapsed().as_millis() as u64,
            &output.stderr,
            &output.stdout,
        );
    }
    Ok((output, truncated))
}

/// Run a git command piping `stdin_bytes` to stdin and optional extra env vars.
pub fn run_git_with_stdin_env(
    repo_path: &Path,
    args: &[&str],
    stdin_bytes: Option<&[u8]>,
    extra_env: &[(&str, &str)],
    timeout: Duration,
) -> Result<GitOutput> {
    let output =
        run_git_with_stdin_env_allow_fail(repo_path, args, stdin_bytes, extra_env, timeout)?;
    if output.exit_code != 0 {
        return Err(GitError::CommandFailed {
            args: arg_list(args),
            code: output.exit_code,
            stderr: redact_text(&output.stderr).into_owned(),
        });
    }
    Ok(output)
}

/// Run a git command with optional stdin and extra env vars, allowing non-zero exit codes.
pub fn run_git_with_stdin_env_allow_fail(
    repo_path: &Path,
    args: &[&str],
    stdin_bytes: Option<&[u8]>,
    extra_env: &[(&str, &str)],
    timeout: Duration,
) -> Result<GitOutput> {
    exec_git(repo_path, args, stdin_bytes, extra_env, timeout)
}

/// Run a network git command streaming stderr progress lines to `on_progress`.
pub fn run_git_with_progress(
    repo_path: Option<&Path>,
    args: &[&str],
    extra_env: &[(&str, &str)],
    timeout: Duration,
    mut on_progress: impl FnMut(GitProgress),
) -> Result<GitOutput> {
    let started_at = Instant::now();
    let mut cmd = git_command(args, extra_env);
    if let Some(repo_path) = repo_path {
        cmd.current_dir(repo_path);
    }
    let mut child = cmd.spawn()?;

    let stdout = child
        .stdout
        .take()
        .map(|pipe| spawn_reader(pipe, MAX_STDERR_PIPE_BYTES));
    let (progress_tx, progress_rx) = mpsc::channel();
    let stderr = child
        .stderr
        .take()
        .map(|pipe| spawn_progress_reader(pipe, progress_tx));

    let status = wait_with_progress(&mut child, timeout, args, &progress_rx, &mut on_progress)?;

    let join_deadline = reader_join_deadline(started_at, timeout);
    let stdout = match stdout {
        Some(rx) => join_reader_bounded(rx, join_deadline)?,
        None => Vec::new(),
    };
    let stderr = match stderr {
        Some(rx) => join_reader_bounded(rx, join_deadline)?,
        None => String::new(),
    };
    // Progress lines queued while the child exited still belong to this operation.
    for progress in progress_rx.try_iter() {
        on_progress(progress);
    }

    let output = GitOutput {
        stdout,
        stderr,
        exit_code: status.code().unwrap_or(-1),
    };
    record_command_log(
        repo_path,
        args,
        output.exit_code,
        started_at.elapsed().as_millis() as u64,
        &output.stderr,
        &output.stdout,
    );
    if output.exit_code != 0 {
        return Err(classify_failure(args, &output));
    }
    Ok(output)
}

/// Parse a Git stderr progress line (e.g. "Receiving objects:  45% (12/27)") into fraction 0..=1.
pub fn parse_git_progress_line(line: &str) -> Option<(String, Option<f32>)> {
    let line = line.trim();
    let line = line.strip_prefix("remote: ").unwrap_or(line).trim();
    let (title, detail) = line.split_once(':')?;
    let title = title.trim();
    let detail = detail.trim();
    if title.is_empty() {
        return None;
    }
    if let Some(fraction) = parse_percentage(detail) {
        return Some((title.to_string(), Some(fraction)));
    }
    // Counts without a percentage (e.g. "Enumerating objects: 42") are indeterminate.
    if detail.starts_with(|c: char| c.is_ascii_digit()) {
        return Some((line.to_string(), None));
    }
    None
}

/// Read a single git config value (repo or global).
pub fn get_config(repo_path: Option<&Path>, key: &str) -> Option<String> {
    let mut args = vec!["config"];
    if repo_path.is_none() {
        args.push("--global");
    }
    args.push("--get");
    args.push("--");
    args.push(key);

    let dir = repo_path.unwrap_or(Path::new("."));
    let output = run_git_allow_fail(dir, &args, DEFAULT_TIMEOUT).ok()?;
    if output.exit_code != 0 {
        return None;
    }
    Some(output.stdout_str().trim().to_string())
}

/// Set a single git config value (repo or global).
pub fn set_config(repo_path: Option<&Path>, key: &str, value: &str) -> Result<()> {
    let mut args = vec!["config"];
    if repo_path.is_none() {
        args.push("--global");
    }
    args.push("--");
    args.push(key);
    args.push(value);

    let dir = repo_path.unwrap_or(Path::new("."));
    run_git(dir, &args, DEFAULT_TIMEOUT)?;
    Ok(())
}

/// Unset all values for a git config key (repo or global).
/// Exit code 5 (key does not exist) is ignored.
pub fn unset_config(repo_path: Option<&Path>, key: &str) -> Result<()> {
    let mut args = vec!["config"];
    if repo_path.is_none() {
        args.push("--global");
    }
    args.push("--unset-all");
    args.push("--");
    args.push(key);

    let dir = repo_path.unwrap_or(Path::new("."));
    let output = run_git_allow_fail(dir, &args, DEFAULT_TIMEOUT)?;
    if output.exit_code != 0 && output.exit_code != 5 {
        return Err(classify_failure(&args, &output));
    }
    Ok(())
}

/// Validate a Git ref or branch name to reject flag injection and illegal ref syntax.
pub fn validate_ref_name(name: &str) -> Result<()> {
    if name.is_empty() || name.trim().is_empty() {
        return Err(GitError::InvalidInput(
            "ref name cannot be empty".to_string(),
        ));
    }
    if name == "@" {
        return Err(GitError::InvalidInput("ref name cannot be '@'".to_string()));
    }
    if name.starts_with('-') {
        return Err(GitError::InvalidInput(format!(
            "ref name cannot start with '-': {name}"
        )));
    }
    if name.starts_with('.') || name.ends_with('.') {
        return Err(GitError::InvalidInput(format!(
            "ref name cannot start or end with '.': {name}"
        )));
    }
    if name.starts_with('/') || name.ends_with('/') {
        return Err(GitError::InvalidInput(format!(
            "ref name cannot start or end with '/': {name}"
        )));
    }
    if name.ends_with(".lock") {
        return Err(GitError::InvalidInput(format!(
            "ref name cannot end with '.lock': {name}"
        )));
    }
    if name
        .split('/')
        .any(|comp| comp.starts_with('.') || comp.ends_with(".lock"))
    {
        return Err(GitError::InvalidInput(format!(
            "ref name contains invalid path component: {name}"
        )));
    }
    if name.contains("..") || name.contains("@{") || name.contains("//") {
        return Err(GitError::InvalidInput(format!(
            "ref name contains invalid sequence: {name}"
        )));
    }
    if name.bytes().any(|b| {
        b <= 0x20 || b == 0x7f || matches!(b, b'\\' | b'~' | b'^' | b':' | b'?' | b'*' | b'[')
    }) {
        return Err(GitError::InvalidInput(format!(
            "ref name contains invalid character: {name}"
        )));
    }
    Ok(())
}

/// Return recent recorded git commands, newest first.
pub fn recent_command_logs() -> Vec<GitCommandLog> {
    let logs = command_logs()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    logs.iter().rev().cloned().collect()
}

/// Clear all recorded git commands from the in-memory ring buffer.
pub fn clear_command_logs() {
    let mut logs = command_logs()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    logs.clear();
}

fn command_logs() -> &'static Mutex<VecDeque<GitCommandLog>> {
    COMMAND_LOGS.get_or_init(|| Mutex::new(VecDeque::with_capacity(MAX_COMMAND_LOGS)))
}

fn should_log_command(args: &[&str], exit_code: i32) -> bool {
    if exit_code != 0 {
        return true;
    }
    match args.first().copied() {
        Some("rev-parse") => false,
        Some("config") if args.contains(&"--get") => false,
        _ => true,
    }
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    text.chars().take(max_chars).collect()
}

/// Record an external forge CLI command (e.g. `origin`) into the shared command log ring buffer.
pub fn record_external_command_log(
    repo_name: &str,
    command: &str,
    exit_code: i32,
    duration_ms: u64,
    stdout: &str,
    stderr: &str,
) {
    let stderr = redact_text(stderr);
    let stdout = redact_text(stdout);
    let entry = GitCommandLog {
        id: NEXT_LOG_ID.fetch_add(1, Ordering::Relaxed),
        command: redact_text(command).into_owned(),
        repo_name: repo_name.to_string(),
        exit_code,
        duration_ms,
        stderr: truncate_chars(&stderr, MAX_LOG_STDERR_CHARS),
        stdout_preview: truncate_chars(&stdout, MAX_LOG_STDOUT_CHARS),
        timestamp_epoch: jiff::Timestamp::now().as_second(),
    };
    push_command_log(entry);
}

fn push_command_log(entry: GitCommandLog) {
    let mut logs = command_logs()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if logs.len() >= MAX_COMMAND_LOGS {
        logs.pop_front();
    }
    logs.push_back(entry);
}

fn record_command_log(
    repo_path: Option<&Path>,
    args: &[&str],
    exit_code: i32,
    duration_ms: u64,
    stderr: &str,
    stdout: &[u8],
) {
    if !should_log_command(args, exit_code) {
        return;
    }
    let repo_name = repo_path
        .and_then(Path::file_name)
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let base_end = stdout.len().min(MAX_LOG_STDOUT_CHARS * 4);
    let max_end = stdout.len().min(base_end + MAX_LOG_STDOUT_EXTEND_BYTES);
    let mut preview_end = base_end;
    while preview_end < max_end
        && !stdout[preview_end].is_ascii_whitespace()
        && !matches!(stdout[preview_end], b'\'' | b'"' | b'\0')
    {
        preview_end += 1;
    }
    let preview_bytes = &stdout[..preview_end];
    let stdout_text = String::from_utf8_lossy(preview_bytes);
    let stderr = redact_text(stderr);
    let stdout_redacted = redact_text(&stdout_text);
    let entry = GitCommandLog {
        id: NEXT_LOG_ID.fetch_add(1, Ordering::Relaxed),
        command: command_label(args),
        repo_name,
        exit_code,
        duration_ms,
        stderr: truncate_chars(&stderr, MAX_LOG_STDERR_CHARS),
        stdout_preview: truncate_chars(&stdout_redacted, MAX_LOG_STDOUT_CHARS),
        timestamp_epoch: jiff::Timestamp::now().as_second(),
    };
    push_command_log(entry);
}

fn decode_git_path(stdout: &[u8], repo_path: &Path) -> Result<std::path::PathBuf> {
    let bytes = match stdout.strip_suffix(b"\n") {
        Some(rest) => rest.strip_suffix(b"\r").unwrap_or(rest),
        None => stdout,
    };
    if bytes.is_empty() {
        return Err(GitError::NotARepository(repo_path.to_path_buf()));
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        Ok(std::path::PathBuf::from(std::ffi::OsStr::from_bytes(bytes)))
    }
    #[cfg(not(unix))]
    {
        let text = std::str::from_utf8(bytes)
            .map_err(|_| GitError::InvalidInput("git returned a non-UTF-8 path".to_string()))?;
        Ok(std::path::PathBuf::from(text))
    }
}

/// Resolve the git common directory / .git path for a working tree (supports worktrees).
pub fn resolve_git_dir(repo_path: &Path) -> Result<std::path::PathBuf> {
    let output = run_git(repo_path, &["rev-parse", "--git-dir"], DEFAULT_TIMEOUT)?;
    let path = decode_git_path(&output.stdout, repo_path)?;
    if path.is_absolute() {
        Ok(path)
    } else {
        Ok(repo_path.join(path))
    }
}

/// Resolve repository root (show-toplevel) from any directory inside a repo.
pub fn resolve_toplevel(path: &Path) -> Result<std::path::PathBuf> {
    if !path.exists() {
        return Err(GitError::MissingRepository(path.to_path_buf()));
    }
    let output = run_git_allow_fail(path, &["rev-parse", "--show-toplevel"], DEFAULT_TIMEOUT)?;
    if output.exit_code != 0 {
        return Err(GitError::NotARepository(path.to_path_buf()));
    }
    decode_git_path(&output.stdout, path)
}

/// Return `true` when `host` is a Cursor Origin forge hostname (production, staging, test,
/// or a subdomain under any of them).
pub fn is_origin_host(host: &str) -> bool {
    let lower = host.trim().to_ascii_lowercase();
    const BASES: &[&str] = &[
        "origin.cursor.com",
        "origin-staging.cursor.com",
        "origin-test.cursor.com",
    ];
    BASES.iter().any(|base| {
        lower == *base
            || lower
                .strip_suffix(base)
                .is_some_and(|prefix| prefix.ends_with('.'))
    })
}

/// Parse owner/repo from a GitHub or Cursor Origin HTTPS/SSH remote URL.
pub fn parse_github_remote(url: &str) -> crate::git::model::RepoHost {
    let Some((host, path)) = split_remote_url(url.trim()) else {
        return RepoHost::Other;
    };
    if is_origin_host(host) {
        let path = path.trim_start_matches('/');
        let path = path.strip_prefix("git/").unwrap_or(path);
        let path = path.trim_end_matches('/');
        let path = path.strip_suffix("/local").unwrap_or(path);
        let path = path.strip_suffix(".git").unwrap_or(path);
        let mut segments = path.split('/').filter(|segment| !segment.is_empty());
        let (Some(owner), Some(name), None) = (segments.next(), segments.next(), segments.next())
        else {
            return RepoHost::Other;
        };
        return RepoHost::Origin {
            owner: owner.to_string(),
            name: name.to_string(),
            host: host.to_ascii_lowercase(),
        };
    }
    let path = path.trim_end_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    let mut segments = path.split('/').filter(|segment| !segment.is_empty());
    let (Some(owner), Some(name), None) = (segments.next(), segments.next(), segments.next())
    else {
        return RepoHost::Other;
    };
    let enterprise_host = if host.eq_ignore_ascii_case("github.com") {
        None
    } else {
        Some(host.to_string())
    };
    RepoHost::GitHub {
        owner: owner.to_string(),
        name: name.to_string(),
        enterprise_host,
    }
}

/// Build a `git` command with the safe environment and UTF-8-preserving quoting.
fn git_command(args: &[&str], extra_env: &[(&str, &str)]) -> Command {
    let mut cmd = Command::new("git");
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd.arg("-c").arg("core.quotepath=false");
    cmd.args(args);
    cmd.env("GIT_TERMINAL_PROMPT", "0");
    cmd.env("LC_ALL", "C");
    for (key, value) in extra_env {
        cmd.env(key, value);
    }
    cmd.stdin(Stdio::null());
    cmd.stdout(Stdio::piped());
    cmd.stderr(Stdio::piped());
    cmd
}

/// Spawn `git`, drain stdout and stderr on separate threads, and enforce `timeout`.
fn exec_git(
    repo_path: &Path,
    args: &[&str],
    stdin_bytes: Option<&[u8]>,
    extra_env: &[(&str, &str)],
    timeout: Duration,
) -> Result<GitOutput> {
    let started_at = Instant::now();
    let mut cmd = git_command(args, extra_env);
    cmd.current_dir(repo_path);
    if stdin_bytes.is_some() {
        cmd.stdin(Stdio::piped());
    }
    let mut child = cmd.spawn()?;

    let stdout = child
        .stdout
        .take()
        .map(|pipe| spawn_reader(pipe, MAX_PIPE_BYTES));
    let stderr = child
        .stderr
        .take()
        .map(|pipe| spawn_reader(pipe, MAX_STDERR_PIPE_BYTES));
    let stdin = match (stdin_bytes, child.stdin.take()) {
        (Some(bytes), Some(pipe)) => Some(spawn_writer(pipe, bytes.to_vec())),
        _ => None,
    };

    let status = match wait_for_child(&mut child, timeout, args) {
        Ok(status) => status,
        Err(err) => {
            // Do not join: a descendant process may still hold the pipe open.
            drop(stdout);
            drop(stderr);
            drop(stdin);
            return Err(err);
        }
    };

    let join_deadline = reader_join_deadline(started_at, timeout);
    let stdout = match stdout {
        Some(rx) => join_reader_bounded(rx, join_deadline)?,
        None => Vec::new(),
    };
    let stderr = match stderr {
        Some(rx) => join_reader_bounded(rx, join_deadline)?,
        None => Vec::new(),
    };
    if let Some(rx) = stdin {
        join_reader_bounded(rx, join_deadline)?;
    }

    let output = GitOutput {
        stdout,
        stderr: String::from_utf8_lossy(&stderr).into_owned(),
        exit_code: status.code().unwrap_or(-1),
    };
    record_command_log(
        Some(repo_path),
        args,
        output.exit_code,
        started_at.elapsed().as_millis() as u64,
        &output.stderr,
        &output.stdout,
    );
    Ok(output)
}

/// Terminate a child process and reap its exit status so it cannot leak as a zombie.
fn kill_and_reap(child: &mut Child) {
    drop(child.kill());
    drop(child.wait());
}

/// Poll until the child exits, killing and reaping it once `timeout` elapses.
fn wait_for_child(child: &mut Child, timeout: Duration, args: &[&str]) -> Result<ExitStatus> {
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Ok(status),
            Ok(None) => {}
            Err(err) => {
                kill_and_reap(child);
                return Err(err.into());
            }
        }
        if start.elapsed() >= timeout {
            kill_and_reap(child);
            return Err(GitError::Timeout {
                cmd: command_label(args),
                secs: timeout.as_secs(),
            });
        }
        thread::sleep(POLL_INTERVAL);
    }
}

/// Poll until the child exits while forwarding queued progress updates to `on_progress`.
fn wait_with_progress(
    child: &mut Child,
    timeout: Duration,
    args: &[&str],
    progress: &mpsc::Receiver<GitProgress>,
    on_progress: &mut impl FnMut(GitProgress),
) -> Result<ExitStatus> {
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Ok(status),
            Ok(None) => {}
            Err(err) => {
                kill_and_reap(child);
                return Err(err.into());
            }
        }
        if start.elapsed() >= timeout {
            kill_and_reap(child);
            return Err(GitError::Timeout {
                cmd: command_label(args),
                secs: timeout.as_secs(),
            });
        }
        match progress.recv_timeout(POLL_INTERVAL) {
            Ok(event) => on_progress(event),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => thread::sleep(POLL_INTERVAL),
        }
    }
}

/// Read up to `max_bytes + 1` bytes from a child pipe, closing the pipe and signaling
/// `truncated` immediately if the output exceeds `max_bytes`.
fn spawn_bounded_reader<R: Read + Send + 'static>(
    pipe: R,
    max_bytes: usize,
    truncated: Arc<AtomicBool>,
) -> mpsc::Receiver<std::io::Result<Vec<u8>>> {
    let (tx, rx) = mpsc::channel();
    let limit = max_bytes.saturating_add(1) as u64;
    thread::spawn(move || {
        let result = (|| {
            let mut output = Vec::new();
            let mut limited = pipe.take(limit);
            limited.read_to_end(&mut output)?;
            drop(limited.into_inner());
            if output.len() > max_bytes {
                truncated.store(true, Ordering::Release);
            }
            Ok(output)
        })();
        drop(tx.send(result));
    });
    rx
}

/// Read a child pipe to EOF on its own thread so large output cannot fill the OS pipe buffer,
/// retaining at most `max_bytes` while continuing to drain any excess bytes until EOF.
fn spawn_reader<R: Read + Send + 'static>(
    mut pipe: R,
    max_bytes: usize,
) -> mpsc::Receiver<std::io::Result<Vec<u8>>> {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut output = Vec::new();
        let mut buf = [0u8; 8192];
        let result = loop {
            match pipe.read(&mut buf) {
                Ok(0) => break Ok(output),
                Ok(read) => {
                    let remaining = max_bytes.saturating_sub(output.len());
                    if remaining > 0 {
                        output.extend_from_slice(&buf[..read.min(remaining)]);
                    }
                }
                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(err) => break Err(err),
            }
        };
        drop(tx.send(result));
    });
    rx
}

/// Feed stdin from its own thread so a large patch cannot deadlock against stdout and stderr.
fn spawn_writer(mut pipe: ChildStdin, bytes: Vec<u8>) -> mpsc::Receiver<std::io::Result<()>> {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let result = match pipe.write_all(&bytes).and_then(|()| pipe.flush()) {
            // The child may exit before reading all of stdin; its exit status is the real result.
            Err(err) if err.kind() == std::io::ErrorKind::BrokenPipe => Ok(()),
            result => result,
        };
        drop(pipe);
        drop(tx.send(result));
    });
    rx
}

/// Read stderr in real time, forwarding parsed progress and collecting capped text.
fn spawn_progress_reader<R: Read + Send + 'static>(
    mut pipe: R,
    progress: mpsc::Sender<GitProgress>,
) -> mpsc::Receiver<std::io::Result<String>> {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let result = (|| {
            let mut stderr = String::new();
            let mut line = Vec::new();
            let mut line_overflowed = false;
            let mut buf = [0u8; 8192];
            loop {
                let read = match pipe.read(&mut buf) {
                    Ok(0) => break,
                    Ok(read) => read,
                    Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(err) => return Err(err),
                };
                for &byte in &buf[..read] {
                    if byte == b'\r' || byte == b'\n' {
                        if line_overflowed {
                            line_overflowed = false;
                        } else if !flush_stderr_line(&mut line, &mut stderr, &progress) {
                            return Ok(stderr);
                        }
                    } else if !line_overflowed {
                        if line.len() < MAX_PROGRESS_LINE_BYTES {
                            line.push(byte);
                        } else {
                            line.clear();
                            line_overflowed = true;
                        }
                    }
                }
            }
            if !line_overflowed {
                flush_stderr_line(&mut line, &mut stderr, &progress);
            }
            Ok(stderr)
        })();
        drop(tx.send(result));
    });
    rx
}

/// Emit one completed stderr line and append it to the collected text (up to `MAX_STDERR_PIPE_BYTES`).
/// Returns false once the progress receiver is gone.
fn flush_stderr_line(
    line: &mut Vec<u8>,
    stderr: &mut String,
    progress: &mpsc::Sender<GitProgress>,
) -> bool {
    if line.is_empty() {
        return true;
    }
    let text = String::from_utf8_lossy(line);
    let text = text.trim_end();
    if !text.is_empty() {
        if let Some(event) = progress_from_line(text)
            && progress.send(event).is_err()
        {
            return false;
        }
        let remaining = MAX_STDERR_PIPE_BYTES.saturating_sub(stderr.len());
        if remaining > 0 {
            let mut take = text.len().min(remaining);
            while take > 0 && !text.is_char_boundary(take) {
                take -= 1;
            }
            stderr.push_str(&text[..take]);
            if take == text.len() && stderr.len() < MAX_STDERR_PIPE_BYTES {
                stderr.push('\n');
            }
        }
    }
    line.clear();
    true
}

/// Build a progress update from one stderr line.
fn progress_from_line(line: &str) -> Option<GitProgress> {
    let (title, fraction) = parse_git_progress_line(line)?;
    Some(GitProgress {
        title,
        description: line.to_string(),
        fraction,
    })
}

/// Compute the bounded deadline for draining child pipes after the process exits.
fn reader_join_deadline(started_at: Instant, timeout: Duration) -> Instant {
    let now = Instant::now();
    let remaining = timeout.saturating_sub(now.saturating_duration_since(started_at));
    now + remaining.clamp(MIN_READER_JOIN_WAIT, MAX_READER_JOIN_WAIT)
}

/// Wait for a reader or writer thread up to `deadline`, detaching it on timeout so an inherited
/// pipe held open by a descendant cannot deadlock the caller.
fn join_reader_bounded<T>(
    rx: mpsc::Receiver<std::io::Result<T>>,
    deadline: Instant,
) -> std::io::Result<T> {
    let wait = deadline.saturating_duration_since(Instant::now());
    match rx.recv_timeout(wait) {
        Ok(result) => result,
        Err(mpsc::RecvTimeoutError::Timeout) => Err(std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            "timed out waiting for git subprocess pipe to close",
        )),
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            Err(std::io::Error::other("git subprocess thread panicked"))
        }
    }
}

/// Map a failed command to a specific error, falling back to `CommandFailed`.
fn classify_failure(args: &[&str], output: &GitOutput) -> GitError {
    let lower = output.stderr.to_lowercase();
    if lower.contains("authentication failed") || lower.contains("could not read username") {
        return GitError::AuthRequired {
            host: auth_host(&output.stderr),
        };
    }
    if args.first().copied() == Some("push") {
        let rejected = lower.contains("non-fast-forward")
            || lower.contains("fetch first")
            || lower.contains("rejected")
            || lower.contains("stale info");
        if rejected {
            return GitError::PushRejectedNeedsPull {
                stderr: redact_text(&output.stderr).into_owned(),
            };
        }
    }
    GitError::CommandFailed {
        args: arg_list(args),
        code: output.exit_code,
        stderr: redact_text(&output.stderr).into_owned(),
    }
}

/// Host named in a Git authentication error, for `GitError::AuthRequired`.
fn auth_host(stderr: &str) -> String {
    let bytes = stderr.as_bytes();
    let matched = ["https://", "http://", "ssh://", "git@"]
        .iter()
        .find_map(|&marker| {
            let pos = find_ascii_case_insensitive(bytes, marker.as_bytes(), 0)?;
            Some((marker, &stderr[pos + marker.len()..]))
        });
    let Some((marker, remainder)) = matched else {
        return "remote".to_string();
    };
    let host = if marker == "git@" {
        let token = remainder
            .split(['/', '?', '#', '\'', '"', ' ', '\t', '\r', '\n'])
            .next()
            .unwrap_or(remainder);
        if let Some(end) = token.strip_prefix('[').and_then(|s| s.find(']')) {
            &token[..=end + 1]
        } else {
            token.split(':').next().unwrap_or(token)
        }
    } else {
        let authority = remainder
            .split(['/', '?', '#', '\'', '"', ' ', '\t', '\r', '\n'])
            .next()
            .unwrap_or(remainder);
        let host_port = authority.rsplit('@').next().unwrap_or(authority);
        if let Some(end) = host_port.strip_prefix('[').and_then(|s| s.find(']')) {
            &host_port[..=end + 1]
        } else {
            host_port.split(':').next().unwrap_or(host_port)
        }
    };
    if host.is_empty() {
        "remote".to_string()
    } else {
        host.to_string()
    }
}

/// Percentage at the start of a progress detail such as `72% (144/200)` as a fraction.
fn parse_percentage(detail: &str) -> Option<f32> {
    let before = detail.split_once('%')?.0.trim_end();
    let number_start = before
        .char_indices()
        .rev()
        .find(|(_, c)| !c.is_ascii_digit() && *c != '.')
        .map_or(0, |(index, c)| index + c.len_utf8());
    if before
        .get(..number_start)
        .is_some_and(|head| head.ends_with('-'))
    {
        return None;
    }
    let percent: f32 = before[number_start..].parse().ok()?;
    if !percent.is_finite() || !(0.0..=100.0).contains(&percent) {
        return None;
    }
    Some(percent / 100.0)
}

/// Split an SCP-like `user@host:path` remote URL into `(user_host, path)`,
/// keeping bracketed IPv6 hosts such as `git@[::1]:owner/repo.git` intact.
pub(crate) fn split_scp_remote_url(url: &str) -> Option<(&str, &str)> {
    if let Some((user, after_at)) = url.split_once('@')
        && !user.contains([':', '/', '\\'])
        && let Some(after_bracket) = after_at.strip_prefix('[')
    {
        let close = after_bracket.find("]:")?;
        if close == 0 || after_bracket[..close].contains(['[', ']']) {
            return None;
        }
        // Account for '@', '[', and ']' around the bracketed host.
        let colon = user.len() + close + 3;
        return Some((&url[..colon], &url[colon + 1..]));
    }
    url.split_once(':')
}

/// Split a remote URL into host and path, supporting `https://`, `http://`, `ssh://` and scp-like forms.
fn split_remote_url(url: &str) -> Option<(&str, &str)> {
    let (authority, path) = if let Some((scheme, rest)) = url.split_once("://") {
        if !(scheme.eq_ignore_ascii_case("https")
            || scheme.eq_ignore_ascii_case("http")
            || scheme.eq_ignore_ascii_case("ssh"))
        {
            return None;
        }
        rest.split_once('/')?
    } else {
        let (authority, path) = split_scp_remote_url(url)?;
        if !authority.contains('@') || authority.contains('/') {
            return None;
        }
        (authority, path)
    };
    // Strip user info (`git@`) and an optional port from the authority.
    let host = authority.rsplit('@').next().unwrap_or(authority);
    let host = if let Some(inner) = host.strip_prefix('[') {
        let end = inner.find(']')?;
        let after = &inner[end + 1..];
        if end == 0 || (!after.is_empty() && !after.starts_with(':')) {
            return None;
        }
        &host[..=end + 1]
    } else {
        host.split(':').next().unwrap_or(host)
    };
    if host.is_empty() {
        None
    } else {
        Some((host, path))
    }
}

/// Display form of a git command for error messages, with secrets redacted.
fn command_label(args: &[&str]) -> String {
    if args.is_empty() {
        "git".to_string()
    } else {
        format!("git {}", redact_args(args).join(" "))
    }
}

/// Argument list for error messages, with secrets redacted.
pub(crate) fn arg_list(args: &[&str]) -> Vec<String> {
    redact_args(args).into_iter().map(Cow::into_owned).collect()
}

fn redact_args<'a>(args: &[&'a str]) -> Vec<Cow<'a, str>> {
    let mut out = Vec::with_capacity(args.len());
    let mut prev_was_config_flag = false;
    let mut skip_next_subcommand_arg = false;
    let mut subcommand_seen = false;
    let mut in_config_subcommand = false;
    let mut after_double_dash = false;
    let mut redact_next = false;
    for (i, &arg) in args.iter().enumerate() {
        if redact_next {
            out.push(Cow::Borrowed("<redacted>"));
            redact_next = false;
            prev_was_config_flag = false;
            skip_next_subcommand_arg = false;
            continue;
        }
        if prev_was_config_flag {
            prev_was_config_flag = false;
            if has_sensitive_marker(arg) {
                out.push(Cow::Borrowed("<redacted>"));
                if !arg.contains('=') {
                    redact_next = true;
                }
            } else {
                if !subcommand_seen
                    && !arg.contains('=')
                    && args.get(i + 1).copied() != Some("config")
                {
                    skip_next_subcommand_arg = true;
                }
                out.push(redact_arg(arg));
            }
            continue;
        }
        if skip_next_subcommand_arg {
            skip_next_subcommand_arg = false;
            out.push(redact_arg(arg));
            continue;
        }
        if !after_double_dash && arg == "--" {
            after_double_dash = true;
            out.push(Cow::Borrowed(arg));
            continue;
        }
        if !after_double_dash && arg == "-c" {
            out.push(Cow::Borrowed(arg));
            prev_was_config_flag = true;
            continue;
        }
        if !after_double_dash
            && !subcommand_seen
            && matches!(
                arg,
                "-C" | "--git-dir"
                    | "--work-tree"
                    | "--namespace"
                    | "--exec-path"
                    | "--super-prefix"
                    | "--config-env"
            )
        {
            out.push(Cow::Borrowed(arg));
            skip_next_subcommand_arg = true;
            continue;
        }
        if !after_double_dash
            && arg.starts_with('-')
            && !arg.contains('=')
            && has_sensitive_marker(arg)
        {
            out.push(Cow::Borrowed("<redacted>"));
            redact_next = true;
            continue;
        }
        if !subcommand_seen && !after_double_dash && !arg.starts_with('-') {
            subcommand_seen = true;
            in_config_subcommand = arg == "config";
            out.push(redact_arg(arg));
            continue;
        }
        if in_config_subcommand
            && (after_double_dash || !arg.starts_with('-'))
            && !arg.contains('=')
            && has_sensitive_marker(arg)
        {
            out.push(Cow::Borrowed("<redacted>"));
            redact_next = true;
            continue;
        }
        out.push(redact_arg(arg));
    }
    out
}

/// Replace an argument carrying an auth token, header, credential, or URL userinfo with a placeholder.
fn redact_arg(arg: &str) -> Cow<'_, str> {
    if has_sensitive_marker(arg) {
        return Cow::Borrowed("<redacted>");
    }
    redact_text(arg)
}

fn has_sensitive_marker(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    SENSITIVE_ARG_MARKERS
        .iter()
        .any(|marker| lower.contains(marker))
}

/// Scrub URL userinfo (`https://`, `http://`, `ssh://`), `Authorization:` values,
/// `Bearer` and `Basic` tokens, sensitive query parameters, and raw forge tokens from `text`.
/// Returns `Cow::Borrowed` when nothing needs redaction.
pub(crate) fn redact_text(text: &str) -> Cow<'_, str> {
    let bytes = text.as_bytes();
    let has_url_at = text.contains("://") && text.contains('@');
    let has_auth = find_ascii_case_insensitive(bytes, b"authorization:", 0).is_some();
    let has_bearer = find_ascii_case_insensitive(bytes, b"bearer ", 0).is_some()
        || find_ascii_case_insensitive(bytes, b"bearer\t", 0).is_some();
    let has_basic = find_ascii_case_insensitive(bytes, b"basic ", 0).is_some()
        || find_ascii_case_insensitive(bytes, b"basic\t", 0).is_some();
    let has_query = text.contains('=') && (text.contains('?') || text.contains('&'));
    let has_forge_token = text.contains('_')
        && FORGE_TOKEN_PREFIXES
            .iter()
            .any(|prefix| text.contains(prefix));
    if !has_url_at && !has_auth && !has_bearer && !has_basic && !has_query && !has_forge_token {
        return Cow::Borrowed(text);
    }

    let mut current = Cow::Borrowed(text);
    if has_url_at {
        apply_redactor(&mut current, redact_url_userinfo);
    }
    if has_auth {
        apply_redactor(&mut current, redact_authorization_headers);
    }
    if has_bearer {
        apply_redactor(&mut current, redact_bearer_tokens);
    }
    if has_basic {
        apply_redactor(&mut current, redact_basic_tokens);
    }
    if has_query {
        apply_redactor(&mut current, redact_query_tokens);
    }
    if has_forge_token {
        apply_redactor(&mut current, redact_forge_tokens);
    }
    current
}

fn apply_redactor(current: &mut Cow<'_, str>, redactor: fn(&str) -> Cow<'_, str>) {
    let next = match redactor(current) {
        Cow::Owned(redacted) => Some(redacted),
        Cow::Borrowed(_) => None,
    };
    if let Some(redacted) = next {
        *current = Cow::Owned(redacted);
    }
}

fn redact_url_userinfo(text: &str) -> Cow<'_, str> {
    let bytes = text.as_bytes();
    let mut out: Option<String> = None;
    let mut cursor = 0usize;

    for (idx, _) in text.match_indices("://") {
        if idx < cursor {
            continue;
        }
        let before = &bytes[..idx];
        let has_scheme = ["https", "http", "ssh"].iter().any(|scheme| {
            let len = scheme.len();
            before.len() >= len
                && before[before.len() - len..].eq_ignore_ascii_case(scheme.as_bytes())
                && (before.len() == len || !before[before.len() - len - 1].is_ascii_alphanumeric())
        });
        if !has_scheme {
            continue;
        }
        let after_scheme = idx + 3;
        let mut auth_end = after_scheme;
        while auth_end < bytes.len()
            && !bytes[auth_end].is_ascii_control()
            && !matches!(
                bytes[auth_end],
                b'/' | b'?' | b'#' | b' ' | b'\'' | b'"' | b'<' | b'>'
            )
        {
            auth_end += 1;
        }
        let authority = &bytes[after_scheme..auth_end];
        let Some(at_rel) = authority.iter().rposition(|&b| b == b'@') else {
            continue;
        };
        if at_rel == 0 {
            continue;
        }
        let userinfo_end = after_scheme + at_rel;
        let buf = out.get_or_insert_with(|| String::with_capacity(text.len()));
        buf.push_str(&text[cursor..after_scheme]);
        buf.push_str("<redacted>");
        cursor = userinfo_end;
    }

    match out {
        Some(mut buf) => {
            buf.push_str(&text[cursor..]);
            Cow::Owned(buf)
        }
        None => Cow::Borrowed(text),
    }
}

fn redact_authorization_headers(text: &str) -> Cow<'_, str> {
    const NEEDLE: &[u8] = b"authorization:";
    let bytes = text.as_bytes();
    let mut out: Option<String> = None;
    let mut cursor = 0usize;
    let mut search_from = 0usize;

    while let Some(pos) = find_ascii_case_insensitive(bytes, NEEDLE, search_from) {
        let after_colon = pos + NEEDLE.len();
        if pos > 0 && bytes[pos - 1].is_ascii_alphanumeric() {
            search_from = after_colon;
            continue;
        }
        let mut val_start = after_colon;
        while val_start < bytes.len() && matches!(bytes[val_start], b' ' | b'\t') {
            val_start += 1;
        }
        let mut val_end = val_start;
        while val_end < bytes.len()
            && !bytes[val_end].is_ascii_control()
            && !matches!(bytes[val_end], b'\'' | b'"')
        {
            val_end += 1;
        }
        let val_bytes = &bytes[val_start..val_end];
        if val_bytes.is_empty() || val_bytes == b"<redacted>" {
            search_from = val_end;
            continue;
        }
        let buf = out.get_or_insert_with(|| String::with_capacity(text.len()));
        buf.push_str(&text[cursor..val_start]);
        buf.push_str("<redacted>");
        cursor = val_end;
        search_from = val_end;
    }

    match out {
        Some(mut buf) => {
            buf.push_str(&text[cursor..]);
            Cow::Owned(buf)
        }
        None => Cow::Borrowed(text),
    }
}

fn redact_bearer_tokens(text: &str) -> Cow<'_, str> {
    const NEEDLE: &[u8] = b"bearer";
    let bytes = text.as_bytes();
    let mut out: Option<String> = None;
    let mut cursor = 0usize;
    let mut search_from = 0usize;

    while let Some(pos) = find_ascii_case_insensitive(bytes, NEEDLE, search_from) {
        let after_word = pos + NEEDLE.len();
        if !matches!(bytes.get(after_word), Some(b' ' | b'\t')) {
            search_from = after_word;
            continue;
        }
        let after_prefix = after_word + 1;
        if pos > 0 && bytes[pos - 1].is_ascii_alphanumeric() {
            search_from = after_prefix;
            continue;
        }
        let mut tok_start = after_prefix;
        while tok_start < bytes.len() && matches!(bytes[tok_start], b' ' | b'\t') {
            tok_start += 1;
        }
        let mut tok_end = tok_start;
        while tok_end < bytes.len()
            && !bytes[tok_end].is_ascii_control()
            && !matches!(
                bytes[tok_end],
                b' ' | b'\'' | b'"' | b',' | b';' | b')' | b']' | b'}' | b'<' | b'>'
            )
        {
            tok_end += 1;
        }
        if tok_end == tok_start || bytes[tok_start..].starts_with(b"<redacted>") {
            search_from = tok_end.max(after_prefix);
            continue;
        }
        let buf = out.get_or_insert_with(|| String::with_capacity(text.len()));
        buf.push_str(&text[cursor..tok_start]);
        buf.push_str("<redacted>");
        cursor = tok_end;
        search_from = tok_end;
    }

    match out {
        Some(mut buf) => {
            buf.push_str(&text[cursor..]);
            Cow::Owned(buf)
        }
        None => Cow::Borrowed(text),
    }
}

fn redact_basic_tokens(text: &str) -> Cow<'_, str> {
    const NEEDLE: &[u8] = b"basic";
    let bytes = text.as_bytes();
    let mut out: Option<String> = None;
    let mut cursor = 0usize;
    let mut search_from = 0usize;

    while let Some(pos) = find_ascii_case_insensitive(bytes, NEEDLE, search_from) {
        let after_word = pos + NEEDLE.len();
        if !matches!(bytes.get(after_word), Some(b' ' | b'\t')) {
            search_from = after_word;
            continue;
        }
        let after_prefix = after_word + 1;
        if pos > 0 && (bytes[pos - 1].is_ascii_alphanumeric() || bytes[pos - 1] == b'_') {
            search_from = after_prefix;
            continue;
        }
        let mut tok_start = after_prefix;
        while tok_start < bytes.len() && matches!(bytes[tok_start], b' ' | b'\t') {
            tok_start += 1;
        }
        let mut tok_end = tok_start;
        while tok_end < bytes.len()
            && !bytes[tok_end].is_ascii_control()
            && !matches!(
                bytes[tok_end],
                b' ' | b'\'' | b'"' | b',' | b';' | b')' | b']' | b'}' | b'<' | b'>'
            )
        {
            tok_end += 1;
        }
        let tok_bytes = &bytes[tok_start..tok_end];
        let looks_like_base64 = tok_bytes
            .iter()
            .any(|b| b.is_ascii_digit() || matches!(b, b'+' | b'/' | b'='))
            || (tok_bytes.iter().any(u8::is_ascii_uppercase)
                && tok_bytes.iter().any(u8::is_ascii_lowercase));
        if tok_bytes.len() < MIN_BASIC_TOKEN_LEN
            || !looks_like_base64
            || !tok_bytes
                .iter()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'=' | b'_' | b'-'))
        {
            search_from = tok_start;
            continue;
        }
        let buf = out.get_or_insert_with(|| String::with_capacity(text.len()));
        buf.push_str(&text[cursor..tok_start]);
        buf.push_str("<redacted>");
        cursor = tok_end;
        search_from = tok_end;
    }

    match out {
        Some(mut buf) => {
            buf.push_str(&text[cursor..]);
            Cow::Owned(buf)
        }
        None => Cow::Borrowed(text),
    }
}

fn redact_query_tokens(text: &str) -> Cow<'_, str> {
    let bytes = text.as_bytes();
    let mut out: Option<String> = None;
    let mut cursor = 0usize;
    let mut i = 0usize;

    while i < bytes.len() {
        if !matches!(bytes[i], b'?' | b'&') {
            i += 1;
            continue;
        }
        let key_start = i + 1;
        let rest = &bytes[key_start..];
        let matched = SENSITIVE_QUERY_PARAMS.iter().find_map(|&param| {
            let after_key = rest.get(param.len())?;
            if *after_key == b'=' && rest[..param.len()].eq_ignore_ascii_case(param) {
                Some(key_start + param.len() + 1)
            } else {
                None
            }
        });
        let Some(val_start) = matched else {
            i += 1;
            continue;
        };
        let mut val_end = val_start;
        while val_end < bytes.len()
            && !bytes[val_end].is_ascii_control()
            && !matches!(bytes[val_end], b'&' | b'#' | b' ' | b'\'' | b'"' | b'>')
        {
            val_end += 1;
        }
        let val_bytes = &bytes[val_start..val_end];
        if val_bytes.is_empty() || val_bytes == b"<redacted>" {
            i = val_end;
            continue;
        }
        let buf = out.get_or_insert_with(|| String::with_capacity(text.len()));
        buf.push_str(&text[cursor..val_start]);
        buf.push_str("<redacted>");
        cursor = val_end;
        i = val_end;
    }

    match out {
        Some(mut buf) => {
            buf.push_str(&text[cursor..]);
            Cow::Owned(buf)
        }
        None => Cow::Borrowed(text),
    }
}

fn redact_forge_tokens(text: &str) -> Cow<'_, str> {
    let bytes = text.as_bytes();
    let mut out: Option<String> = None;
    let mut cursor = 0usize;
    let mut i = 0usize;

    while i < bytes.len() {
        if !matches!(bytes[i], b'g' | b'o')
            || (i > 0 && (bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_'))
        {
            i += 1;
            continue;
        }
        let rest = &bytes[i..];
        let Some(prefix_len) = FORGE_TOKEN_PREFIXES
            .iter()
            .find_map(|prefix| rest.starts_with(prefix.as_bytes()).then_some(prefix.len()))
        else {
            i += 1;
            continue;
        };
        let body_start = i + prefix_len;
        let mut tok_end = body_start;
        while tok_end < bytes.len()
            && (bytes[tok_end].is_ascii_alphanumeric() || bytes[tok_end] == b'_')
        {
            tok_end += 1;
        }
        if tok_end - body_start < MIN_FORGE_TOKEN_BODY_LEN {
            i = tok_end;
            continue;
        }
        let buf = out.get_or_insert_with(|| String::with_capacity(text.len()));
        buf.push_str(&text[cursor..i]);
        buf.push_str("<redacted>");
        cursor = tok_end;
        i = tok_end;
    }

    match out {
        Some(mut buf) => {
            buf.push_str(&text[cursor..]);
            Cow::Owned(buf)
        }
        None => Cow::Borrowed(text),
    }
}

fn find_ascii_case_insensitive(haystack: &[u8], needle_lower: &[u8], from: usize) -> Option<usize> {
    let first = *needle_lower.first()?;
    let first_upper = first.to_ascii_uppercase();
    let slice = haystack.get(from..)?;
    let end = slice.len().checked_sub(needle_lower.len())?;
    for offset in 0..=end {
        let byte = slice[offset];
        if (byte == first || byte == first_upper)
            && slice[offset..offset + needle_lower.len()].eq_ignore_ascii_case(needle_lower)
        {
            return Some(from + offset);
        }
    }
    None
}
