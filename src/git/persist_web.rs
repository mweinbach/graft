//! Persistence and the external editor, shell and file manager in the browser, where there is no
//! disk and no other app: preferences live for the page's visit, and opening something says why
//! it can't.

use std::path::Path;

use crate::git::model::{ExternalEditor, ExternalShell, GitError, PersistedStore, Result};

/// The browser keeps the store in memory for the visit; there is nothing to write.
pub fn save_store(_store: &PersistedStore) -> Result<()> {
    Ok(())
}

pub fn open_in_editor(_editor: &ExternalEditor, _target: &Path) -> Result<()> {
    Err(GitError::Unavailable(
        "the live demo has no files on disk to open",
    ))
}

pub fn open_in_editor_with_shell(
    _editor: &ExternalEditor,
    _shell: Option<&ExternalShell>,
    _target: &Path,
) -> Result<()> {
    Err(GitError::Unavailable(
        "the live demo has no files on disk to open",
    ))
}

pub fn open_in_shell(_shell: &ExternalShell, _repo_path: &Path) -> Result<()> {
    Err(GitError::Unavailable(
        "the live demo has no folder on disk to open a terminal in",
    ))
}

pub fn reveal_in_file_manager(_target: &Path) -> Result<()> {
    Err(GitError::Unavailable(
        "the live demo has no files on disk to show",
    ))
}
