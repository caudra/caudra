//! The contract between project identity and what keys on it, such as which
//! memory collections a session sees. Only types and the resolver trait live
//! here; how a folder comes to be bound to a project lives with identity.

use std::fmt;
use std::path::Path;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use thiserror::Error;

use crate::id::{Id, IdKind, SpaceId};

const SEPARATOR: char = '/';
const PARENT: &str = "..";
const CURRENT: &str = ".";

/// A project across machines, issued by the hub, or by a machine while it is
/// not linked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Project {}

impl IdKind for Project {
    const PREFIX: &'static str = "prj";
    const BARE: bool = false;
}

pub type ProjectId = Id<Project>;

/// A folder inside a checkout, relative to its root: `/`-separated components
/// each followed by `/`, such as `services/billing/`. The root is empty.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Subpath(String);

#[derive(Debug, Error, PartialEq, Eq)]
pub enum SubpathError {
    #[error("subpath `{0}` must be relative to the checkout root")]
    Absolute(String),
    #[error("subpath `{0}` must not hold `.`, `..` or empty components")]
    Component(String),
    #[error("subpath `{0}` must separate components with `/`")]
    Backslash(String),
}

impl Subpath {
    pub fn root() -> Self {
        Self::default()
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn is_root(&self) -> bool {
        self.0.is_empty()
    }

    /// Whether `self` is `other` or a folder below it, component by component.
    pub fn is_within(&self, other: &Subpath) -> bool {
        self.0.starts_with(&other.0)
    }
}

impl FromStr for Subpath {
    type Err = SubpathError;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        if raw.starts_with(SEPARATOR) || Path::new(raw).has_root() {
            return Err(SubpathError::Absolute(raw.to_owned()));
        }
        if raw.contains('\\') {
            return Err(SubpathError::Backslash(raw.to_owned()));
        }
        let trimmed = raw.strip_suffix(SEPARATOR).unwrap_or(raw);
        if trimmed.is_empty() {
            return Ok(Self::root());
        }
        let mut normalized = String::with_capacity(trimmed.len() + 1);
        for component in trimmed.split(SEPARATOR) {
            if component.is_empty() || component == CURRENT || component == PARENT {
                return Err(SubpathError::Component(raw.to_owned()));
            }
            normalized.push_str(component);
            normalized.push(SEPARATOR);
        }
        Ok(Self(normalized))
    }
}

impl fmt::Display for Subpath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl Serialize for Subpath {
    fn serialize<S: Serializer>(&self, ser: S) -> Result<S::Ok, S::Error> {
        ser.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for Subpath {
    fn deserialize<D: Deserializer<'de>>(de: D) -> Result<Self, D::Error> {
        String::deserialize(de)?
            .parse()
            .map_err(serde::de::Error::custom)
    }
}

/// The project a working directory belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectMatch {
    pub project: ProjectId,
    /// Where the working directory sits inside the checkout.
    pub subpath: Subpath,
    /// Whether an operator bound the folder to the project, rather than
    /// evidence alone.
    pub confirmed: bool,
}

/// A project, or a folder inside it, that something such as a memory
/// collection is for. A target without a subpath covers the whole project.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Target {
    pub project: ProjectId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subpath: Option<Subpath>,
}

impl Target {
    /// Whether a session at `at` falls under this target. Project ids compare
    /// through `resolver`, so a target naming a merged id still matches.
    pub fn covers(&self, at: &ProjectMatch, resolver: &dyn ProjectResolver) -> bool {
        resolver.same_project(&self.project, &at.project)
            && self
                .subpath
                .as_ref()
                .is_none_or(|subpath| at.subpath.is_within(subpath))
    }
}

/// Answers which project a folder belongs to. Callers resolve on every use
/// and never keep raw ids, since ids can merge into others.
pub trait ProjectResolver: Send + Sync {
    /// The project of `cwd`'s folder. One that is created for the folder
    /// belongs to `space`, whose session asks.
    fn project_for(&self, cwd: &Path, space: SpaceId) -> Option<ProjectMatch>;

    /// The project of the folder `local_id`, or its last one while the folder
    /// is absent. Decides nothing.
    fn project_of(&self, local_id: &str) -> Option<ProjectId>;

    /// Whether `a` and `b` name one project, following merged ids.
    fn same_project(&self, a: &ProjectId, b: &ProjectId) -> bool;
}

/// The resolver while nothing binds folders to projects: no folder belongs
/// to any project.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoProject;

impl ProjectResolver for NoProject {
    fn project_for(&self, _cwd: &Path, _space: SpaceId) -> Option<ProjectMatch> {
        None
    }

    fn project_of(&self, _local_id: &str) -> Option<ProjectId> {
        None
    }

    fn same_project(&self, a: &ProjectId, b: &ProjectId) -> bool {
        a == b
    }
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    struct Fixed(ProjectMatch);

    impl ProjectResolver for Fixed {
        fn project_for(&self, _cwd: &Path, _space: SpaceId) -> Option<ProjectMatch> {
            Some(self.0.clone())
        }

        fn project_of(&self, _local_id: &str) -> Option<ProjectId> {
            None
        }

        fn same_project(&self, a: &ProjectId, b: &ProjectId) -> bool {
            a == b
        }
    }

    #[test_case("", ""; "root")]
    #[test_case("services/billing", "services/billing/"; "adds_trailing_separator")]
    #[test_case("services/billing/", "services/billing/"; "keeps_trailing_separator")]
    fn subpaths_normalize(raw: &str, expected: &str) {
        assert_eq!(raw.parse::<Subpath>().unwrap().as_str(), expected);
    }

    #[test_case("/etc/"; "absolute")]
    #[test_case("/"; "lone_separator")]
    #[test_case("a/../b"; "parent")]
    #[test_case("./a"; "current")]
    #[test_case("a//b"; "empty_component")]
    #[test_case("a\\b"; "backslash")]
    fn bad_subpaths_are_refused(raw: &str) {
        assert!(raw.parse::<Subpath>().is_err());
    }

    #[test_case(None, "", true; "whole_project_covers_root")]
    #[test_case(Some("services/"), "services/billing/", true; "covers_below")]
    #[test_case(Some("services/billing/"), "services/", false; "not_above")]
    #[test_case(Some("serv/"), "services/", false; "component_boundary")]
    fn targets_cover_by_subpath(target: Option<&str>, at: &str, expected: bool) {
        let project = ProjectId::generate();
        let at = ProjectMatch {
            project,
            subpath: at.parse().unwrap(),
            confirmed: false,
        };
        let target = Target {
            project,
            subpath: target.map(|subpath| subpath.parse().unwrap()),
        };
        assert_eq!(target.covers(&at, &Fixed(at.clone())), expected);
    }

    #[test]
    fn a_target_round_trips_as_json() {
        let target = Target {
            project: ProjectId::generate(),
            subpath: Some("services/billing/".parse().unwrap()),
        };
        let json = serde_json::to_string(&target).unwrap();
        assert!(json.contains("\"project\":\"prj_"));
        assert_eq!(serde_json::from_str::<Target>(&json).unwrap(), target);
    }
}
