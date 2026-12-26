//! Where temporary work goes, and who is allowed to write there.
//!
//! This is decided at startup: `TMPDIR` is pointed at a per-project directory
//! under Caudra's scratch root, and both the environment block and the
//! pre-allow rule read back from there. The agents of a space other than
//! General get a directory of that space under the same root instead, which
//! the file tools of all the others may not enter.

use std::env;
use std::io;
use std::path::PathBuf;
use std::sync::OnceLock;

use caudra_storage::id::SpaceId;
use caudra_storage::paths::{canonicalize_clean, ensure_private_dir, scratch_root};
use caudra_storage::spaces::GENERAL;

/// The three names Workcell's shell forwards from this process into every
/// command it runs. Windows reads the last two, Unix the first.
pub const TEMP_DIR_VARS: [&str; 3] = ["TMPDIR", "TMP", "TEMP"];

pub(crate) const PREVIEWS_DIRECTORY: &str = "previews";

static SETTLED: OnceLock<PathBuf> = OnceLock::new();

/// Records `dir` as the private scratch directory startup made, which only the first call sets.
pub fn settle(dir: PathBuf) {
    let _ = SETTLED.set(dir);
}

/// The private scratch directory of `space`, `None` when there is none, so nothing private is
/// written to a temp directory that may be shared.
pub fn private_dir(space: SpaceId) -> Option<PathBuf> {
    if space == GENERAL {
        return SETTLED.get().cloned();
    }
    local_dir(space)
}

/// The directory on this machine that the temporary work of `space` goes to.
/// General's is the temp directory set at startup, which stays put when the
/// session moves to another project.
pub fn local_dir(space: SpaceId) -> Option<PathBuf> {
    let root = scratch_root().ok()?;
    if space == GENERAL {
        return Some(env::temp_dir());
    }
    ensure_private_dir(&root.join(space.to_string())).ok()
}

/// Holds the pages that the terminal links to. Where agents are held to their
/// space or a limit, their file tools may not enter it, so none can swap a page
/// before the user's browser opens it.
pub fn previews() -> io::Result<PathBuf> {
    ensure_private_dir(&scratch_root()?.join(PREVIEWS_DIRECTORY))
}

/// The root that file-write and read tools are pre-allowed inside.
///
/// Wider than [`local_dir`] by exactly one level: the project the session is
/// bound to can change while the directory chosen at startup cannot follow it,
/// and a grant narrowed to one project's share would start prompting for a
/// path the model was already handed. That level is Caudra's own namespace,
/// never the shared temp root holding it.
pub fn permission_root() -> Option<String> {
    let root = scratch_root().ok()?;
    Some(canonicalize_clean(&root).display().to_string())
}

/// The scratch part of the environment block, which names the directory the
/// model is told to put temporary work in. Empty when there is none.
pub fn environment_section(space: SpaceId) -> String {
    local_dir(space).map_or_else(String::new, |path| {
        crate::prompt::SCRATCH_LOCAL_PROMPT
            .replace(crate::prompt::SCRATCH_DIR_SLOT, &path.to_string_lossy())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const TMPDIR_CLAIM: &str = "is where `TMPDIR` points";
    const LOCAL_CLAIM: &str = "the block must say temporary files already land there";

    #[test]
    fn names_the_temp_directory_and_allows_the_scratch_root() {
        assert_eq!(local_dir(GENERAL), Some(env::temp_dir()));
        assert_eq!(
            permission_root(),
            Some(
                canonicalize_clean(&scratch_root().unwrap())
                    .display()
                    .to_string()
            )
        );
        let section = environment_section(GENERAL);
        assert!(section.contains(TMPDIR_CLAIM), "{LOCAL_CLAIM}");
        assert!(section.contains(&*env::temp_dir().to_string_lossy()));
    }

    #[test]
    fn every_space_has_a_directory_of_its_own() {
        let [ours, theirs] = [SpaceId::generate(), SpaceId::generate()];

        let dir = local_dir(ours).unwrap();

        assert!(dir.is_dir());
        assert_eq!(dir.parent(), Some(scratch_root().unwrap().as_path()));
        assert_eq!(private_dir(ours), Some(dir.clone()));
        assert_ne!(local_dir(theirs), Some(dir.clone()));
        assert!(!env::temp_dir().starts_with(&dir));
        assert!(environment_section(ours).contains(&*dir.to_string_lossy()));
    }
}
