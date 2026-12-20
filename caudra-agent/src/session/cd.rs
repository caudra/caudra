use std::fs;
use std::path::{Path, PathBuf};

use caudra_storage::paths;

pub const CD_DESCRIPTION: &str = "Change working directory";
pub const CD_HINT: &str = "The new working directory; leave it out for home";
/// Why `/cd` refuses a path that names a file, followed by the path.
pub const CD_NOT_A_DIRECTORY: &str = "cd: not a directory";
const HOME_PREFIX: char = '~';

/// The directory `/cd args` moves to, symlinks resolved: home when `args` is empty or `~`,
/// a `~/` path under home, and a relative path under `base`. Blocks on the file system.
pub fn cd_target(args: &str, base: &Path) -> Result<PathBuf, String> {
    let home = || paths::home().unwrap_or_default();
    let path = if args.is_empty() {
        home()
    } else {
        match args.strip_prefix(HOME_PREFIX) {
            Some(rest) => home().join(rest.trim_start_matches('/')),
            None => base.join(args),
        }
    };
    match fs::canonicalize(&path) {
        Ok(resolved) if resolved.is_dir() => Ok(resolved),
        Ok(_) => Err(format!("{CD_NOT_A_DIRECTORY}: {}", path.display())),
        Err(error) => Err(format!("cd: {error}")),
    }
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    const NESTED: &str = "nested";
    const FILE: &str = "file.txt";

    fn home() -> PathBuf {
        fs::canonicalize(paths::home().unwrap()).unwrap()
    }

    #[test_case("" ; "empty")]
    #[test_case("~" ; "tilde")]
    fn bare_cd_goes_home(args: &str) {
        let base = tempfile::tempdir().unwrap();
        assert_eq!(cd_target(args, base.path()), Ok(home()));
    }

    #[test]
    fn a_tilde_path_resolves_under_home() {
        assert_eq!(cd_target("~/.", Path::new("/")), Ok(home()));
    }

    #[test_case(NESTED ; "relative")]
    #[test_case("./nested/../nested" ; "dotted")]
    fn a_relative_path_resolves_under_the_base(args: &str) {
        let base = tempfile::tempdir().unwrap();
        fs::create_dir(base.path().join(NESTED)).unwrap();
        assert_eq!(
            cd_target(args, base.path()),
            Ok(fs::canonicalize(base.path().join(NESTED)).unwrap())
        );
    }

    #[test]
    fn an_absolute_path_ignores_the_base() {
        let target = tempfile::tempdir().unwrap();
        let base = tempfile::tempdir().unwrap();
        assert_eq!(
            cd_target(target.path().to_str().unwrap(), base.path()),
            Ok(fs::canonicalize(target.path()).unwrap())
        );
    }

    #[test]
    fn a_file_is_refused_as_not_a_directory() {
        let base = tempfile::tempdir().unwrap();
        fs::write(base.path().join(FILE), "").unwrap();
        let refused = cd_target(FILE, base.path()).unwrap_err();
        assert!(refused.starts_with(CD_NOT_A_DIRECTORY), "{refused}");
    }

    #[test]
    fn a_missing_path_is_refused() {
        let base = tempfile::tempdir().unwrap();
        assert!(
            cd_target(NESTED, base.path())
                .unwrap_err()
                .starts_with("cd: ")
        );
    }
}
