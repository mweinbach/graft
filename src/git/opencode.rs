//! Strictly read-only commit message generation and model listing via the local OpenCode V2 API.
//!
//! Only calls stateless endpoints (`GET /api/info`, `GET /api/model`,
//! `POST /api/experimental/generate/text`) — never creates sessions or grants tools.

use std::collections::HashSet;
use std::fs;
#[cfg(windows)]
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::git::diff;
use crate::git::git_exec;
use crate::git::model::{
    DEFAULT_OPENCODE_MODEL, DiffHunk, DiffLineKind, FileChange, FileDiffData, FileDiffKind,
    GeneratedCommitMessage, GitError, LineSelection, OpenCodeModelInfo, Result,
};

const DEFAULT_SERVER_URL: &str = "http://127.0.0.1:4096";
const PING_TIMEOUT: Duration = Duration::from_millis(1500);
const AUTOSTART_TIMEOUT: Duration = Duration::from_secs(10);
const MODELS_TIMEOUT: Duration = Duration::from_secs(10);
const GENERATE_TIMEOUT: Duration = Duration::from_secs(45);
const GIT_LOG_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_DIFF_BYTES: usize = 24_000;
const MAX_ERROR_BODY_CHARS: usize = 400;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

const LOCKFILE_NAMES: &[&str] = &[
    "Cargo.lock",
    "package-lock.json",
    "pnpm-lock.yaml",
    "yarn.lock",
    "bun.lock",
    "uv.lock",
    "poetry.lock",
    "Gemfile.lock",
    "go.sum",
    "composer.lock",
    "Podfile.lock",
    "Package.resolved",
];

/// Parsed `provider/model#variant` reference.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelRef {
    pub provider_id: String,
    pub id: String,
    pub variant: Option<String>,
}

/// Discovered OpenCode V2 service endpoint and optional password.
#[derive(Clone, Debug)]
struct ServiceEndpoint {
    url: String,
    password: Option<String>,
    from_env: bool,
}

#[derive(Deserialize)]
struct ServiceJson {
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    password: Option<String>,
}

#[derive(Deserialize)]
struct ModelsEnvelope {
    #[serde(default)]
    data: Vec<RawModel>,
}

#[derive(Deserialize)]
struct RawModel {
    #[serde(default)]
    id: String,
    #[serde(rename = "providerID", default)]
    provider_id: String,
    #[serde(rename = "type", default)]
    model_type: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    enabled: Option<bool>,
    #[serde(default)]
    variants: Vec<RawVariant>,
}

#[derive(Deserialize)]
struct RawVariant {
    #[serde(default)]
    id: String,
}

#[derive(Serialize)]
struct GenerateTextRequest<'a> {
    prompt: &'a str,
    model: GenerateTextModel<'a>,
}

#[derive(Serialize)]
struct GenerateTextModel<'a> {
    #[serde(rename = "providerID")]
    provider_id: &'a str,
    id: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    variant: Option<&'a str>,
}

#[derive(Deserialize)]
struct GenerateTextEnvelope {
    data: GenerateTextData,
}

#[derive(Deserialize)]
struct GenerateTextData {
    text: String,
}

/// Parse a `provider/model` or `provider/model#variant` string.
///
/// Splits on the first `'/'` so model IDs containing slashes are preserved, and on the last `'#'`
/// for an optional non-empty variant.
pub fn parse_model_ref(spec: &str) -> Option<ModelRef> {
    let trimmed = spec.trim();
    let (provider_raw, rest) = trimmed.split_once('/')?;
    let provider_id = provider_raw.trim();
    if provider_id.is_empty() {
        return None;
    }

    let (id_raw, variant) = match rest.rsplit_once('#') {
        Some((id_part, variant_part)) => {
            let v = variant_part.trim();
            (id_part, (!v.is_empty()).then(|| v.to_string()))
        }
        None => (rest, None),
    };
    let id = id_raw.trim();
    if id.is_empty() {
        return None;
    }

    Some(ModelRef {
        provider_id: provider_id.to_string(),
        id: id.to_string(),
        variant,
    })
}

/// Format a `provider/model` or `provider/model#variant` identifier.
pub fn format_model_ref(provider_id: &str, model_id: &str, variant: Option<&str>) -> String {
    match variant.map(str::trim).filter(|v| !v.is_empty()) {
        Some(v) => format!("{provider_id}/{model_id}#{v}"),
        None => format!("{provider_id}/{model_id}"),
    }
}

/// List enabled chat models exposed by the local OpenCode V2 service.
pub fn list_models(repo_path: Option<&Path>) -> Result<Vec<OpenCodeModelInfo>> {
    let endpoint = ensure_service()?;
    let url = format!("{}/api/model", endpoint.url);
    let agent = http_agent(MODELS_TIMEOUT);

    let mut response = with_headers(agent.get(&url), &endpoint, repo_path)
        .call()
        .map_err(|err| {
            opencode_error(
                0,
                format!("Failed to reach OpenCode at {}: {err}", endpoint.url),
            )
        })?;

    let status = response.status().as_u16();
    let body = response.body_mut().read_to_string().map_err(|err| {
        opencode_error(status, format!("Failed to read OpenCode model list: {err}"))
    })?;

    if !(200..300).contains(&status) {
        return Err(opencode_error(status, extract_error_message(&body, status)));
    }

    parse_models_json(&body)
}

/// Generate a commit message from the selected working-tree changes using the OpenCode V2
/// stateless text generation endpoint. Strictly read-only: no mutating git commands, no tools,
/// no sessions, and no logging of prompts, diffs, passwords, or generated bodies.
pub fn generate_commit_message(
    repo_path: &Path,
    files: &[FileChange],
    branch: &str,
    model_spec: &str,
) -> Result<GeneratedCommitMessage> {
    if !files.iter().any(|f| !f.selection.is_none()) {
        return Err(GitError::InvalidInput(
            "Select at least one changed file to generate a commit message.".into(),
        ));
    }

    let model_ref = parse_model_ref(model_spec)
        .or_else(|| parse_model_ref(DEFAULT_OPENCODE_MODEL))
        .ok_or_else(|| {
            GitError::InvalidInput("Invalid default OpenCode model reference.".into())
        })?;
    let model_label = format_model_ref(
        &model_ref.provider_id,
        &model_ref.id,
        model_ref.variant.as_deref(),
    );

    let diff_context = collect_selected_diff(repo_path, files, MAX_DIFF_BYTES);
    let recent_subjects = read_recent_commit_subjects(repo_path);
    let prompt = build_prompt(branch, &recent_subjects, &diff_context);

    let endpoint = ensure_service()?;
    let url = format!("{}/api/experimental/generate/text", endpoint.url);
    let agent = http_agent(GENERATE_TIMEOUT);
    let payload = GenerateTextRequest {
        prompt: &prompt,
        model: GenerateTextModel {
            provider_id: &model_ref.provider_id,
            id: &model_ref.id,
            variant: model_ref.variant.as_deref(),
        },
    };
    let repo_name = repo_path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let log_cmd = format!("opencode POST /api/experimental/generate/text ({model_label})");
    let started_at = Instant::now();

    let mut response =
        match with_headers(agent.post(&url), &endpoint, Some(repo_path)).send_json(&payload) {
            Ok(resp) => resp,
            Err(err) => {
                let msg = format!("OpenCode request failed: {err}");
                git_exec::record_external_command_log(
                    &repo_name,
                    &log_cmd,
                    -1,
                    started_at.elapsed().as_millis() as u64,
                    "",
                    &msg,
                );
                return Err(opencode_error(0, msg));
            }
        };

    let status = response.status().as_u16();
    let body = match response.body_mut().read_to_string() {
        Ok(text) => text,
        Err(err) => {
            let msg = format!("Failed to read OpenCode response: {err}");
            git_exec::record_external_command_log(
                &repo_name,
                &log_cmd,
                i32::from(status),
                started_at.elapsed().as_millis() as u64,
                "",
                &msg,
            );
            return Err(opencode_error(status, msg));
        }
    };

    let duration_ms = started_at.elapsed().as_millis() as u64;
    if !(200..300).contains(&status) {
        let message = extract_error_message(&body, status);
        git_exec::record_external_command_log(
            &repo_name,
            &log_cmd,
            i32::from(status),
            duration_ms,
            "",
            &message,
        );
        return Err(opencode_error(status, message));
    }

    git_exec::record_external_command_log(
        &repo_name,
        &log_cmd,
        i32::from(status),
        duration_ms,
        "",
        "",
    );

    let envelope: GenerateTextEnvelope = serde_json::from_str(&body).map_err(|err| {
        opencode_error(
            status,
            format!("Unexpected OpenCode response format: {err}"),
        )
    })?;

    parse_commit_message(&envelope.data.text)
}

/// Parse the JSON body returned by `GET /api/model`, filtering to enabled chat models,
/// deduplicating by `(provider_id, model_id)`, and sorting with `opencode`, `opencode-go`,
/// and DeepSeek models prioritized.
pub(crate) fn parse_models_json(raw: &str) -> Result<Vec<OpenCodeModelInfo>> {
    let envelope: ModelsEnvelope = serde_json::from_str(raw)?;
    let mut seen = HashSet::new();
    let mut models = Vec::new();

    for entry in envelope.data {
        if entry.enabled == Some(false) {
            continue;
        }
        let kind = entry.model_type.trim();
        if !kind.is_empty() && !kind.eq_ignore_ascii_case("chat") {
            continue;
        }
        let provider_id = entry.provider_id.trim();
        let model_id = entry.id.trim();
        if provider_id.is_empty() || model_id.is_empty() {
            continue;
        }
        if !seen.insert((provider_id.to_string(), model_id.to_string())) {
            continue;
        }

        let name = {
            let trimmed = entry.name.trim();
            if trimmed.is_empty() {
                model_id.to_string()
            } else {
                trimmed.to_string()
            }
        };

        let mut variant_seen = HashSet::new();
        let mut variants = Vec::new();
        for v in entry.variants {
            let id = v.id.trim();
            if !id.is_empty() && variant_seen.insert(id.to_string()) {
                variants.push(id.to_string());
            }
        }

        models.push(OpenCodeModelInfo {
            provider_id: provider_id.to_string(),
            model_id: model_id.to_string(),
            name,
            variants,
        });
    }

    let default_base = parse_model_ref(DEFAULT_OPENCODE_MODEL).map(|r| (r.provider_id, r.id));
    models.sort_by(|a, b| {
        let rank_a = provider_rank(&a.provider_id);
        let rank_b = provider_rank(&b.provider_id);
        let is_default = |m: &OpenCodeModelInfo| {
            default_base
                .as_ref()
                .is_some_and(|(p, id)| m.provider_id == *p && m.model_id == *id)
        };
        rank_a
            .cmp(&rank_b)
            .then_with(|| {
                if rank_a == 2 {
                    a.provider_id
                        .to_ascii_lowercase()
                        .cmp(&b.provider_id.to_ascii_lowercase())
                } else {
                    std::cmp::Ordering::Equal
                }
            })
            .then_with(|| is_default(b).cmp(&is_default(a)))
            .then_with(|| is_deepseek(b).cmp(&is_deepseek(a)))
            .then_with(|| {
                a.name
                    .to_ascii_lowercase()
                    .cmp(&b.name.to_ascii_lowercase())
            })
            .then_with(|| a.model_id.cmp(&b.model_id))
    });

    Ok(models)
}

/// Parse raw model output into a clean summary line and optional description body.
pub(crate) fn parse_commit_message(raw: &str) -> Result<GeneratedCommitMessage> {
    let unfenced = strip_code_fence(raw.trim());
    let mut lines = unfenced.lines();

    let first_line = loop {
        match lines.next() {
            Some(line) if line.trim().is_empty() => continue,
            Some(line) => break line,
            None => {
                return Err(GitError::InvalidInput(
                    "Generated commit message was empty.".into(),
                ));
            }
        }
    };

    let mut summary = first_line.trim_end_matches('\r').trim();
    summary = strip_wrapping_quotes(summary);
    summary = strip_ci_prefix(summary, &["summary:", "subject:", "commit message:"]).trim();
    summary = strip_wrapping_quotes(summary);
    summary = summary.trim_end_matches('.').trim();

    if summary.is_empty() {
        return Err(GitError::InvalidInput(
            "Generated commit message was empty.".into(),
        ));
    }

    let rest = lines.collect::<Vec<_>>().join("\n");
    let mut description = rest.trim().to_string();
    if let Some(stripped) = strip_body_prefix(&description) {
        description = stripped.trim().to_string();
    }

    Ok(GeneratedCommitMessage {
        summary: summary.to_string(),
        description,
    })
}

/// Return true if `path` names a well-known dependency lockfile whose full diff should be omitted.
pub(crate) fn is_lockfile(path: &str) -> bool {
    let file_name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    LOCKFILE_NAMES
        .iter()
        .any(|name| name.eq_ignore_ascii_case(file_name))
}

fn opencode_error(status: u16, message: impl Into<String>) -> GitError {
    let message = message.into();
    if status == 0 {
        GitError::OpenCode(message)
    } else {
        GitError::OpenCode(format!("HTTP {status}: {message}"))
    }
}

fn provider_rank(provider_id: &str) -> u8 {
    if provider_id == "opencode" {
        0
    } else if provider_id == "opencode-go" {
        1
    } else {
        2
    }
}

fn is_deepseek(model: &OpenCodeModelInfo) -> bool {
    model.model_id.to_ascii_lowercase().contains("deepseek")
        || model.name.to_ascii_lowercase().contains("deepseek")
}

fn strip_code_fence(text: &str) -> &str {
    let Some(after_open) = text.strip_prefix("```") else {
        return text;
    };
    let Some((_, body_and_close)) = after_open.split_once('\n') else {
        return text;
    };
    let body_trimmed = body_and_close.trim_end();
    if let Some(inner) = body_trimmed.strip_suffix("```") {
        // Ensure the closing fence is on its own line.
        if inner.is_empty() || inner.ends_with('\n') {
            return inner.trim();
        }
    }
    text
}

fn strip_wrapping_quotes(s: &str) -> &str {
    let bytes = s.as_bytes();
    if bytes.len() >= 2 {
        let first = bytes[0];
        let last = bytes[bytes.len() - 1];
        if first == last && matches!(first, b'"' | b'\'' | b'`') {
            return s[1..s.len() - 1].trim();
        }
    }
    s
}

fn strip_ci_prefix<'a>(s: &'a str, prefixes: &[&str]) -> &'a str {
    for prefix in prefixes {
        if s.get(..prefix.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
            && let Some(after) = s.get(prefix.len()..)
        {
            return after;
        }
    }
    s
}

fn strip_body_prefix(s: &str) -> Option<&str> {
    for prefix in ["description:", "body:"] {
        if s.get(..prefix.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
            && let Some(after) = s.get(prefix.len()..)
            && (after.is_empty() || after.starts_with(|c: char| c.is_whitespace()))
        {
            return Some(after);
        }
    }
    None
}

fn discover_service() -> ServiceEndpoint {
    let config_password = read_config_password();

    if let Some(url) = non_empty_env("OPENCODE_SERVER") {
        let password =
            non_empty_env("OPENCODE_SERVER_PASSWORD").or_else(|| non_empty_env("OPENCODE_TOKEN"));
        return ServiceEndpoint {
            url: url.trim_end_matches('/').to_string(),
            password,
            from_env: true,
        };
    }

    if let Some(state_service) = read_state_service()
        && let Some(url) = state_service
            .url
            .as_deref()
            .map(str::trim)
            .filter(|u| is_loopback_http_url(u))
    {
        let password = state_service
            .password
            .map(|p| p.trim().to_string())
            .filter(|p| !p.is_empty())
            .or(config_password);
        return ServiceEndpoint {
            url: url.trim_end_matches('/').to_string(),
            password,
            from_env: false,
        };
    }

    ServiceEndpoint {
        url: DEFAULT_SERVER_URL.to_string(),
        password: config_password,
        from_env: false,
    }
}

fn ensure_service() -> Result<ServiceEndpoint> {
    let endpoint = discover_service();
    if ping_service(&endpoint).is_ok() {
        return Ok(endpoint);
    }

    if endpoint.from_env {
        return Err(opencode_error(
            0,
            format!(
                "Could not reach OpenCode service at {} (from OPENCODE_SERVER). Verify it is running.",
                endpoint.url
            ),
        ));
    }

    if let Some(bin) = find_opencode_binary() {
        let started = trigger_service_start(&bin);
        let retry = discover_service();
        if ping_service(&retry).is_ok() {
            return Ok(retry);
        }
        let detail = if started {
            format!(
                "OpenCode service at {} did not respond after auto-start.",
                retry.url
            )
        } else {
            format!(
                "Could not reach or auto-start the local OpenCode service (tried {}).",
                bin.display()
            )
        };
        return Err(opencode_error(0, detail));
    }

    Err(opencode_error(
        0,
        "OpenCode service is not running and the `opencode` CLI was not found. Start OpenCode or install the CLI to generate commit messages.",
    ))
}

fn ping_service(endpoint: &ServiceEndpoint) -> std::result::Result<(), String> {
    let url = format!("{}/api/info", endpoint.url);
    let agent = http_agent(PING_TIMEOUT);
    let mut response = with_headers(agent.get(&url), endpoint, None)
        .call()
        .map_err(|err| err.to_string())?;
    let status = response.status().as_u16();
    if (200..300).contains(&status) {
        return Ok(());
    }
    let body = response.body_mut().read_to_string().unwrap_or_default();
    Err(extract_error_message(&body, status))
}

fn is_loopback_http_url(url: &str) -> bool {
    if url.is_empty() || url.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return false;
    }
    let rest = if url
        .get(..8)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("https://"))
    {
        &url[8..]
    } else if url
        .get(..7)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("http://"))
    {
        &url[7..]
    } else {
        return false;
    };
    let authority = match rest.find(['/', '?', '#']) {
        Some(idx) => &rest[..idx],
        None => rest,
    };
    let host_port = match authority.rsplit_once('@') {
        Some((_, host_part)) => host_part,
        None => authority,
    };
    let host = if let Some(after_bracket) = host_port.strip_prefix('[') {
        let Some((addr, remainder)) = after_bracket.split_once(']') else {
            return false;
        };
        if !remainder.is_empty() {
            let Some(port) = remainder.strip_prefix(':') else {
                return false;
            };
            if port.is_empty() || !port.bytes().all(|b| b.is_ascii_digit()) {
                return false;
            }
        }
        addr
    } else if let Some((h, port)) = host_port.split_once(':') {
        if port.is_empty() || !port.bytes().all(|b| b.is_ascii_digit()) {
            return false;
        }
        h
    } else {
        host_port
    };
    host.eq_ignore_ascii_case("localhost") || host == "127.0.0.1" || host == "::1"
}

fn is_regular_file(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|meta| meta.is_file())
}

fn read_state_service() -> Option<ServiceJson> {
    for path in state_service_paths() {
        if is_regular_file(&path)
            && let Ok(content) = fs::read_to_string(&path)
            && let Ok(parsed) = serde_json::from_str::<ServiceJson>(&content)
        {
            return Some(parsed);
        }
    }
    None
}

fn read_config_password() -> Option<String> {
    for path in config_service_paths() {
        if is_regular_file(&path)
            && let Ok(content) = fs::read_to_string(&path)
            && let Ok(parsed) = serde_json::from_str::<ServiceJson>(&content)
            && let Some(password) = parsed
                .password
                .map(|p| p.trim().to_string())
                .filter(|p| !p.is_empty())
        {
            return Some(password);
        }
    }
    None
}

fn state_service_paths() -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if let Some(xdg) = non_empty_env("XDG_STATE_HOME") {
        paths.push(PathBuf::from(xdg).join("opencode").join("service.json"));
    }
    if let Some(home) = dirs::home_dir() {
        paths.push(
            home.join(".local")
                .join("state")
                .join("opencode")
                .join("service.json"),
        );
    }
    if let Some(state_dir) = dirs::state_dir() {
        paths.push(state_dir.join("opencode").join("service.json"));
    }
    if let Some(data_local) = dirs::data_local_dir() {
        paths.push(data_local.join("opencode").join("service.json"));
    }
    paths
}

fn config_service_paths() -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if let Some(xdg) = non_empty_env("XDG_CONFIG_HOME") {
        paths.push(PathBuf::from(xdg).join("opencode").join("service.json"));
    }
    if let Some(home) = dirs::home_dir() {
        paths.push(home.join(".config").join("opencode").join("service.json"));
    }
    if let Some(config_dir) = dirs::config_dir() {
        paths.push(config_dir.join("opencode").join("service.json"));
    }
    paths
}

fn find_opencode_binary() -> Option<PathBuf> {
    let bin_name = if cfg!(windows) {
        "opencode.exe"
    } else {
        "opencode"
    };

    if let Some(paths) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&paths) {
            let candidate = dir.join(bin_name);
            if is_executable_file(&candidate) {
                return Some(candidate);
            }
        }
    }

    let mut fallbacks = Vec::new();
    if let Some(home) = dirs::home_dir() {
        fallbacks.push(home.join(".opencode").join("bin").join(bin_name));
    }
    #[cfg(not(windows))]
    {
        fallbacks.push(PathBuf::from("/opt/homebrew/bin/opencode"));
        fallbacks.push(PathBuf::from("/usr/local/bin/opencode"));
    }

    fallbacks.into_iter().find(|p| is_executable_file(p))
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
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

fn trigger_service_start(bin: &Path) -> bool {
    let mut cmd = Command::new(bin);
    cmd.args(["api", "get", "/api/info"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);

    let Ok(mut child) = cmd.spawn() else {
        return false;
    };
    let deadline = Instant::now() + AUTOSTART_TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(50)),
            Ok(None) => {
                drop(child.kill());
                drop(child.wait());
                return false;
            }
            Err(_) => return false,
        }
    }
}

fn non_empty_env(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

fn http_agent(timeout: Duration) -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(Some(timeout))
        .http_status_as_error(false)
        .build()
        .into()
}

fn with_headers<B>(
    mut request: ureq::RequestBuilder<B>,
    endpoint: &ServiceEndpoint,
    repo_path: Option<&Path>,
) -> ureq::RequestBuilder<B> {
    if let Some(password) = endpoint.password.as_deref().filter(|p| !p.is_empty()) {
        let encoded = base64_encode(format!("opencode:{password}").as_bytes());
        request = request.header("Authorization", format!("Basic {encoded}"));
    }
    if let Some(path) = repo_path {
        request = request.header("x-opencode-directory", path.to_string_lossy().as_ref());
    }
    request
}

fn extract_error_message(body: &str, status: u16) -> String {
    if let Ok(value) = serde_json::from_str::<serde_json::Value>(body) {
        if let Some(msg) = value
            .get("message")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return msg.to_string();
        }
        if let Some(msg) = value
            .get("error")
            .and_then(|e| {
                e.as_str()
                    .or_else(|| e.get("message").and_then(|m| m.as_str()))
            })
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return msg.to_string();
        }
    }

    let trimmed = body.trim();
    if !trimmed.is_empty() {
        return trimmed.chars().take(MAX_ERROR_BODY_CHARS).collect();
    }
    format!("HTTP {status}")
}

fn collect_selected_diff(repo_path: &Path, files: &[FileChange], max_bytes: usize) -> String {
    let selected: Vec<&FileChange> = files.iter().filter(|f| !f.selection.is_none()).collect();
    let mut header = String::from("Files:\n");
    for file in &selected {
        let rename = file
            .old_path
            .as_deref()
            .map(|old| format!(" <- {old}"))
            .unwrap_or_default();
        let lock_note = if is_lockfile(&file.path) {
            " (lockfile diff omitted)"
        } else {
            ""
        };
        header.push_str(&format!(
            "- {} {}{} (+{} -{}){}\n",
            file.status.short_label(),
            file.path,
            rename,
            file.additions,
            file.deletions,
            lock_note,
        ));
    }

    let mut diff_buf = String::new();
    let mut truncated = false;
    let mut omitted_files = 0usize;

    for file in &selected {
        if is_lockfile(&file.path) {
            continue;
        }
        if truncated || diff_buf.len() >= max_bytes {
            truncated = true;
            omitted_files += 1;
            continue;
        }

        let force_large = matches!(file.selection, LineSelection::Partial(_));
        let section = match diff::read_working_tree_diff(repo_path, file, false, 3, force_large) {
            Ok(data) => format_file_diff_section(file, &data),
            Err(_) => format!("--- {}: diff unavailable\n", file.path),
        };
        if section.is_empty() {
            continue;
        }

        let remaining = max_bytes.saturating_sub(diff_buf.len());
        if section.len() <= remaining {
            diff_buf.push_str(&section);
            if !diff_buf.ends_with('\n') {
                diff_buf.push('\n');
            }
        } else {
            let cut = floor_char_boundary(&section, remaining);
            diff_buf.push_str(&section[..cut]);
            truncated = true;
        }
    }

    if truncated {
        if omitted_files > 0 {
            diff_buf.push_str(&format!(
                "\n... (diff truncated; {omitted_files} more file(s) omitted)"
            ));
        } else {
            diff_buf.push_str("\n... (diff truncated)");
        }
    }

    if diff_buf.is_empty() {
        header
    } else {
        format!("{header}\nDiff:\n{diff_buf}")
    }
}

fn format_file_diff_section(file: &FileChange, data: &FileDiffData) -> String {
    if matches!(file.selection, LineSelection::Partial(_)) {
        return match diff::build_partial_patch(data, &file.selection, false) {
            Some(patch) if !patch.trim().is_empty() => patch,
            _ => format!("--- {}: no selected diff lines\n", file.path),
        };
    }

    match &data.kind {
        FileDiffKind::Binary { .. } => format!("--- {}: binary file diff omitted\n", file.path),
        FileDiffKind::Image { .. } => format!("--- {}: image file diff omitted\n", file.path),
        FileDiffKind::LargeText { .. } => format!("--- {}: large file diff omitted\n", file.path),
        FileDiffKind::Submodule(_) => format!("--- {}: submodule diff omitted\n", file.path),
        FileDiffKind::Empty => format!("--- {}: empty diff\n", file.path),
        FileDiffKind::Text { hunks, .. } => {
            if !data.raw_patch.trim().is_empty() {
                data.raw_patch.clone()
            } else {
                reconstruct_patch(&file.path, hunks)
            }
        }
    }
}

fn reconstruct_patch(path: &str, hunks: &[DiffHunk]) -> String {
    let mut out = format!("--- {path}\n+++ {path}\n");
    for hunk in hunks {
        out.push_str(&hunk.header);
        out.push('\n');
        for line in &hunk.lines {
            let prefix = match line.kind {
                DiffLineKind::Context => ' ',
                DiffLineKind::Added => '+',
                DiffLineKind::Removed => '-',
                DiffLineKind::HunkHeader => continue,
            };
            out.push(prefix);
            out.push_str(&line.text);
            out.push('\n');
        }
    }
    out
}

fn floor_char_boundary(s: &str, max_bytes: usize) -> usize {
    if max_bytes >= s.len() {
        return s.len();
    }
    let mut idx = max_bytes;
    while idx > 0 && !s.is_char_boundary(idx) {
        idx -= 1;
    }
    idx
}

fn read_recent_commit_subjects(repo_path: &Path) -> Vec<String> {
    let Ok(output) = git_exec::run_git_allow_fail(
        repo_path,
        &["log", "-n", "5", "--format=%s"],
        GIT_LOG_TIMEOUT,
    ) else {
        return Vec::new();
    };
    if output.exit_code != 0 {
        return Vec::new();
    }
    output
        .stdout_str()
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(ToOwned::to_owned)
        .collect()
}

fn build_prompt(branch: &str, recent_subjects: &[String], diff_context: &str) -> String {
    let mut prompt = String::from(
        "Write a git commit message for the changes below. Output ONLY the raw commit message \
with no markdown fences, no commentary, no \"Summary:\" prefix, and no wrapping quotes.\n\
Rules:\n\
- Line 1: concise imperative summary, ideally <= 50 characters, max 72 characters, no trailing period.\n\
- Optional blank line followed by a short body (1-3 concise bullets or sentences explaining why and key changes); omit the body for trivial changes.\n\
- Match the style of recent commits if consistent (e.g. conventional commits if used).\n\
- Base the message strictly on the supplied diff; do not mention files not shown.\n",
    );

    if !branch.trim().is_empty() {
        prompt.push_str(&format!("\nBranch: {}\n", branch.trim()));
    }

    if !recent_subjects.is_empty() {
        prompt.push_str("\nRecent commits:\n");
        for subject in recent_subjects {
            prompt.push_str(&format!("- {subject}\n"));
        }
    }

    prompt.push('\n');
    prompt.push_str(diff_context);
    prompt
}

/// Standard (RFC 4648) base64 encoding of `bytes`.
fn base64_encode(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

    let mut encoded = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = u32::from(chunk.get(1).copied().unwrap_or(0));
        let b2 = u32::from(chunk.get(2).copied().unwrap_or(0));

        encoded.push(ALPHABET[(b0 >> 2) as usize] as char);
        encoded.push(ALPHABET[(((b0 & 0b11) << 4) | (b1 >> 4)) as usize] as char);
        encoded.push(if chunk.len() > 1 {
            ALPHABET[(((b1 & 0b1111) << 2) | (b2 >> 6)) as usize] as char
        } else {
            '='
        });
        encoded.push(if chunk.len() > 2 {
            ALPHABET[(b2 & 0b111111) as usize] as char
        } else {
            '='
        });
    }
    encoded
}
