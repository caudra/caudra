//! Root-relative path keys: forward slashes, no `.` or `..`, never empty.

use std::{
    fs,
    path::{Component, Path},
};

/// `path` relative to `root`, which is canonical. A path whose parent is spelled through a symlink
/// is resolved through its parent, so a deleted file still maps.
pub(crate) fn relative_to(root: &Path, path: &Path) -> Option<String> {
    if !path.is_absolute() {
        return normal(path);
    }
    if let Ok(relative) = path.strip_prefix(root) {
        return normal(relative);
    }
    let parent = fs::canonicalize(path.parent()?).ok()?;
    normal(parent.join(path.file_name()?).strip_prefix(root).ok()?)
}

/// `path` as a key, if it is relative and stays inside the root.
pub(crate) fn normal(path: &Path) -> Option<String> {
    let mut parts = Vec::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => parts.push(part.to_str()?),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    (!parts.is_empty()).then(|| parts.join("/"))
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use test_case::test_case;

    use super::{normal, relative_to};

    #[test_case("src/lib.rs", Some("src/lib.rs"); "plain")]
    #[test_case("./src//lib.rs", Some("src/lib.rs"); "dots_and_doubled_slashes")]
    #[test_case("../lib.rs", None; "parent")]
    #[test_case("src/../../lib.rs", None; "escapes_midway")]
    #[test_case("/etc/passwd", None; "absolute")]
    #[test_case(".", None; "empty")]
    fn keys_stay_inside_the_root(path: &str, expected: Option<&str>) {
        assert_eq!(normal(Path::new(path)).as_deref(), expected);
    }

    #[test]
    fn absolute_paths_outside_the_root_do_not_map() {
        let root = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let root = root.path().canonicalize().unwrap();
        assert_eq!(
            relative_to(&root, &root.join("src/lib.rs")).as_deref(),
            Some("src/lib.rs")
        );
        assert_eq!(relative_to(&root, &other.path().join("lib.rs")), None);
    }
}
