//! Collapsible, single-child-compacted file tree builder shared by Changes and History.

use std::collections::{BTreeMap, BTreeSet};

use crate::git::FileChange;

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
        let mut stack = vec![self];
        while let Some(node) = stack.pop() {
            out.extend(node.files.iter().map(|(_, idx)| *idx));
            stack.extend(node.dirs.values());
        }
    }
}

enum FlattenWork<'a> {
    Dir {
        node: &'a DirNode,
        prefix: String,
        depth: usize,
    },
    Row(TreeRow),
}

/// Build a flattened list of visible folders and files for `visible_indices` into `files`.
pub fn build_tree_rows(
    files: &[FileChange],
    visible_indices: &[usize],
    collapsed: &BTreeSet<String>,
) -> Vec<TreeRow> {
    let mut root = DirNode::default();
    let mut seen = BTreeSet::new();
    for &idx in visible_indices {
        let Some(file) = files.get(idx) else {
            continue;
        };
        if !seen.insert(idx) {
            continue;
        }
        let trailing_slash = file.path.ends_with('/');
        let mut parts = file.path.split('/').filter(|p| !p.is_empty()).peekable();
        if parts.peek().is_none() {
            root.files.push((file.path.clone(), idx));
            continue;
        }
        let mut cursor = &mut root;
        while let Some(part) = parts.next() {
            if parts.peek().is_none() {
                let name = if trailing_slash {
                    format!("{part}/")
                } else {
                    part.to_string()
                };
                cursor.files.push((name, idx));
            } else {
                cursor = cursor.dirs.entry(part.to_string()).or_default();
            }
        }
    }
    let mut out = Vec::with_capacity(seen.len() + 8);
    flatten_dir(&root, collapsed, &mut out);
    out
}

fn flatten_dir(root: &DirNode, collapsed: &BTreeSet<String>, out: &mut Vec<TreeRow>) {
    let mut stack = vec![FlattenWork::Dir {
        node: root,
        prefix: String::new(),
        depth: 0,
    }];

    while let Some(work) = stack.pop() {
        let (node, prefix, depth) = match work {
            FlattenWork::Row(row) => {
                out.push(row);
                continue;
            }
            FlattenWork::Dir {
                node,
                prefix,
                depth,
            } => (node, prefix, depth),
        };

        // Push files first (reversed) so the LIFO stack emits sorted dirs before sorted files.
        let mut files: Vec<(String, &str, usize)> = node
            .files
            .iter()
            .map(|(name, idx)| (name.to_lowercase(), name.as_str(), *idx))
            .collect();
        files.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(b.1)));
        for (_, name, file_index) in files.into_iter().rev() {
            stack.push(FlattenWork::Row(TreeRow::File {
                file_index,
                name: name.to_string(),
                depth,
            }));
        }

        let mut dir_keys: Vec<(String, &String)> =
            node.dirs.keys().map(|k| (k.to_lowercase(), k)).collect();
        dir_keys.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(b.1)));

        for (_, key) in dir_keys.into_iter().rev() {
            let mut display = key.clone();
            let mut full_key = if prefix.is_empty() {
                key.clone()
            } else {
                format!("{prefix}/{key}")
            };
            let mut current = &node.dirs[key];
            while current.dirs.len() == 1
                && current.files.is_empty()
                && !collapsed.contains(&full_key)
            {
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
            file_indices.dedup();
            let is_collapsed = collapsed.contains(&full_key);
            if !is_collapsed {
                stack.push(FlattenWork::Dir {
                    node: current,
                    prefix: full_key.clone(),
                    depth: depth + 1,
                });
            }
            stack.push(FlattenWork::Row(TreeRow::Folder {
                key: full_key,
                display,
                depth,
                collapsed: is_collapsed,
                file_indices,
            }));
        }
    }
}
