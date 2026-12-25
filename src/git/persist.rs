//! Atomic JSON persistence for repositories, accounts, and preferences, plus
//! OS-native External Editor / External Shell detection and launchers.

use std::borrow::Cow;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::git::model::{ExternalEditor, ExternalShell, PersistedStore, Result};

/// Return the application data directory (e.g. `~/Library/Application Support/graft`).
pub fn app_data_dir() -> PathBuf {
    dirs::data_local_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("graft")
}

/// Load persisted store from disk, returning a warning if the existing file could not be read
/// or parsed (attempting to back up unparseable files to `store.json.corrupt-{epoch}-{nanos}`).
pub fn load_store_checked() -> (PersistedStore, Option<String>) {
    let dir = app_data_dir();
    let store_path = dir.join("store.json");
    let raw = match std::fs::read_to_string(&store_path) {
        Ok(raw) => raw,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            #[cfg(windows)]
            {
                let Some(raw) = try_recover_store_backup(&dir, &store_path) else {
                    return (default_store(), None);
                };
                raw
            }
            #[cfg(not(windows))]
            {
                return (default_store(), None);
            }
        }
        Err(err) => {
            return (
                default_store(),
                Some(format!(
                    "Saved settings could not be read ({err}). Starting with defaults without modifying {}.",
                    store_path.display()
                )),
            );
        }
    };

    let mut store = match serde_json::from_str::<PersistedStore>(&raw) {
        Ok(store) => store,
        Err(err) => {
            let warning =
                backup_corrupt_store(&store_path, &format!("failed to parse store: {err}"));
            return (default_store(), Some(warning));
        }
    };

    for repo in &mut store.repositories {
        repo.missing = !repo.path.exists();
    }

    (store, None)
}

/// Load persisted store from disk (returning default on first launch).
pub fn load_store() -> PersistedStore {
    load_store_checked().0
}

#[cfg(windows)]
fn try_recover_store_backup(dir: &Path, store_path: &Path) -> Option<String> {
    let _guard = STORE_SAVE_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Ok(raw) = std::fs::read_to_string(store_path) {
        return Some(raw);
    }
    let bak_path = dir.join("store.json.bak");
    if !bak_path.exists() {
        return None;
    }
    let raw = std::fs::read_to_string(&bak_path).ok()?;
    if let Err(restore_err) = std::fs::rename(&bak_path, store_path) {
        tracing::warn!(
            path = %bak_path.display(),
            %restore_err,
            "failed to restore backup store"
        );
    }
    Some(raw)
}

fn backup_corrupt_store(store_path: &Path, reason: &str) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let secs = now.as_secs();
    let nanos = now.subsec_nanos();
    let mut backup_path =
        store_path.with_file_name(format!("store.json.corrupt-{secs}-{nanos:09}"));
    let mut suffix = 1u64;
    while backup_path.exists() {
        backup_path =
            store_path.with_file_name(format!("store.json.corrupt-{secs}-{nanos:09}-{suffix}"));
        suffix += 1;
    }
    match std::fs::rename(store_path, &backup_path) {
        Ok(()) => {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if let Err(err) =
                    std::fs::set_permissions(&backup_path, std::fs::Permissions::from_mode(0o600))
                {
                    tracing::warn!(
                        path = %backup_path.display(),
                        %err,
                        "failed to set permissions on corrupt store backup"
                    );
                }
            }
            format!(
                "Saved settings could not be loaded ({reason}). The previous file was backed up to {}.",
                backup_path.display()
            )
        }
        Err(_) => format!(
            "Saved settings could not be loaded ({reason}). Starting with defaults (backup to {} failed).",
            backup_path.display()
        ),
    }
}

fn default_store() -> PersistedStore {
    let mut store = PersistedStore::default();
    store.prefs.git_user_name =
        crate::git::git_exec::get_config(None, "user.name").unwrap_or_default();
    store.prefs.git_user_email =
        crate::git::git_exec::get_config(None, "user.email").unwrap_or_default();
    store
}

fn remove_temp_store(tmp_path: &Path) {
    if let Err(rm_err) = std::fs::remove_file(tmp_path) {
        tracing::warn!(path = %tmp_path.display(), %rm_err, "failed to clean up temp store");
    }
}

static STORE_SAVE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Atomically save store to disk via unique temp file + rename.
pub fn save_store(store: &PersistedStore) -> Result<()> {
    use std::io::Write;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static TMP_COUNTER: AtomicUsize = AtomicUsize::new(0);

    let _guard = STORE_SAVE_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);

    let dir = app_data_dir();
    std::fs::create_dir_all(&dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Err(err) = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)) {
            tracing::warn!(
                path = %dir.display(),
                %err,
                "failed to set permissions on app data directory"
            );
        }
    }

    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos());
    let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp_path = dir.join(format!("store.{}.{nanos}.{seq}.tmp", std::process::id()));
    let store_path = dir.join("store.json");
    let json = serde_json::to_string_pretty(store)?;
    {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            // The store holds account tokens, so create it private before writing anything.
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&tmp_path)?;
        if let Err(err) = file
            .write_all(json.as_bytes())
            .and_then(|()| file.sync_all())
        {
            drop(file);
            remove_temp_store(&tmp_path);
            return Err(err.into());
        }
    }
    #[cfg(windows)]
    {
        // Windows cannot rename over an existing file; preserve the old store as `.bak` until
        // the replacement succeeds so a failed rename cannot leave the user without a store.
        let bak_path = dir.join("store.json.bak");
        let had_backup = if store_path.exists() {
            if bak_path.exists()
                && let Err(err) = std::fs::remove_file(&bak_path)
            {
                remove_temp_store(&tmp_path);
                return Err(err.into());
            }
            if let Err(err) = std::fs::rename(&store_path, &bak_path) {
                remove_temp_store(&tmp_path);
                return Err(err.into());
            }
            true
        } else {
            false
        };
        if let Err(err) = std::fs::rename(&tmp_path, &store_path) {
            if had_backup && let Err(restore_err) = std::fs::rename(&bak_path, &store_path) {
                tracing::warn!(
                    path = %bak_path.display(),
                    %restore_err,
                    "failed to restore backup store after rename failure"
                );
            }
            remove_temp_store(&tmp_path);
            return Err(err.into());
        }
        if had_backup && let Err(rm_err) = std::fs::remove_file(&bak_path) {
            tracing::warn!(path = %bak_path.display(), %rm_err, "failed to remove backup store");
        }
    }
    #[cfg(not(windows))]
    {
        if let Err(err) = std::fs::rename(&tmp_path, &store_path) {
            remove_temp_store(&tmp_path);
            return Err(err.into());
        }
    }

    Ok(())
}

/// Auto-detect installed code editors on the current OS (Cursor, VS Code, Zed, Xcode, etc.).
pub fn detect_external_editors() -> Vec<ExternalEditor> {
    detect_editors()
}

#[cfg(target_os = "macos")]
fn detect_editors() -> Vec<ExternalEditor> {
    struct Candidate {
        id: &'static str,
        name: &'static str,
        command: &'static str,
        app: Option<&'static str>,
        bundle_id: Option<&'static str>,
    }

    const CANDIDATES: &[Candidate] = &[
        // AI-native editors & coding apps
        Candidate {
            id: "grok-build",
            name: "Grok Build",
            command: "grok",
            app: Some("Grok Build"),
            bundle_id: Some("com.todesktop.230313mzl4w4u92"),
        },
        Candidate {
            id: "cursor",
            name: "Cursor",
            command: "cursor",
            app: Some("Cursor"),
            bundle_id: Some("com.todesktop.230313mzl4w4u92"),
        },
        Candidate {
            id: "opencode",
            name: "OpenCode",
            command: "opencode",
            app: Some("OpenCode"),
            bundle_id: Some("ai.opencode.desktop"),
        },
        Candidate {
            id: "opencode-beta",
            name: "OpenCode Beta",
            command: "opencode",
            app: Some("OpenCode Beta"),
            bundle_id: Some("ai.opencode.desktop.beta"),
        },
        Candidate {
            id: "opencode-dev",
            name: "OpenCode Dev",
            command: "opencode",
            app: Some("OpenCode Dev"),
            bundle_id: Some("ai.opencode.desktop.dev"),
        },
        Candidate {
            id: "antigravity",
            name: "Antigravity",
            command: "agy",
            app: Some("Antigravity"),
            bundle_id: Some("com.google.antigravity"),
        },
        Candidate {
            id: "windsurf",
            name: "Windsurf",
            command: "windsurf",
            app: Some("Windsurf"),
            bundle_id: Some("com.exafunction.windsurf"),
        },
        Candidate {
            id: "windsurf-next",
            name: "Windsurf - Next",
            command: "windsurf-next",
            app: Some("Windsurf - Next"),
            bundle_id: Some("com.exafunction.windsurf-next"),
        },
        Candidate {
            id: "t3-code",
            name: "T3 Code",
            command: "t3",
            app: Some("T3 Code"),
            bundle_id: Some("com.t3tools.t3code"),
        },
        Candidate {
            id: "t3-code-nightly",
            name: "T3 Code (Nightly)",
            command: "t3",
            app: Some("T3 Code (Nightly)"),
            bundle_id: Some("com.t3tools.t3code"),
        },
        Candidate {
            id: "kiro",
            name: "Kiro",
            command: "kiro",
            app: Some("Kiro"),
            bundle_id: Some("dev.kiro.desktop"),
        },
        Candidate {
            id: "trae",
            name: "Trae",
            command: "trae",
            app: Some("Trae"),
            bundle_id: Some("com.trae.app"),
        },
        Candidate {
            id: "codex",
            name: "Codex",
            command: "codex",
            app: Some("Codex"),
            bundle_id: Some("com.openai.codex"),
        },
        Candidate {
            id: "claude",
            name: "Claude",
            command: "claude",
            app: Some("Claude"),
            bundle_id: Some("com.anthropic.claudefordesktop"),
        },
        Candidate {
            id: "claude-duet",
            name: "Claude Duet",
            command: "claude",
            app: Some("Claude Duet"),
            bundle_id: Some("com.anthropic.aibo.macOS"),
        },
        Candidate {
            id: "factory",
            name: "Factory",
            command: "factory",
            app: Some("Factory"),
            bundle_id: Some("com.electron.factory"),
        },
        Candidate {
            id: "github-copilot",
            name: "GitHub Copilot",
            command: "copilot",
            app: Some("GitHub Copilot"),
            bundle_id: Some("com.github.githubapp"),
        },
        // General-purpose GUI editors
        Candidate {
            id: "vscode",
            name: "Visual Studio Code",
            command: "code",
            app: Some("Visual Studio Code"),
            bundle_id: Some("com.microsoft.VSCode"),
        },
        Candidate {
            id: "vscode-insiders",
            name: "Visual Studio Code - Insiders",
            command: "code-insiders",
            app: Some("Visual Studio Code - Insiders"),
            bundle_id: Some("com.microsoft.VSCodeInsiders"),
        },
        Candidate {
            id: "vscodium",
            name: "VSCodium",
            command: "codium",
            app: Some("VSCodium"),
            bundle_id: Some("com.vscodium"),
        },
        Candidate {
            id: "zed",
            name: "Zed",
            command: "zed",
            app: Some("Zed"),
            bundle_id: Some("dev.zed.Zed"),
        },
        Candidate {
            id: "zed-preview",
            name: "Zed Preview",
            command: "zed",
            app: Some("Zed Preview"),
            bundle_id: Some("dev.zed.Zed-Preview"),
        },
        Candidate {
            id: "sublime-text",
            name: "Sublime Text",
            command: "subl",
            app: Some("Sublime Text"),
            bundle_id: Some("com.sublimetext.4"),
        },
        Candidate {
            id: "nova",
            name: "Nova",
            command: "nova",
            app: Some("Nova"),
            bundle_id: Some("com.panic.Nova"),
        },
        Candidate {
            id: "bbedit",
            name: "BBEdit",
            command: "bbedit",
            app: Some("BBEdit"),
            bundle_id: Some("com.barebones.bbedit"),
        },
        Candidate {
            id: "textmate",
            name: "TextMate",
            command: "mate",
            app: Some("TextMate"),
            bundle_id: Some("com.macromates.TextMate"),
        },
        Candidate {
            id: "coteditor",
            name: "CotEditor",
            command: "cot",
            app: Some("CotEditor"),
            bundle_id: Some("com.coteditor.CotEditor"),
        },
        Candidate {
            id: "codeedit",
            name: "CodeEdit",
            command: "codeedit",
            app: Some("CodeEdit"),
            bundle_id: Some("app.codeedit.CodeEdit"),
        },
        Candidate {
            id: "lapce",
            name: "Lapce",
            command: "lapce",
            app: Some("Lapce"),
            bundle_id: Some("io.lapce"),
        },
        Candidate {
            id: "pulsar",
            name: "Pulsar",
            command: "pulsar",
            app: Some("Pulsar"),
            bundle_id: Some("dev.pulsar-edit.pulsar"),
        },
        Candidate {
            id: "positron",
            name: "Positron",
            command: "positron",
            app: Some("Positron"),
            bundle_id: Some("co.posit.positron"),
        },
        Candidate {
            id: "neovide",
            name: "Neovide",
            command: "neovide",
            app: Some("Neovide"),
            bundle_id: Some("com.neovide.neovide"),
        },
        Candidate {
            id: "macvim",
            name: "MacVim",
            command: "mvim",
            app: Some("MacVim"),
            bundle_id: Some("org.vim.MacVim"),
        },
        Candidate {
            id: "emacs",
            name: "Emacs",
            command: "emacs",
            app: Some("Emacs"),
            bundle_id: Some("org.gnu.Emacs"),
        },
        // IDEs
        Candidate {
            id: "xcode",
            name: "Xcode",
            command: "xed",
            app: Some("Xcode"),
            bundle_id: Some("com.apple.dt.Xcode"),
        },
        Candidate {
            id: "xcode-beta",
            name: "Xcode-beta",
            command: "xed",
            app: Some("Xcode-beta"),
            bundle_id: Some("com.apple.dt.Xcode"),
        },
        Candidate {
            id: "android-studio",
            name: "Android Studio",
            command: "studio",
            app: Some("Android Studio"),
            bundle_id: Some("com.google.android.studio"),
        },
        Candidate {
            id: "android-studio-preview",
            name: "Android Studio Preview",
            command: "studio",
            app: Some("Android Studio Preview"),
            bundle_id: Some("com.google.android.studio"),
        },
        Candidate {
            id: "rustrover",
            name: "RustRover",
            command: "rustrover",
            app: Some("RustRover"),
            bundle_id: Some("com.jetbrains.rustrover"),
        },
        Candidate {
            id: "intellij-idea",
            name: "IntelliJ IDEA",
            command: "idea",
            app: Some("IntelliJ IDEA"),
            bundle_id: Some("com.jetbrains.intellij"),
        },
        Candidate {
            id: "intellij-idea-ce",
            name: "IntelliJ IDEA CE",
            command: "idea",
            app: Some("IntelliJ IDEA CE"),
            bundle_id: Some("com.jetbrains.intellij.ce"),
        },
        Candidate {
            id: "webstorm",
            name: "WebStorm",
            command: "webstorm",
            app: Some("WebStorm"),
            bundle_id: Some("com.jetbrains.WebStorm"),
        },
        Candidate {
            id: "pycharm",
            name: "PyCharm",
            command: "pycharm",
            app: Some("PyCharm"),
            bundle_id: Some("com.jetbrains.pycharm"),
        },
        Candidate {
            id: "pycharm-ce",
            name: "PyCharm CE",
            command: "pycharm",
            app: Some("PyCharm CE"),
            bundle_id: Some("com.jetbrains.pycharm.ce"),
        },
        Candidate {
            id: "goland",
            name: "GoLand",
            command: "goland",
            app: Some("GoLand"),
            bundle_id: Some("com.jetbrains.goland"),
        },
        Candidate {
            id: "clion",
            name: "CLion",
            command: "clion",
            app: Some("CLion"),
            bundle_id: Some("com.jetbrains.CLion"),
        },
        Candidate {
            id: "phpstorm",
            name: "PhpStorm",
            command: "phpstorm",
            app: Some("PhpStorm"),
            bundle_id: Some("com.jetbrains.PhpStorm"),
        },
        Candidate {
            id: "rider",
            name: "Rider",
            command: "rider",
            app: Some("Rider"),
            bundle_id: Some("com.jetbrains.rider"),
        },
        Candidate {
            id: "rubymine",
            name: "RubyMine",
            command: "rubymine",
            app: Some("RubyMine"),
            bundle_id: Some("com.jetbrains.rubymine"),
        },
        Candidate {
            id: "datagrip",
            name: "DataGrip",
            command: "datagrip",
            app: Some("DataGrip"),
            bundle_id: Some("com.jetbrains.datagrip"),
        },
        Candidate {
            id: "fleet",
            name: "Fleet",
            command: "fleet",
            app: Some("Fleet"),
            bundle_id: Some("Fleet.app"),
        },
        Candidate {
            id: "rstudio",
            name: "RStudio",
            command: "rstudio",
            app: Some("RStudio"),
            bundle_id: Some("com.rstudio.desktop"),
        },
        // Terminal editors
        Candidate {
            id: "neovim",
            name: "Neovim",
            command: "nvim",
            app: None,
            bundle_id: None,
        },
        Candidate {
            id: "helix",
            name: "Helix",
            command: "hx",
            app: None,
            bundle_id: None,
        },
        Candidate {
            id: "vim",
            name: "Vim",
            command: "vim",
            app: None,
            bundle_id: None,
        },
        Candidate {
            id: "nano",
            name: "nano",
            command: "nano",
            app: None,
            bundle_id: None,
        },
    ];

    let mut editors: Vec<ExternalEditor> = CANDIDATES
        .iter()
        .filter_map(|candidate| {
            let command = match candidate.app {
                Some(app) => app_bundle_exists(app).then(|| candidate.command.to_string()),
                None => resolve_binary(candidate.command),
            }?;
            Some(ExternalEditor {
                id: candidate.id.to_string(),
                name: candidate.name.to_string(),
                command,
                bundle_id: candidate.bundle_id.map(str::to_string),
            })
        })
        .collect();

    if editors.is_empty() {
        editors.push(ExternalEditor {
            id: "system".to_string(),
            name: "System Default".to_string(),
            command: "open".to_string(),
            bundle_id: None,
        });
    }

    editors
}

#[cfg(target_os = "windows")]
fn detect_editors() -> Vec<ExternalEditor> {
    struct Candidate {
        id: &'static str,
        name: &'static str,
        /// Executables checked on PATH, in launch preference order.
        binaries: &'static [&'static str],
        /// Installed executables as (environment variable, path below it).
        installs: &'static [(&'static str, &'static str)],
    }

    const CANDIDATES: &[Candidate] = &[
        Candidate {
            id: "cursor",
            name: "Cursor",
            binaries: &["cursor.cmd", "cursor.exe"],
            installs: &[("LOCALAPPDATA", r"Programs\cursor\Cursor.exe")],
        },
        Candidate {
            id: "vscode",
            name: "Visual Studio Code",
            binaries: &["code.cmd", "code.exe"],
            installs: &[
                ("LOCALAPPDATA", r"Programs\Microsoft VS Code\Code.exe"),
                ("PROGRAMFILES", r"Microsoft VS Code\Code.exe"),
            ],
        },
        Candidate {
            id: "zed",
            name: "Zed",
            binaries: &["zed.exe"],
            installs: &[],
        },
        Candidate {
            id: "sublime-text",
            name: "Sublime Text",
            binaries: &["subl.exe"],
            installs: &[("PROGRAMFILES", r"Sublime Text\subl.exe")],
        },
        Candidate {
            id: "windsurf",
            name: "Windsurf",
            binaries: &[],
            installs: &[("LOCALAPPDATA", r"Programs\Windsurf\Windsurf.exe")],
        },
        Candidate {
            id: "notepad-plus-plus",
            name: "Notepad++",
            binaries: &[],
            installs: &[("PROGRAMFILES", r"Notepad++\notepad++.exe")],
        },
        Candidate {
            id: "neovim",
            name: "Neovim",
            binaries: &["nvim.exe"],
            installs: &[],
        },
        Candidate {
            id: "grok-build",
            name: "Grok Build",
            binaries: &["grok.cmd", "grok.exe"],
            installs: &[("LOCALAPPDATA", r"Programs\Grok Build\Grok Build.exe")],
        },
        Candidate {
            id: "opencode",
            name: "OpenCode",
            binaries: &["opencode.exe"],
            installs: &[("LOCALAPPDATA", r"Programs\OpenCode\OpenCode.exe")],
        },
        Candidate {
            id: "antigravity",
            name: "Antigravity",
            binaries: &["agy.cmd", "agy.exe"],
            installs: &[("LOCALAPPDATA", r"Programs\Antigravity\Antigravity.exe")],
        },
        Candidate {
            id: "vscode-insiders",
            name: "Visual Studio Code - Insiders",
            binaries: &["code-insiders.cmd", "code-insiders.exe"],
            installs: &[(
                "LOCALAPPDATA",
                r"Programs\Microsoft VS Code Insiders\Code - Insiders.exe",
            )],
        },
        Candidate {
            id: "vscodium",
            name: "VSCodium",
            binaries: &["codium.cmd", "codium.exe"],
            installs: &[("LOCALAPPDATA", r"Programs\VSCodium\VSCodium.exe")],
        },
        Candidate {
            id: "kiro",
            name: "Kiro",
            binaries: &["kiro.cmd", "kiro.exe"],
            installs: &[("LOCALAPPDATA", r"Programs\Kiro\Kiro.exe")],
        },
        Candidate {
            id: "trae",
            name: "Trae",
            binaries: &["trae.cmd", "trae.exe"],
            installs: &[("LOCALAPPDATA", r"Programs\Trae\Trae.exe")],
        },
        Candidate {
            id: "helix",
            name: "Helix",
            binaries: &["hx.exe"],
            installs: &[],
        },
        Candidate {
            id: "vim",
            name: "Vim",
            binaries: &["vim.exe"],
            installs: &[],
        },
    ];

    let mut editors: Vec<ExternalEditor> = CANDIDATES
        .iter()
        .filter_map(|candidate| {
            let command = candidate
                .binaries
                .iter()
                .find(|binary| binary_on_path(binary))
                .map(|binary| binary.to_string())
                .or_else(|| installed_binary(candidate.installs))?;
            Some(ExternalEditor {
                id: candidate.id.to_string(),
                name: candidate.name.to_string(),
                command,
                bundle_id: None,
            })
        })
        .collect();

    if editors.is_empty() {
        editors.push(ExternalEditor {
            id: "system".to_string(),
            name: "Notepad".to_string(),
            command: "notepad.exe".to_string(),
            bundle_id: None,
        });
    }

    editors
}

#[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
fn detect_editors() -> Vec<ExternalEditor> {
    struct Candidate {
        id: &'static str,
        name: &'static str,
        /// Executables checked on PATH and snap/Flatpak export directories.
        binaries: &'static [&'static str],
        /// Flatpak application IDs that install the same editor.
        flatpak: &'static [&'static str],
    }

    const CANDIDATES: &[Candidate] = &[
        Candidate {
            id: "cursor",
            name: "Cursor",
            binaries: &["cursor"],
            flatpak: &[],
        },
        Candidate {
            id: "vscode",
            name: "Visual Studio Code",
            binaries: &["code"],
            flatpak: &["com.visualstudio.code"],
        },
        Candidate {
            id: "zed",
            name: "Zed",
            binaries: &["zed", "zeditor"],
            flatpak: &["dev.zed.Zed"],
        },
        Candidate {
            id: "sublime-text",
            name: "Sublime Text",
            binaries: &["subl"],
            flatpak: &["com.sublimetext.Three"],
        },
        Candidate {
            id: "windsurf",
            name: "Windsurf",
            binaries: &["windsurf"],
            flatpak: &[],
        },
        Candidate {
            id: "intellij-idea",
            name: "IntelliJ IDEA",
            binaries: &["idea"],
            flatpak: &[
                "com.jetbrains.IntelliJ-IDEA-Community",
                "com.jetbrains.IntelliJ-IDEA-Ultimate",
            ],
        },
        Candidate {
            id: "webstorm",
            name: "WebStorm",
            binaries: &["webstorm"],
            flatpak: &["com.jetbrains.WebStorm"],
        },
        Candidate {
            id: "neovim",
            name: "Neovim",
            binaries: &["nvim"],
            flatpak: &[],
        },
        Candidate {
            id: "gedit",
            name: "gedit",
            binaries: &["gedit"],
            flatpak: &["org.gnome.gedit"],
        },
        Candidate {
            id: "kate",
            name: "Kate",
            binaries: &["kate"],
            flatpak: &["org.kde.kate"],
        },
        Candidate {
            id: "grok-build",
            name: "Grok Build",
            binaries: &["grok", "grok-build"],
            flatpak: &[],
        },
        Candidate {
            id: "opencode",
            name: "OpenCode",
            binaries: &["opencode"],
            flatpak: &[],
        },
        Candidate {
            id: "antigravity",
            name: "Antigravity",
            binaries: &["agy", "antigravity"],
            flatpak: &[],
        },
        Candidate {
            id: "vscode-insiders",
            name: "Visual Studio Code - Insiders",
            binaries: &["code-insiders"],
            flatpak: &[],
        },
        Candidate {
            id: "vscodium",
            name: "VSCodium",
            binaries: &["codium"],
            flatpak: &["com.vscodium.codium"],
        },
        Candidate {
            id: "rustrover",
            name: "RustRover",
            binaries: &["rustrover"],
            flatpak: &[],
        },
        Candidate {
            id: "pycharm",
            name: "PyCharm",
            binaries: &["pycharm"],
            flatpak: &[
                "com.jetbrains.PyCharm-Community",
                "com.jetbrains.PyCharm-Professional",
            ],
        },
        Candidate {
            id: "goland",
            name: "GoLand",
            binaries: &["goland"],
            flatpak: &["com.jetbrains.GoLand"],
        },
        Candidate {
            id: "clion",
            name: "CLion",
            binaries: &["clion"],
            flatpak: &["com.jetbrains.CLion"],
        },
        Candidate {
            id: "android-studio",
            name: "Android Studio",
            binaries: &["studio", "android-studio"],
            flatpak: &["com.google.AndroidStudio"],
        },
        Candidate {
            id: "helix",
            name: "Helix",
            binaries: &["hx", "helix"],
            flatpak: &[],
        },
        Candidate {
            id: "vim",
            name: "Vim",
            binaries: &["vim"],
            flatpak: &[],
        },
        Candidate {
            id: "nano",
            name: "nano",
            binaries: &["nano"],
            flatpak: &[],
        },
    ];

    let mut editors: Vec<ExternalEditor> = CANDIDATES
        .iter()
        .filter_map(|candidate| {
            let command = candidate
                .binaries
                .iter()
                .chain(candidate.flatpak.iter())
                .find_map(|binary| linux_command(binary))?;
            Some(ExternalEditor {
                id: candidate.id.to_string(),
                name: candidate.name.to_string(),
                command,
                bundle_id: None,
            })
        })
        .collect();

    if editors.is_empty() {
        editors.push(ExternalEditor {
            id: "system".to_string(),
            name: "System Default".to_string(),
            command: "xdg-open".to_string(),
            bundle_id: None,
        });
    }

    editors
}

/// Auto-detect installed terminals/shells on the current OS (Ghostty, Warp, iTerm2, Terminal, etc.).
pub fn detect_external_shells() -> Vec<ExternalShell> {
    detect_shells()
}

#[cfg(target_os = "macos")]
fn detect_shells() -> Vec<ExternalShell> {
    struct Candidate {
        id: &'static str,
        name: &'static str,
        command: &'static str,
        app: &'static str,
    }

    const CANDIDATES: &[Candidate] = &[
        Candidate {
            id: "ghostty",
            name: "Ghostty",
            command: "ghostty",
            app: "Ghostty",
        },
        Candidate {
            id: "ghostty-nightly",
            name: "Ghostty Nightly",
            command: "ghostty",
            app: "Ghostty Nightly",
        },
        Candidate {
            id: "rex",
            name: "Rex",
            command: "rex",
            app: "Rex",
        },
        Candidate {
            id: "rex-beta",
            name: "Rex Beta",
            command: "rex",
            app: "Rex Beta",
        },
        Candidate {
            id: "rex-nightly",
            name: "Rex Nightly",
            command: "rex",
            app: "Rex Nightly",
        },
        Candidate {
            id: "warp",
            name: "Warp",
            command: "warp",
            app: "Warp",
        },
        Candidate {
            id: "warp-preview",
            name: "WarpPreview",
            command: "warp",
            app: "WarpPreview",
        },
        Candidate {
            id: "iterm",
            name: "iTerm",
            command: "open",
            app: "iTerm",
        },
        Candidate {
            id: "wezterm",
            name: "WezTerm",
            command: "wezterm",
            app: "WezTerm",
        },
        Candidate {
            id: "kitty",
            name: "kitty",
            command: "kitty",
            app: "kitty",
        },
        Candidate {
            id: "alacritty",
            name: "Alacritty",
            command: "alacritty",
            app: "Alacritty",
        },
        Candidate {
            id: "cmux",
            name: "cmux",
            command: "cmux",
            app: "cmux",
        },
        Candidate {
            id: "cmux-nightly",
            name: "cmux NIGHTLY",
            command: "cmux",
            app: "cmux NIGHTLY",
        },
        Candidate {
            id: "rio",
            name: "Rio",
            command: "rio",
            app: "Rio",
        },
        Candidate {
            id: "hyper",
            name: "Hyper",
            command: "hyper",
            app: "Hyper",
        },
        Candidate {
            id: "tabby",
            name: "Tabby",
            command: "tabby",
            app: "Tabby",
        },
        Candidate {
            id: "wave",
            name: "Wave",
            command: "wave",
            app: "Wave",
        },
    ];

    let mut shells: Vec<ExternalShell> = CANDIDATES
        .iter()
        .filter(|candidate| app_bundle_exists(candidate.app))
        .map(|candidate| ExternalShell {
            id: candidate.id.to_string(),
            name: candidate.name.to_string(),
            command: candidate.command.to_string(),
        })
        .collect();

    shells.push(ExternalShell {
        id: "terminal".to_string(),
        name: "Terminal".to_string(),
        command: "open".to_string(),
    });

    shells
}

#[cfg(target_os = "windows")]
fn detect_shells() -> Vec<ExternalShell> {
    struct Candidate {
        id: &'static str,
        name: &'static str,
        command: &'static str,
        /// Installed executables as (environment variable, path below it).
        installs: &'static [(&'static str, &'static str)],
    }

    const CANDIDATES: &[Candidate] = &[
        Candidate {
            id: "windows-terminal",
            name: "Windows Terminal",
            command: "wt.exe",
            installs: &[],
        },
        Candidate {
            id: "powershell",
            name: "PowerShell 7",
            command: "pwsh.exe",
            installs: &[],
        },
        Candidate {
            id: "git-bash",
            name: "Git Bash",
            command: "git-bash.exe",
            installs: &[("PROGRAMFILES", r"Git\git-bash.exe")],
        },
        Candidate {
            id: "wezterm",
            name: "WezTerm",
            command: "wezterm.exe",
            installs: &[],
        },
        Candidate {
            id: "alacritty",
            name: "Alacritty",
            command: "alacritty.exe",
            installs: &[],
        },
    ];

    let mut shells: Vec<ExternalShell> = CANDIDATES
        .iter()
        .filter_map(|candidate| {
            let command = if binary_on_path(candidate.command) {
                Some(candidate.command.to_string())
            } else {
                installed_binary(candidate.installs)
            }?;
            Some(ExternalShell {
                id: candidate.id.to_string(),
                name: candidate.name.to_string(),
                command,
            })
        })
        .collect();

    shells.push(ExternalShell {
        id: "windows-powershell".to_string(),
        name: "Windows PowerShell".to_string(),
        command: "powershell.exe".to_string(),
    });
    shells.push(ExternalShell {
        id: "command-prompt".to_string(),
        name: "Command Prompt".to_string(),
        command: "cmd.exe".to_string(),
    });

    shells
}

#[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
fn detect_shells() -> Vec<ExternalShell> {
    struct Candidate {
        id: &'static str,
        name: &'static str,
        command: &'static str,
    }

    const CANDIDATES: &[Candidate] = &[
        Candidate {
            id: "ghostty",
            name: "Ghostty",
            command: "ghostty",
        },
        Candidate {
            id: "warp",
            name: "Warp",
            command: "warp-terminal",
        },
        Candidate {
            id: "kitty",
            name: "kitty",
            command: "kitty",
        },
        Candidate {
            id: "alacritty",
            name: "Alacritty",
            command: "alacritty",
        },
        Candidate {
            id: "wezterm",
            name: "WezTerm",
            command: "wezterm",
        },
        Candidate {
            id: "gnome-terminal",
            name: "GNOME Terminal",
            command: "gnome-terminal",
        },
        Candidate {
            id: "konsole",
            name: "Konsole",
            command: "konsole",
        },
        Candidate {
            id: "xfce4-terminal",
            name: "Xfce Terminal",
            command: "xfce4-terminal",
        },
        Candidate {
            id: "foot",
            name: "foot",
            command: "foot",
        },
        Candidate {
            id: "xterm",
            name: "xterm",
            command: "xterm",
        },
    ];

    CANDIDATES
        .iter()
        .filter_map(|candidate| {
            let command = resolve_binary(candidate.command)?;
            Some(ExternalShell {
                id: candidate.id.to_string(),
                name: candidate.name.to_string(),
                command,
            })
        })
        .collect()
}

#[cfg(target_os = "macos")]
fn find_app_bundle(app: &str) -> Option<PathBuf> {
    let bundle = format!("{app}.app");
    let mut roots = vec![PathBuf::from("/Applications")];
    if let Some(home) = dirs::home_dir() {
        let user_apps = home.join("Applications");
        roots.push(user_apps.join("JetBrains Toolbox"));
        roots.push(user_apps);
    }
    roots
        .into_iter()
        .map(|root| root.join(&bundle))
        .find(|p| p.exists())
}

#[cfg(target_os = "macos")]
fn app_bundle_exists(app: &str) -> bool {
    find_app_bundle(app).is_some()
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(metadata) = std::fs::metadata(path) else {
        return false;
    };
    if !metadata.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

pub(crate) fn resolve_binary(name: &str) -> Option<String> {
    if let Some(path) = std::env::var_os("PATH")
        && std::env::split_paths(&path).any(|dir| is_executable_file(&dir.join(name)))
    {
        return Some(name.to_string());
    }
    #[cfg(unix)]
    {
        let mut extra = vec![
            PathBuf::from("/opt/homebrew/bin"),
            PathBuf::from("/usr/local/bin"),
        ];
        if let Some(home) = dirs::home_dir() {
            extra.push(home.join(".local/bin"));
            extra.push(home.join(".opencode/bin"));
            extra.push(home.join(".cargo/bin"));
            extra.push(home.join(".bun/bin"));
        }
        extra
            .into_iter()
            .map(|dir| dir.join(name))
            .find(|path| is_executable_file(path))
            .map(|path| path.to_string_lossy().into_owned())
    }
    #[cfg(not(unix))]
    {
        None
    }
}

#[cfg(target_os = "windows")]
fn binary_on_path(name: &str) -> bool {
    resolve_binary(name).is_some()
}

#[cfg(target_os = "windows")]
fn installed_binary(installs: &[(&str, &str)]) -> Option<String> {
    installs.iter().find_map(|(root, relative)| {
        let root = std::env::var_os(root)?;
        let path = PathBuf::from(root).join(relative);
        path.is_file().then(|| path.to_string_lossy().into_owned())
    })
}

#[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
fn linux_command(name: &str) -> Option<String> {
    if let Some(command) = resolve_binary(name) {
        return Some(command);
    }

    let mut roots = vec![
        PathBuf::from("/var/lib/flatpak/exports/bin"),
        PathBuf::from("/snap/bin"),
    ];
    if let Some(home) = dirs::home_dir() {
        roots.push(home.join(".local/share/flatpak/exports/bin"));
    }

    roots
        .iter()
        .map(|root| root.join(name))
        .find(|path| is_executable_file(path))
        .map(|path| path.to_string_lossy().into_owned())
}

/// Prefix a relative path beginning with `-` so downstream CLIs do not parse it as an option flag.
fn safe_path_arg(path: &Path) -> Cow<'_, Path> {
    if path.is_relative() && path.as_os_str().as_encoded_bytes().starts_with(b"-") {
        Cow::Owned(Path::new(".").join(path))
    } else {
        Cow::Borrowed(path)
    }
}

/// Launch a file or directory in the chosen external editor, opening terminal-based editors
/// inside `shell` (or a default terminal) when needed.
pub fn open_in_editor_with_shell(
    editor: &ExternalEditor,
    shell: Option<&ExternalShell>,
    target: &Path,
) -> Result<()> {
    #[cfg(target_os = "macos")]
    {
        if is_terminal_editor(editor) {
            return open_terminal_editor_macos(editor, shell, target);
        }
        if let Some(bundle_path) = find_app_bundle(&editor.name) {
            Command::new("open")
                .arg("-a")
                .arg(&bundle_path)
                .arg("--")
                .arg(safe_path_arg(target).as_os_str())
                .spawn()?;
            return Ok(());
        }
        if editor.bundle_id.is_some() || editor.name.ends_with(".app") {
            Command::new("open")
                .arg("-a")
                .arg(&editor.name)
                .arg("--")
                .arg(safe_path_arg(target).as_os_str())
                .spawn()?;
            return Ok(());
        }
    }

    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;

        let _ = shell;
        let command = editor.command.to_ascii_lowercase();
        if command.ends_with(".cmd") || command.ends_with(".bat") {
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            let cmd = editor.command.as_str();
            let tgt = target.to_str().ok_or_else(|| {
                crate::git::model::GitError::InvalidInput(
                    "editor target path is not valid UTF-8".to_string(),
                )
            })?;
            let is_unsafe = |ch: char| {
                matches!(
                    ch,
                    '\0' | '\r' | '\n' | '&' | '|' | '<' | '>' | '^' | '%' | '!' | '"'
                )
            };
            if cmd.chars().any(is_unsafe) {
                return Err(crate::git::model::GitError::InvalidInput(
                    "editor command contains unsupported cmd.exe characters".to_string(),
                ));
            }
            if tgt.chars().any(is_unsafe) {
                return Err(crate::git::model::GitError::InvalidInput(
                    "editor target path contains unsupported cmd.exe characters".to_string(),
                ));
            }
            let trailing_backslashes = tgt.bytes().rev().take_while(|&b| b == b'\\').count();
            let escaped_tgt = if trailing_backslashes == 0 {
                Cow::Borrowed(tgt)
            } else {
                Cow::Owned(format!("{tgt}{}", "\\".repeat(trailing_backslashes)))
            };
            Command::new("cmd")
                .arg("/C")
                .raw_arg(format!("\"\"{cmd}\" \"{escaped_tgt}\"\""))
                .creation_flags(CREATE_NO_WINDOW)
                .spawn()?;
            return Ok(());
        }
        if is_terminal_editor(editor) {
            const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;
            let mut process = Command::new(&editor.command);
            if target.is_dir() {
                process.current_dir(target);
            }
            process
                .arg(safe_path_arg(target).as_os_str())
                .creation_flags(CREATE_NEW_CONSOLE)
                .spawn()?;
            return Ok(());
        }
    }

    #[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
    {
        if is_terminal_editor(editor)
            && let Some(shell) = shell
        {
            return open_terminal_editor_linux(editor, shell, target);
        }
    }

    Command::new(&editor.command)
        .arg(safe_path_arg(target).as_os_str())
        .spawn()?;
    Ok(())
}

/// Launch a file or directory in the chosen external editor.
pub fn open_in_editor(editor: &ExternalEditor, target: &Path) -> Result<()> {
    open_in_editor_with_shell(editor, None, target)
}

fn is_terminal_editor(editor: &ExternalEditor) -> bool {
    if matches!(
        editor.id.as_str(),
        "neovim" | "nvim" | "vim" | "helix" | "hx" | "nano"
    ) {
        return true;
    }
    editor.bundle_id.is_none()
        && Path::new(&editor.command)
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| {
                matches!(
                    name.to_ascii_lowercase().as_str(),
                    "nvim"
                        | "nvim.exe"
                        | "vim"
                        | "vim.exe"
                        | "vi"
                        | "hx"
                        | "hx.exe"
                        | "helix"
                        | "nano"
                        | "emacs"
                )
            })
}

#[cfg(target_os = "macos")]
fn open_terminal_editor_macos(
    editor: &ExternalEditor,
    shell: Option<&ExternalShell>,
    target: &Path,
) -> Result<()> {
    let target = safe_path_arg(target);
    let shell_id = shell.map(|s| s.id.as_str());
    match shell_id {
        Some("ghostty" | "ghostty-nightly") => {
            let app = shell.map(|s| s.name.as_str()).unwrap_or("Ghostty");
            Command::new("open")
                .args(["-na", app, "--args", "-e", &editor.command])
                .arg(target.as_os_str())
                .spawn()?;
        }
        Some("kitty") => {
            Command::new("open")
                .args(["-na", "kitty", "--args", &editor.command])
                .arg(target.as_os_str())
                .spawn()?;
        }
        Some("alacritty") => {
            Command::new("open")
                .args(["-na", "Alacritty", "--args", "-e", &editor.command])
                .arg(target.as_os_str())
                .spawn()?;
        }
        Some("wezterm") => {
            Command::new("open")
                .args(["-na", "WezTerm", "--args", "start", "--", &editor.command])
                .arg(target.as_os_str())
                .spawn()?;
        }
        Some("iterm") => {
            let cmd = format!(
                "{} {}",
                shell_quote(&editor.command),
                shell_quote(&target.to_string_lossy())
            );
            Command::new("osascript")
                .args([
                    "-e",
                    "on run argv",
                    "-e",
                    "tell application \"iTerm\"",
                    "-e",
                    "activate",
                    "-e",
                    "create window with default profile command (item 1 of argv)",
                    "-e",
                    "end tell",
                    "-e",
                    "end run",
                    "--",
                    &cmd,
                ])
                .spawn()?;
        }
        _ => {
            let cmd = format!(
                "{} {}",
                shell_quote(&editor.command),
                shell_quote(&target.to_string_lossy())
            );
            Command::new("osascript")
                .args([
                    "-e",
                    "on run argv",
                    "-e",
                    "tell application \"Terminal\"",
                    "-e",
                    "activate",
                    "-e",
                    "do script (item 1 of argv)",
                    "-e",
                    "end tell",
                    "-e",
                    "end run",
                    "--",
                    &cmd,
                ])
                .spawn()?;
        }
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

#[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
fn open_terminal_editor_linux(
    editor: &ExternalEditor,
    shell: &ExternalShell,
    target: &Path,
) -> Result<()> {
    let command = Path::new(&shell.command)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(shell.command.as_str());

    let target = safe_path_arg(target);
    let mut process = Command::new(&shell.command);
    match command {
        "gnome-terminal" => {
            process
                .arg("--")
                .arg(&editor.command)
                .arg(target.as_os_str());
        }
        "kitty" => {
            process.arg(&editor.command).arg(target.as_os_str());
        }
        "wezterm" => {
            process
                .args(["start", "--", &editor.command])
                .arg(target.as_os_str());
        }
        "xfce4-terminal" => {
            process
                .arg("-x")
                .arg(&editor.command)
                .arg(target.as_os_str());
        }
        _ => {
            process
                .arg("-e")
                .arg(&editor.command)
                .arg(target.as_os_str());
        }
    }
    process.spawn()?;
    Ok(())
}

/// Open a terminal window at `repo_path` in the chosen external shell.
pub fn open_in_shell(shell: &ExternalShell, repo_path: &Path) -> Result<()> {
    #[cfg(target_os = "macos")]
    {
        let repo_arg = safe_path_arg(repo_path);
        if let Some(bundle_path) = find_app_bundle(&shell.name) {
            Command::new("open")
                .arg("-a")
                .arg(&bundle_path)
                .arg("--")
                .arg(repo_arg.as_os_str())
                .spawn()?;
        } else {
            Command::new("open")
                .arg("-a")
                .arg(&shell.name)
                .arg("--")
                .arg(repo_arg.as_os_str())
                .spawn()?;
        }
        Ok(())
    }

    #[cfg(target_os = "windows")]
    {
        open_in_shell_windows(shell, repo_path)
    }

    #[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
    {
        open_in_shell_linux(shell, repo_path)
    }
}

#[cfg(target_os = "windows")]
fn open_in_shell_windows(shell: &ExternalShell, repo_path: &Path) -> Result<()> {
    let command = Path::new(&shell.command)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(shell.command.as_str())
        .to_ascii_lowercase();

    match command.as_str() {
        "wt.exe" => {
            Command::new(&shell.command)
                .arg("-d")
                .arg(safe_path_arg(repo_path).as_os_str())
                .spawn()?;
        }
        "git-bash.exe" => {
            Command::new(&shell.command)
                .arg(format!("--cd={}", repo_path.display()))
                .spawn()?;
        }
        "pwsh.exe" | "powershell.exe" | "cmd.exe" => {
            use std::os::windows::process::CommandExt;
            const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;
            Command::new(&shell.command)
                .current_dir(repo_path)
                .creation_flags(CREATE_NEW_CONSOLE)
                .spawn()?;
        }
        _ => {
            Command::new(&shell.command)
                .current_dir(repo_path)
                .spawn()?;
        }
    }

    Ok(())
}

#[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
fn open_in_shell_linux(shell: &ExternalShell, repo_path: &Path) -> Result<()> {
    let command = Path::new(&shell.command)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(shell.command.as_str());

    let repo_arg = safe_path_arg(repo_path);
    let mut process = Command::new(&shell.command);
    match command {
        "gnome-terminal" => {
            process.arg("--working-directory").arg(repo_arg.as_os_str());
        }
        "konsole" => {
            process.arg("--workdir").arg(repo_arg.as_os_str());
        }
        "kitty" => {
            process.arg("--directory").arg(repo_arg.as_os_str());
        }
        "alacritty" | "ghostty" => {
            process.arg("--working-directory").arg(repo_arg.as_os_str());
        }
        _ => {
            process.current_dir(repo_path);
        }
    }
    process.spawn()?;

    Ok(())
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
fn nearest_existing_dir(target: &Path) -> &Path {
    target
        .ancestors()
        .find(|ancestor| !ancestor.as_os_str().is_empty() && ancestor.is_dir())
        .unwrap_or_else(|| Path::new("."))
}

/// Reveal a file or directory in Finder / Explorer / file manager.
pub fn reveal_in_file_manager(target: &Path) -> Result<()> {
    #[cfg(target_os = "macos")]
    {
        let mut command = Command::new("open");
        if target.symlink_metadata().is_err() {
            let dir = nearest_existing_dir(target);
            command.arg("--").arg(safe_path_arg(dir).as_os_str());
        } else {
            if !target.is_dir() {
                command.arg("-R");
            }
            command.arg("--").arg(safe_path_arg(target).as_os_str());
        }
        command.spawn()?;
        Ok(())
    }

    #[cfg(target_os = "windows")]
    {
        let mut command = Command::new("explorer.exe");
        if target.symlink_metadata().is_err() {
            command.arg(nearest_existing_dir(target));
        } else if target.is_dir() {
            command.arg(target);
        } else {
            command.arg(format!("/select,{}", target.display()));
        }
        command.spawn()?;
        Ok(())
    }

    #[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
    {
        let dir = if target.is_dir() {
            target
        } else {
            target
                .parent()
                .filter(|parent| !parent.as_os_str().is_empty())
                .unwrap_or_else(|| Path::new("."))
        };
        Command::new("xdg-open")
            .arg(safe_path_arg(dir).as_os_str())
            .spawn()?;
        Ok(())
    }
}
