//! Browser profiles: each keeps its own cookies, storage and history in a user-data directory that
//! one Chromium holds at a time. A project without a named profile gets one of its own.

use std::path::PathBuf;

use crate::BrowserError;

/// Prefix of the profile each project gets when it has no named one.
pub const AUTO_PREFIX: &str = "project-";
const MAX_NAME: usize = 64;
pub const NAME_INVALID: &str = "a profile name has 1 to 64 lowercase letters, digits, - and _, and starts with a letter or digit";
pub const NAME_RESERVED: &str =
    "names that start with project- are kept for each project's own profile";

/// One profile and the directory Chromium keeps it in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Profile {
    pub name: String,
    pub dir: PathBuf,
}

/// The profile project `project` uses while it has no named one.
pub fn auto_name(project: &str) -> String {
    format!("{AUTO_PREFIX}{project}")
}

/// Refuses a name that is no safe directory name, or one kept for a project's own profile.
pub fn check_name(name: &str) -> Result<(), BrowserError> {
    let safe = name.len() <= MAX_NAME
        && name
            .chars()
            .next()
            .is_some_and(|first| first.is_ascii_lowercase() || first.is_ascii_digit())
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_');
    match (safe, name.starts_with(AUTO_PREFIX)) {
        (false, _) => Err(BrowserError::Refused(NAME_INVALID.to_owned())),
        (true, true) => Err(BrowserError::Refused(NAME_RESERVED.to_owned())),
        (true, false) => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::{BrowserError, NAME_INVALID, NAME_RESERVED, check_name};

    #[test_case("work", None ; "plain")]
    #[test_case("qa_2-eu", None ; "digits_and_separators")]
    #[test_case("", Some(NAME_INVALID) ; "empty")]
    #[test_case("Work", Some(NAME_INVALID) ; "upper_case")]
    #[test_case("-work", Some(NAME_INVALID) ; "leading_dash")]
    #[test_case("../work", Some(NAME_INVALID) ; "traversal")]
    #[test_case("a b", Some(NAME_INVALID) ; "space")]
    #[test_case(&"a".repeat(65), Some(NAME_INVALID) ; "too_long")]
    #[test_case("project-p1", Some(NAME_RESERVED) ; "auto_name")]
    fn profile_names_are_safe_directory_names(name: &str, refusal: Option<&str>) {
        assert_eq!(
            check_name(name),
            refusal.map_or(Ok(()), |why| Err(BrowserError::Refused(why.to_owned())))
        );
    }
}
