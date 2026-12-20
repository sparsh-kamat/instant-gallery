//! Folder tree for the sidebar, built purely from the indexed items' paths
//! (no disk access). A folder appears only if media lives somewhere beneath it;
//! roots always appear.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use crate::MediaItem;

/// One folder in the tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderNode {
    pub path: PathBuf,
    pub name: String,
    /// 0 for a root.
    pub depth: usize,
    /// Items in this folder *including* all subfolders.
    pub count: usize,
    pub children: Vec<FolderNode>,
}

/// One visible row of the flattened tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderRow {
    pub path: PathBuf,
    pub name: String,
    pub depth: usize,
    pub count: usize,
    pub has_children: bool,
    pub expanded: bool,
}

fn display_name(path: &Path) -> String {
    match path.file_name() {
        Some(n) => n.to_string_lossy().into_owned(),
        None => path.to_string_lossy().into_owned(),
    }
}

/// Case-insensitive comparison where digit runs compare by value ("2" < "10").
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let mut ai = a.chars().flat_map(char::to_lowercase).peekable();
    let mut bi = b.chars().flat_map(char::to_lowercase).peekable();
    loop {
        match (ai.peek().copied(), bi.peek().copied()) {
            (None, None) => return a.cmp(b),
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(x), Some(y)) if x.is_ascii_digit() && y.is_ascii_digit() => {
                let na = take_digits(&mut ai);
                let nb = take_digits(&mut bi);
                let (ta, tb) = (na.trim_start_matches('0'), nb.trim_start_matches('0'));
                let ord = ta.len().cmp(&tb.len()).then_with(|| ta.cmp(tb));
                if ord != Ordering::Equal {
                    return ord;
                }
            }
            (Some(x), Some(y)) => {
                if x != y {
                    return x.cmp(&y);
                }
                ai.next();
                bi.next();
            }
        }
    }
}

fn take_digits(it: &mut std::iter::Peekable<impl Iterator<Item = char>>) -> String {
    let mut s = String::new();
    while let Some(&c) = it.peek() {
        if !c.is_ascii_digit() {
            break;
        }
        s.push(c);
        it.next();
    }
    s
}

struct Slot {
    path: PathBuf,
    name: String,
    count: usize,
    children: Vec<usize>,
}

/// Build one tree per root (same order as `roots`). Single pass over `items`.
/// Roots nested inside other roots are independent: each tree counts every item
/// beneath its own root.
pub fn build_tree(roots: &[PathBuf], items: &[MediaItem]) -> Vec<FolderNode> {
    // Items per containing directory.
    let mut dirs: HashMap<&Path, usize> = HashMap::new();
    for it in items {
        if let Some(dir) = it.path.parent() {
            *dirs.entry(dir).or_insert(0) += 1;
        }
    }
    roots.iter().map(|root| build_root(root, &dirs)).collect()
}

fn build_root(root: &Path, dirs: &HashMap<&Path, usize>) -> FolderNode {
    let mut slots = vec![Slot { path: root.to_path_buf(), name: display_name(root), count: 0, children: Vec::new() }];
    let mut index: HashMap<PathBuf, usize> = HashMap::new();
    index.insert(root.to_path_buf(), 0);
    for (&dir, &n) in dirs {
        let Ok(rel) = dir.strip_prefix(root) else { continue };
        let mut cur = 0usize;
        slots[0].count += n;
        let mut path = root.to_path_buf();
        for comp in rel.components() {
            path.push(comp);
            let next = match index.get(&path) {
                Some(&i) => i,
                None => {
                    let i = slots.len();
                    let name = comp.as_os_str().to_string_lossy().into_owned();
                    slots.push(Slot { path: path.clone(), name, count: 0, children: Vec::new() });
                    slots[cur].children.push(i);
                    index.insert(path.clone(), i);
                    i
                }
            };
            slots[next].count += n;
            cur = next;
        }
    }
    to_node(&slots, 0, 0)
}

fn to_node(slots: &[Slot], i: usize, depth: usize) -> FolderNode {
    let s = &slots[i];
    let mut children: Vec<FolderNode> = s.children.iter().map(|&c| to_node(slots, c, depth + 1)).collect();
    children.sort_by(|a, b| natural_cmp(&a.name, &b.name));
    FolderNode { path: s.path.clone(), name: s.name.clone(), depth, count: s.count, children }
}

/// Find a node anywhere in the forest.
pub fn find<'a>(tree: &'a [FolderNode], path: &Path) -> Option<&'a FolderNode> {
    for n in tree {
        if n.path == path {
            return Some(n);
        }
        if path.starts_with(&n.path) {
            if let Some(found) = find(&n.children, path) {
                return Some(found);
            }
        }
    }
    None
}

/// Visible rows in display order. A node's children are shown only if the node
/// itself is visible and expanded.
pub fn flatten_visible(tree: &[FolderNode], expanded: &HashSet<PathBuf>) -> Vec<FolderRow> {
    fn walk(nodes: &[FolderNode], expanded: &HashSet<PathBuf>, out: &mut Vec<FolderRow>) {
        for n in nodes {
            let is_open = !n.children.is_empty() && expanded.contains(&n.path);
            out.push(FolderRow {
                path: n.path.clone(),
                name: n.name.clone(),
                depth: n.depth,
                count: n.count,
                has_children: !n.children.is_empty(),
                expanded: is_open,
            });
            if is_open {
                walk(&n.children, expanded, out);
            }
        }
    }
    let mut out = Vec::new();
    walk(tree, expanded, &mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{MediaKind, Metadata};

    fn item(id: i64, p: &str) -> MediaItem {
        MediaItem {
            id,
            path: PathBuf::from(p),
            kind: MediaKind::Photo,
            size: 1,
            modified: 0,
            created: 0,
            favorite: false,
            meta: Metadata::default(),
        }
    }

    fn items(paths: &[&str]) -> Vec<MediaItem> {
        paths.iter().enumerate().map(|(i, p)| item(i as i64, p)).collect()
    }

    fn roots(r: &[&str]) -> Vec<PathBuf> {
        r.iter().map(PathBuf::from).collect()
    }

    #[test]
    fn nesting_and_recursive_counts() {
        let its = items(&[r"C:\P\a.jpg", r"C:\P\Trips\Goa\1.jpg", r"C:\P\Trips\Goa\2.jpg", r"C:\P\Trips\Manali\1.jpg"]);
        let t = build_tree(&roots(&[r"C:\P"]), &its);
        assert_eq!(t.len(), 1);
        let p = &t[0];
        assert_eq!((p.count, p.depth, p.name.as_str()), (4, 0, "P"));
        assert_eq!(p.children.len(), 1);
        let trips = &p.children[0];
        assert_eq!((trips.name.as_str(), trips.count, trips.depth), ("Trips", 3, 1));
        let names: Vec<_> = trips.children.iter().map(|c| (c.name.as_str(), c.count, c.depth)).collect();
        assert_eq!(names, vec![("Goa", 2, 2), ("Manali", 1, 2)]);
    }

    #[test]
    fn items_directly_in_root() {
        let t = build_tree(&roots(&[r"C:\P"]), &items(&[r"C:\P\a.jpg", r"C:\P\b.jpg"]));
        assert_eq!(t[0].count, 2);
        assert!(t[0].children.is_empty());
    }

    #[test]
    fn empty_root_still_appears() {
        let t = build_tree(&roots(&[r"C:\Empty", r"C:\P"]), &items(&[r"C:\P\a.jpg"]));
        assert_eq!(t.len(), 2);
        assert_eq!(t[0].count, 0);
        assert!(t[0].children.is_empty());
        assert_eq!(t[1].count, 1);
    }

    #[test]
    fn items_outside_roots_ignored_and_prefix_is_component_wise() {
        let t = build_tree(&roots(&[r"C:\P"]), &items(&[r"C:\Pictures\a.jpg", r"D:\x.jpg"]));
        assert_eq!(t[0].count, 0);
    }

    #[test]
    fn natural_sort() {
        let its = items(&[r"C:\P\10\a.jpg", r"C:\P\2\a.jpg", r"C:\P\b\a.jpg", r"C:\P\A\a.jpg", r"C:\P\1\a.jpg"]);
        let t = build_tree(&roots(&[r"C:\P"]), &its);
        let names: Vec<_> = t[0].children.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, vec!["1", "2", "10", "A", "b"]);
        assert_eq!(natural_cmp("img9", "IMG10"), Ordering::Less);
        assert_eq!(natural_cmp("a", "A"), Ordering::Greater); // tie-break is deterministic
    }

    #[test]
    fn flatten_honours_expansion() {
        let its = items(&[r"C:\P\a\b\1.jpg", r"C:\P\a\2.jpg", r"C:\P\c\3.jpg"]);
        let t = build_tree(&roots(&[r"C:\P"]), &its);
        let mut ex = HashSet::new();
        let rows = flatten_visible(&t, &ex);
        assert_eq!(rows.len(), 1);
        assert!(rows[0].has_children && !rows[0].expanded);

        // Grandchild's parent is expanded, but its grandparent is collapsed: still hidden.
        ex.insert(PathBuf::from(r"C:\P\a"));
        assert_eq!(flatten_visible(&t, &ex).len(), 1);

        ex.insert(PathBuf::from(r"C:\P"));
        let rows = flatten_visible(&t, &ex);
        let got: Vec<_> = rows.iter().map(|r| (r.name.as_str(), r.depth, r.expanded)).collect();
        assert_eq!(got, vec![("P", 0, true), ("a", 1, true), ("b", 2, false), ("c", 1, false)]);
        assert!(!rows[2].has_children);
        assert_eq!(rows[1].count, 2);
    }

    #[test]
    fn nested_roots_are_independent() {
        let its = items(&[r"C:\P\a.jpg", r"C:\P\Trips\1.jpg"]);
        let t = build_tree(&roots(&[r"C:\P", r"C:\P\Trips"]), &its);
        assert_eq!(t[0].count, 2);
        assert_eq!(t[1].count, 1);
        assert_eq!(t[1].depth, 0);
        assert_eq!(find(&t, Path::new(r"C:\P\Trips")).map(|n| n.count), Some(1));
    }

    #[test]
    fn find_nested() {
        let t = build_tree(&roots(&[r"C:\P"]), &items(&[r"C:\P\a\b\1.jpg"]));
        assert_eq!(find(&t, Path::new(r"C:\P\a\b")).map(|n| n.count), Some(1));
        assert!(find(&t, Path::new(r"C:\P\zzz")).is_none());
    }
}
