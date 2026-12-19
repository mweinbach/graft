//! Collapsible, single-child-compacted file tree builder shared by Changes and History.

use std::collections::{BTreeMap, BTreeSet};

use git_core::FileChange;

/// One flattened row in a collapsible directory tree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TreeRow {
    Folder {
        /// Full slash-separated folder path (used as stable collapse key).
        key: String,
        /// Display label (compacted when intermediate folders have a single child folder).
        display: String,
        depth: usize,
        collapsed: bool,
        /// Indices into the original `files` slice for every file under this folder.
        file_indices: Vec<usize>,
    },
    File {
        /// Index into the original `files` slice.
        file_index: usize,
        /// Basename shown at this tree node.
        name: String,
        depth: usize,
    },
}

#[derive(Default)]
struct DirNode {
    dirs: BTreeMap<String, DirNode>,
    files: Vec<(String, usize)>,
}

impl DirNode {
    fn collect_indices(&self, out: &mut Vec<usize>) {
        for (_, idx) in &self.files {
            out.push(*idx);
        }
        for child in self.dirs.values() {
            child.collect_indices(out);
        }
    }
}

/// Build a flattened list of visible folders and files for `visible_indices` into `files`.
pub fn build_tree_rows(
    files: &[FileChange],
    visible_indices: &[usize],
    collapsed: &BTreeSet<String>,
) -> Vec<TreeRow> {
    let mut root = DirNode::default();
    for &idx in visible_indices {
        let Some(file) = files.get(idx) else {
            continue;
        };
        let mut parts = file.path.split('/').filter(|p| !p.is_empty()).peekable();
        let mut cursor = &mut root;
        while let Some(part) = parts.next() {
            if parts.peek().is_none() {
                cursor.files.push((part.to_string(), idx));
            } else {
                cursor = cursor.dirs.entry(part.to_string()).or_default();
            }
        }
    }
    let mut out = Vec::with_capacity(visible_indices.len() + 8);
    flatten_dir(&root, "", 0, collapsed, &mut out);
    out
}

fn flatten_dir(
    node: &DirNode,
    prefix: &str,
    depth: usize,
    collapsed: &BTreeSet<String>,
    out: &mut Vec<TreeRow>,
) {
    let mut dir_keys: Vec<&String> = node.dirs.keys().collect();
    dir_keys.sort_by(|a, b| {
        a.to_ascii_lowercase()
            .cmp(&b.to_ascii_lowercase())
            .then_with(|| a.cmp(b))
    });

    for key in dir_keys {
        let mut display = key.clone();
        let mut full_key = if prefix.is_empty() {
            key.clone()
        } else {
            format!("{prefix}/{key}")
        };
        let mut current = &node.dirs[key];
        while current.dirs.len() == 1 && current.files.is_empty() {
            let (next_name, next_node) = current.dirs.iter().next().expect("len == 1");
            display.push('/');
            display.push_str(next_name);
            full_key.push('/');
            full_key.push_str(next_name);
            current = next_node;
        }
        let mut file_indices = Vec::new();
        current.collect_indices(&mut file_indices);
        file_indices.sort_unstable();
        let is_collapsed = collapsed.contains(&full_key);
        out.push(TreeRow::Folder {
            key: full_key.clone(),
            display,
            depth,
            collapsed: is_collapsed,
            file_indices,
        });
        if !is_collapsed {
            flatten_dir(current, &full_key, depth + 1, collapsed, out);
        }
    }

    let mut files = node.files.clone();
    files.sort_by(|a, b| {
        a.0.to_ascii_lowercase()
            .cmp(&b.0.to_ascii_lowercase())
            .then_with(|| a.0.cmp(&b.0))
    });
    for (name, file_index) in files {
        out.push(TreeRow::File {
            file_index,
            name,
            depth,
        });
    }
}
