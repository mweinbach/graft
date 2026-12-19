//! Core Git, GitHub, and persistence engine for graft.

pub mod branch_ops;
pub mod commit_ops;
pub mod diff;
pub mod git_exec;
// In the browser (wasm32, rune.recipes) there is no network, no processes and no disk: these two
// are swapped for twins with the same public items the app uses there, which say so.
#[cfg_attr(target_arch = "wasm32", path = "github_web.rs")]
pub mod github;
mod github_links;
pub mod history;
pub mod model;
#[cfg(not(target_arch = "wasm32"))]
pub mod opencode;
#[cfg(not(target_arch = "wasm32"))]
pub mod origin;
#[cfg_attr(target_arch = "wasm32", path = "persist_web.rs")]
pub mod persist;
pub mod remote_ops;
pub mod status;
#[cfg(test)]
mod tests;

pub use model::*;
