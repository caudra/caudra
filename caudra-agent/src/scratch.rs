//! Where temporary work goes, and who is allowed to write there.
//!
//! This is decided at startup: `TMPDIR` is pointed at a per-project directory
//! under Caudra's scratch root, and both the environment block and the
//! pre-allow rule read back from there.

use std::env;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

static SETTLED: OnceLock<PathBuf> = OnceLock::new();

/// Records `dir` as the private scratch directory startup made, which only the first call sets.
pub fn settle(dir: PathBuf) {
    let _ = SETTLED.set(dir);
}

/// The private scratch directory startup made, `None` when it made none, so nothing private is
/// written to a temp directory that may be shared.
pub fn private_dir() -> Option<&'static Path> {
    SETTLED.get().map(PathBuf::as_path)
}

/// The directory the model is told to put temporary work in, or `None` when
/// there is none to name.
pub fn advertised() -> Option<String> {
    local_dir().map(|dir| dir.to_string_lossy().into_owned())
}

/// The directory on this machine that temporary work goes to. It is the temp
/// directory set at startup, which stays put when the session moves to another
/// project.
pub fn local_dir() -> Option<PathBuf> {
    permission_root().map(|_| env::temp_dir())
}

/// The root that file-write and read tools are pre-allowed inside.
///
/// Wider than [`advertised`] by exactly one level: the project the session is
/// bound to can change while the directory chosen at startup cannot follow it,
/// and a grant narrowed to one project's share would start prompting for a
/// path the model was already handed. That level is Caudra's own namespace,
/// never the shared temp root holding it.
pub fn permission_root() -> Option<String> {
    caudra_storage::paths::scratch_root().ok().map(|root| {
        caudra_storage::paths::canonicalize_clean(&root)
            .display()
            .to_string()
    })
}

/// The scratch part of the environment block, empty when there is nothing to
/// name.
pub fn environment_section() -> String {
    advertised().map_or_else(String::new, |path| {
        crate::prompt::SCRATCH_LOCAL_PROMPT.replace(crate::prompt::SCRATCH_DIR_SLOT, &path)
    })
}

#[cfg(test)]
mod tests {
    use super::{advertised, environment_section, local_dir, permission_root};

    const TMPDIR_CLAIM: &str = "is where `TMPDIR` points";
    const LOCAL_DIR_IS_TEMP: &str = "the scratch directory is the temp directory";
    const LOCAL_CLAIM: &str = "the block must say temporary files already land there";

    #[test]
    fn names_the_temp_directory_and_allows_the_scratch_root() {
        assert_eq!(
            advertised(),
            Some(std::env::temp_dir().to_string_lossy().into_owned())
        );
        assert_eq!(
            local_dir(),
            Some(std::env::temp_dir()),
            "{LOCAL_DIR_IS_TEMP}"
        );
        assert_eq!(
            permission_root(),
            Some(
                caudra_storage::paths::canonicalize_clean(
                    &caudra_storage::paths::scratch_root().unwrap()
                )
                .display()
                .to_string()
            )
        );
        assert!(
            environment_section().contains(TMPDIR_CLAIM),
            "{LOCAL_CLAIM}"
        );
    }
}
