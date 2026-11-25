//! Global memory collections: notes every project a rule maps to can see,
//! kept beside the projects' own under the persistent state root.
//!
//! A collection's directory and journal scope derive from its name, so the
//! name is one path segment that can never reach a project's directory.

use std::fmt;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use serde::Serialize;
use thiserror::Error;

pub const GLOBAL_DIR: &str = "global";
/// The collection a project sees when no rule maps it to another.
pub const DEFAULT_COLLECTION: &str = "default";
pub const MAX_COLLECTION_BYTES: usize = 64;
pub(crate) const SCOPE_SEPARATOR: char = '/';

#[derive(Debug, Error, PartialEq, Eq)]
pub enum CollectionError {
    #[error("collection name is empty")]
    Empty,
    #[error("collection name `{0}` is longer than {MAX_COLLECTION_BYTES} bytes")]
    TooLong(String),
    #[error("collection name `{0}` may hold only lowercase ASCII letters, digits and `-`")]
    Invalid(String),
}

/// One collection's name: lowercase ASCII letters, digits and `-`, so never
/// hidden, never `..`, and never more than one path segment.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
#[serde(transparent)]
pub struct Collection(String);

impl Collection {
    pub fn new(name: &str) -> Result<Self, CollectionError> {
        if name.is_empty() {
            return Err(CollectionError::Empty);
        }
        if name.len() > MAX_COLLECTION_BYTES {
            return Err(CollectionError::TooLong(name.to_owned()));
        }
        if !name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        {
            return Err(CollectionError::Invalid(name.to_owned()));
        }
        Ok(Self(name.to_owned()))
    }

    pub fn fallback() -> Self {
        Self(DEFAULT_COLLECTION.to_owned())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Where the collection lives relative to the persistent state root.
    pub fn subdir(&self) -> PathBuf {
        Path::new(GLOBAL_DIR).join(&self.0)
    }

    /// The memory journal's scope for the collection.
    pub fn scope(&self) -> String {
        format!("{GLOBAL_DIR}{SCOPE_SEPARATOR}{}", self.0)
    }

    /// The collection a journal scope names, or `None` for a project's.
    pub fn from_scope(scope: &str) -> Option<Self> {
        let name = scope
            .strip_prefix(GLOBAL_DIR)?
            .strip_prefix(SCOPE_SEPARATOR)?;
        Self::new(name).ok()
    }
}

impl FromStr for Collection {
    type Err = CollectionError;

    fn from_str(name: &str) -> Result<Self, Self::Err> {
        Self::new(name)
    }
}

impl fmt::Display for Collection {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

#[cfg(test)]
mod tests {
    use std::path::Component;

    use test_case::test_case;

    use super::*;

    #[test_case("default" ; "fallback")]
    #[test_case("work" ; "word")]
    #[test_case("client-a2" ; "dash_and_digit")]
    #[test_case("0" ; "single_digit")]
    fn valid_names_are_one_plain_segment(name: &str) {
        let collection = Collection::new(name).unwrap();

        let subdir = collection.subdir();
        let parts: Vec<Component<'_>> = subdir.components().collect();
        assert_eq!(
            parts,
            [
                Component::Normal(GLOBAL_DIR.as_ref()),
                Component::Normal(name.as_ref())
            ]
        );
        assert_eq!(
            Collection::from_scope(&collection.scope()),
            Some(collection)
        );
    }

    #[test_case("", CollectionError::Empty ; "empty")]
    #[test_case("..", CollectionError::Invalid("..".into()) ; "parent")]
    #[test_case(".work", CollectionError::Invalid(".work".into()) ; "hidden")]
    #[test_case("a/b", CollectionError::Invalid("a/b".into()) ; "two_segments")]
    #[test_case("a\\b", CollectionError::Invalid("a\\b".into()) ; "backslash")]
    #[test_case("Work", CollectionError::Invalid("Work".into()) ; "uppercase")]
    #[test_case("my work", CollectionError::Invalid("my work".into()) ; "space")]
    #[test_case("café", CollectionError::Invalid("café".into()) ; "non_ascii")]
    fn invalid_names_are_refused(name: &str, expected: CollectionError) {
        assert_eq!(Collection::new(name), Err(expected));
    }

    #[test]
    fn a_name_over_the_limit_is_refused() {
        let long = "a".repeat(MAX_COLLECTION_BYTES + 1);

        assert_eq!(
            Collection::new(&long),
            Err(CollectionError::TooLong(long.clone()))
        );
        assert!(Collection::new(&long[1..]).is_ok());
    }

    #[test_case("projects/abc" ; "project")]
    #[test_case("global" ; "bare_prefix")]
    #[test_case("global/" ; "empty_name")]
    #[test_case("global/a/b" ; "nested")]
    #[test_case("globalx/a" ; "longer_prefix")]
    fn only_a_collection_scope_names_a_collection(scope: &str) {
        assert_eq!(Collection::from_scope(scope), None);
    }
}
