//! Each project's folder of downloads, where every finished download also appears, hard-linked
//! as `<guid>.<extension>`. The server still names the file, and the extension tells Caudra's
//! viewers its type.

use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};

use caudra_storage::paths::ensure_private_dir;

const MAX_EXTENSION_CHARS: usize = 16;

/// Where download `guid`, which its page named `name`, appears in the folder of project `project`
/// below `root`. `None` when the project or guid is not one plain path component.
pub(crate) fn link_path(root: &Path, project: &str, guid: &str, name: &str) -> Option<PathBuf> {
    if !plain(project) || !plain(guid) {
        return None;
    }
    let extension = name
        .rsplit_once('.')
        .map(|(_, extension)| extension)
        .filter(|extension| {
            (1..=MAX_EXTENSION_CHARS).contains(&extension.len())
                && extension.bytes().all(|byte| byte.is_ascii_alphanumeric())
        });
    let file = match extension {
        Some(extension) => format!("{guid}.{}", extension.to_ascii_lowercase()),
        None => guid.to_owned(),
    };
    Some(root.join(project).join(file))
}

fn plain(component: &str) -> bool {
    let mut components = Path::new(component).components();
    matches!(components.next(), Some(Component::Normal(_))) && components.next().is_none()
}

/// Hard-links `file` at `link`, making the owner-only folders above it first. A link already
/// there stays.
pub(crate) fn link(file: &Path, link: &Path) -> io::Result<()> {
    let folder = link.parent().ok_or(io::ErrorKind::InvalidInput)?;
    ensure_private_dir(folder.parent().ok_or(io::ErrorKind::InvalidInput)?)?;
    ensure_private_dir(folder)?;
    match fs::hard_link(file, link) {
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        linked => linked,
    }
}

/// Removes `link`. Nothing there is nothing to do.
pub(crate) fn unlink(link: &Path) -> io::Result<()> {
    match fs::remove_file(link) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        removed => removed,
    }
}

/// Removes every link below `root` whose download is gone, such as one of an incognito context
/// that a crash left behind, so its file goes with it.
#[cfg(unix)]
pub(crate) fn prune(root: &Path) -> io::Result<()> {
    use std::os::unix::fs::MetadataExt;

    let projects = match fs::read_dir(root) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        projects => projects?,
    };
    for project in projects {
        let project = project?;
        if !project.file_type()?.is_dir() {
            continue;
        }
        for entry in fs::read_dir(project.path())? {
            let entry = entry?;
            let metadata = entry.metadata()?;
            if metadata.is_file() && metadata.nlink() == 1 {
                unlink(&entry.path())?;
            }
        }
    }
    Ok(())
}

#[cfg(not(unix))]
pub(crate) fn prune(_root: &Path) -> io::Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use std::fs;
    use std::path::Path;

    #[cfg(unix)]
    use tempfile::TempDir;
    use test_case::test_case;

    use super::link_path;
    #[cfg(unix)]
    use super::{link, prune};

    const PROJECT: &str = "app-1f2e";
    const GUID: &str = "5c1d";
    #[cfg(unix)]
    const BODY: &str = "downloaded";

    #[test_case("report.CSV", Some("5c1d.csv") ; "keeps_the_extension_lowercased")]
    #[test_case("archive.tar.gz", Some("5c1d.gz") ; "keeps_the_last_extension")]
    #[test_case("README", Some("5c1d") ; "no_extension")]
    #[test_case("odd.e x", Some("5c1d") ; "an_extension_with_a_space_is_dropped")]
    #[test_case("long.abcdefghijklmnopq", Some("5c1d") ; "an_overlong_extension_is_dropped")]
    fn a_link_is_named_by_the_guid_and_the_names_extension(name: &str, expected: Option<&str>) {
        let root = Path::new("/links");

        let path = link_path(root, PROJECT, GUID, name);

        assert_eq!(path, expected.map(|file| root.join(PROJECT).join(file)));
    }

    #[test_case("..", GUID ; "a_parent_project")]
    #[test_case("a/b", GUID ; "a_nested_project")]
    #[test_case(PROJECT, "../escape" ; "an_escaping_guid")]
    #[test_case("", GUID ; "an_empty_project")]
    fn a_project_or_guid_that_is_not_one_component_gets_no_link(project: &str, guid: &str) {
        assert_eq!(link_path(Path::new("/links"), project, guid, "a.txt"), None);
    }

    #[cfg(unix)]
    #[test]
    fn pruning_removes_only_links_whose_download_is_gone() {
        let state = TempDir::new().unwrap();
        let root = state.path().join("links");
        let [kept, gone] = ["kept", "gone"].map(|guid| state.path().join(guid));
        let links = [&kept, &gone].map(|file| {
            fs::write(file, BODY).unwrap();
            let path = link_path(
                &root,
                PROJECT,
                file.file_name().unwrap().to_str().unwrap(),
                "a.txt",
            )
            .unwrap();
            link(file, &path).unwrap();
            path
        });
        fs::remove_file(&gone).unwrap();

        prune(&root).unwrap();

        assert_eq!(fs::read_to_string(&links[0]).unwrap(), BODY);
        assert!(!links[1].exists());
    }
}
