//! The built-in browser's named profiles and which project uses which. A project with no row uses
//! a profile of its own, which needs no row either. The filter lists and extensions of a profile
//! are JSON arrays.

use std::collections::HashMap;
use std::path::PathBuf;

use rusqlite::{Error as SqliteError, ErrorCode, OptionalExtension, TransactionBehavior, params};
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::id::SpaceId;
use crate::scope::Scope;
use crate::sessions::{SessionDatabase, SessionError, from_i64, to_i64};
use crate::spaces::{self, ItemKind, SpaceError};

const SPACE_ACTOR: &str = "browser";
const CREATED_FIELD: &str = "browser_profiles.created_ms";
const FILTER_LISTS_FIELD: &str = "browser_profiles.filter_lists";
const EXTENSIONS_FIELD: &str = "browser_profiles.extensions";
const LIST: &str =
    "SELECT name, created_ms, filter_lists, extensions FROM browser_profiles ORDER BY name";
const CREATE: &str = "INSERT INTO browser_profiles (name, created_ms, filter_lists, extensions) \
     VALUES (?1, ?2, ?3, ?4) ON CONFLICT DO NOTHING";
const SET_FILTER_LISTS: &str = "UPDATE browser_profiles SET filter_lists = ?2 WHERE name = ?1";
const SET_EXTENSIONS: &str = "UPDATE browser_profiles SET extensions = ?2 WHERE name = ?1";
const DELETE: &str = "DELETE FROM browser_profiles WHERE name = ?1";
const ASSIGNMENTS: &str = "SELECT project_id, profile FROM browser_project_profiles";
const ASSIGNMENT: &str = "SELECT profile FROM browser_project_profiles WHERE project_id = ?1";
const ASSIGN: &str = "INSERT INTO browser_project_profiles (project_id, profile) VALUES (?1, ?2) \
     ON CONFLICT DO UPDATE SET profile = excluded.profile";
const UNASSIGN: &str = "DELETE FROM browser_project_profiles WHERE project_id = ?1";

pub(crate) const TABLES: &str = r#"
CREATE TABLE browser_profiles (
    name         TEXT PRIMARY KEY NOT NULL,
    created_ms   INTEGER NOT NULL,
    filter_lists TEXT NOT NULL DEFAULT '[]' CHECK(json_valid(filter_lists)),
    extensions   TEXT NOT NULL DEFAULT '[]' CHECK(json_valid(extensions))
) STRICT, WITHOUT ROWID;
CREATE TABLE browser_project_profiles (
    project_id TEXT PRIMARY KEY NOT NULL,
    profile    TEXT NOT NULL REFERENCES browser_profiles(name)
) STRICT, WITHOUT ROWID;
CREATE INDEX browser_project_profiles_profile ON browser_project_profiles(profile);
"#;

/// What removing a named profile did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProfileRemoval {
    Removed,
    /// No profile by that name.
    Missing,
    /// A project uses it, so it stays.
    InUse,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowserProfile {
    pub name: String,
    /// Unix milliseconds.
    pub created_ms: u64,
    /// The lists it filters with, in the order they apply.
    pub filter_lists: Vec<String>,
    /// The directories of the unpacked extensions it loads.
    pub extensions: Vec<PathBuf>,
}

impl SessionDatabase {
    /// The named profiles, by name.
    pub fn browser_profiles(&self) -> Result<Vec<BrowserProfile>, SessionError> {
        let mut statement = self.connection().prepare_cached(LIST)?;
        let mut rows = statement.query([])?;
        let mut profiles = Vec::new();
        while let Some(row) = rows.next()? {
            let (filter_lists, extensions): (String, String) = (row.get(2)?, row.get(3)?);
            profiles.push(BrowserProfile {
                name: row.get(0)?,
                created_ms: from_i64(row.get(1)?, CREATED_FIELD)?,
                filter_lists: from_json(&filter_lists, FILTER_LISTS_FIELD)?,
                extensions: from_json(&extensions, EXTENSIONS_FIELD)?,
            });
        }
        Ok(profiles)
    }

    /// Adds profile `name` to `space`, filtering with `filter_lists` and loading `extensions`;
    /// `false` when one by that name exists.
    pub fn create_browser_profile(
        &self,
        name: &str,
        created_ms: u64,
        filter_lists: &[String],
        extensions: &[PathBuf],
        space: SpaceId,
    ) -> Result<bool, SpaceError> {
        let transaction = Scope::open(self.connection(), TransactionBehavior::Immediate)?;
        let created = transaction.prepare_cached(CREATE)?.execute(params![
            name,
            to_i64(created_ms, CREATED_FIELD)?,
            to_json(filter_lists, FILTER_LISTS_FIELD)?,
            to_json(extensions, EXTENSIONS_FIELD)?
        ])?;
        if created > 0 {
            let kind = ItemKind::BrowserProfile;
            spaces::place(&transaction, kind, name, space, SPACE_ACTOR)?;
        }
        transaction.commit()?;
        Ok(created > 0)
    }

    /// Makes profile `name` filter with `filter_lists`; `false` when there is no such profile.
    pub fn set_browser_profile_filter_lists(
        &self,
        name: &str,
        filter_lists: &[String],
    ) -> Result<bool, SessionError> {
        let updated = self
            .connection()
            .prepare_cached(SET_FILTER_LISTS)?
            .execute(params![name, to_json(filter_lists, FILTER_LISTS_FIELD)?])?;
        Ok(updated > 0)
    }

    /// Makes profile `name` load the unpacked extensions in `extensions`; `false` when there is
    /// no such profile.
    pub fn set_browser_profile_extensions(
        &self,
        name: &str,
        extensions: &[PathBuf],
    ) -> Result<bool, SessionError> {
        let updated = self
            .connection()
            .prepare_cached(SET_EXTENSIONS)?
            .execute(params![name, to_json(extensions, EXTENSIONS_FIELD)?])?;
        Ok(updated > 0)
    }

    /// Removes profile `name`, with its home and shares, unless a project uses it.
    pub fn delete_browser_profile(&self, name: &str) -> Result<ProfileRemoval, SessionError> {
        let transaction = Scope::open(self.connection(), TransactionBehavior::Immediate)?;
        let removal = match transaction.prepare_cached(DELETE)?.execute(params![name]) {
            Ok(0) => ProfileRemoval::Missing,
            Ok(_) => {
                spaces::forget(&transaction, ItemKind::BrowserProfile, name, SPACE_ACTOR)?;
                ProfileRemoval::Removed
            }
            Err(error) if is_constraint(&error) => ProfileRemoval::InUse,
            Err(error) => return Err(error.into()),
        };
        transaction.commit()?;
        Ok(removal)
    }

    /// The named profile of each project that has one.
    pub fn browser_project_profiles(&self) -> Result<HashMap<String, String>, SessionError> {
        let mut statement = self.connection().prepare_cached(ASSIGNMENTS)?;
        let mut rows = statement.query([])?;
        let mut assigned = HashMap::new();
        while let Some(row) = rows.next()? {
            assigned.insert(row.get(0)?, row.get(1)?);
        }
        Ok(assigned)
    }

    /// Project `project`'s named profile, `None` while it uses its own.
    pub fn browser_project_profile(&self, project: &str) -> Result<Option<String>, SessionError> {
        Ok(self
            .connection()
            .prepare_cached(ASSIGNMENT)?
            .query_row(params![project], |row| row.get(0))
            .optional()?)
    }

    /// Makes project `project` use named profile `profile`, or its own with `None`; `false` when
    /// `profile` does not exist.
    pub fn assign_browser_profile(
        &self,
        project: &str,
        profile: Option<&str>,
    ) -> Result<bool, SessionError> {
        let assigned = match profile {
            Some(profile) => self
                .connection()
                .prepare_cached(ASSIGN)?
                .execute(params![project, profile]),
            None => self
                .connection()
                .prepare_cached(UNASSIGN)?
                .execute(params![project]),
        };
        match assigned {
            Ok(_) => Ok(true),
            Err(error) if is_constraint(&error) => Ok(false),
            Err(error) => Err(error.into()),
        }
    }
}

fn to_json(value: &(impl Serialize + ?Sized), field: &'static str) -> Result<String, SessionError> {
    serde_json::to_string(value).map_err(|error| SessionError::CorruptDatabaseValue {
        field,
        reason: error.to_string(),
    })
}

fn from_json<T: DeserializeOwned>(json: &str, field: &'static str) -> Result<T, SessionError> {
    serde_json::from_str(json).map_err(|error| SessionError::CorruptDatabaseValue {
        field,
        reason: error.to_string(),
    })
}

/// A foreign key the statement broke: the only constraint these tables leave to SQLite.
fn is_constraint(error: &SqliteError) -> bool {
    error.sqlite_error_code() == Some(ErrorCode::ConstraintViolation)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use tempfile::TempDir;
    use test_case::test_case;

    use super::{BrowserProfile, ProfileRemoval};
    use crate::StateDir;
    use crate::sessions::SessionDatabase;
    use crate::spaces::{Access, GENERAL, ItemKind};

    const WORK: &str = "work";
    const QA: &str = "qa";
    const PROJECT: &str = "p1";
    const OTHER_PROJECT: &str = "p2";
    const CREATED: u64 = 1_795_188_198_000;
    const LISTED: &str = "profiles must list by name with when they were made";
    const TAKEN: &str = "a profile name must be taken once";
    const ASSIGNED: &str = "a project must use the profile it was given last";
    const IN_USE: &str = "a profile a project uses must not be deleted";
    const EASYLIST: &str = "easylist";
    const LIST_URL: &str = "https://lists.example/ads.txt";
    const EXTENSION: &str = "/home/user/extensions/ublock";
    const UNKNOWN: &str = "a project must not be given a profile that does not exist";
    const ACTOR: &str = "test";

    fn database() -> (TempDir, SessionDatabase) {
        let state = TempDir::new().unwrap();
        let database =
            SessionDatabase::open(&StateDir::from_path(state.path().to_owned())).unwrap();
        (state, database)
    }

    #[test]
    fn profiles_list_by_name_and_a_name_is_taken_once() {
        let (_state, database) = database();

        assert!(
            database
                .create_browser_profile(WORK, CREATED, &[], &[], GENERAL)
                .unwrap()
        );
        assert!(
            database
                .create_browser_profile(QA, CREATED, &[], &[], GENERAL)
                .unwrap()
        );
        assert!(
            !database
                .create_browser_profile(WORK, CREATED, &[], &[], GENERAL)
                .unwrap(),
            "{TAKEN}"
        );

        assert_eq!(
            database.browser_profiles().unwrap(),
            [QA, WORK].map(|name| BrowserProfile {
                name: name.to_owned(),
                created_ms: CREATED,
                filter_lists: Vec::new(),
                extensions: Vec::new(),
            }),
            "{LISTED}"
        );
    }

    #[test]
    fn a_profile_keeps_the_filter_lists_it_was_made_with_until_they_change() {
        let (_state, database) = database();
        let made_with = [EASYLIST.to_owned()];
        let changed = [LIST_URL.to_owned(), EASYLIST.to_owned()];
        database
            .create_browser_profile(WORK, CREATED, &made_with, &[], GENERAL)
            .unwrap();
        let lists = |database: &SessionDatabase| {
            database.browser_profiles().unwrap()[0].filter_lists.clone()
        };

        assert_eq!(lists(&database), made_with);
        assert!(
            database
                .set_browser_profile_filter_lists(WORK, &changed)
                .unwrap()
        );
        assert_eq!(lists(&database), changed);
        assert!(
            !database
                .set_browser_profile_filter_lists(QA, &changed)
                .unwrap()
        );
    }

    #[test]
    fn a_profile_keeps_the_extensions_it_was_made_with_until_they_change() {
        let (_state, database) = database();
        let made_with = [PathBuf::from(EXTENSION)];
        database
            .create_browser_profile(WORK, CREATED, &[], &made_with, GENERAL)
            .unwrap();
        let extensions =
            |database: &SessionDatabase| database.browser_profiles().unwrap()[0].extensions.clone();

        assert_eq!(extensions(&database), made_with);
        assert!(database.set_browser_profile_extensions(WORK, &[]).unwrap());
        assert_eq!(extensions(&database), Vec::<PathBuf>::new());
        assert!(
            !database
                .set_browser_profile_extensions(QA, &made_with)
                .unwrap()
        );
    }

    #[test_case(Some(QA), Some(QA) ; "reassigned")]
    #[test_case(None, None ; "back_to_its_own")]
    fn a_project_uses_the_profile_it_was_given_last(then: Option<&str>, expected: Option<&str>) {
        let (_state, database) = database();
        database
            .create_browser_profile(WORK, CREATED, &[], &[], GENERAL)
            .unwrap();
        database
            .create_browser_profile(QA, CREATED, &[], &[], GENERAL)
            .unwrap();
        database
            .assign_browser_profile(PROJECT, Some(WORK))
            .unwrap();
        database
            .assign_browser_profile(OTHER_PROJECT, Some(WORK))
            .unwrap();

        database.assign_browser_profile(PROJECT, then).unwrap();

        assert_eq!(
            database
                .browser_project_profile(PROJECT)
                .unwrap()
                .as_deref(),
            expected,
            "{ASSIGNED}"
        );
        assert_eq!(
            database
                .browser_project_profiles()
                .unwrap()
                .get(PROJECT)
                .map(String::as_str),
            expected,
            "{ASSIGNED}"
        );
        assert_eq!(
            database
                .browser_project_profiles()
                .unwrap()
                .get(OTHER_PROJECT)
                .map(String::as_str),
            Some(WORK),
            "{ASSIGNED}"
        );
    }

    #[test]
    fn a_profile_in_use_stays_and_an_unknown_one_is_never_used() {
        let (_state, database) = database();
        database
            .create_browser_profile(WORK, CREATED, &[], &[], GENERAL)
            .unwrap();
        database
            .assign_browser_profile(PROJECT, Some(WORK))
            .unwrap();

        assert_eq!(
            database.delete_browser_profile(WORK).unwrap(),
            ProfileRemoval::InUse,
            "{IN_USE}"
        );
        assert!(
            !database
                .assign_browser_profile(OTHER_PROJECT, Some(QA))
                .unwrap(),
            "{UNKNOWN}"
        );
        assert!(database.assign_browser_profile(PROJECT, None).unwrap());
        assert_eq!(
            database.delete_browser_profile(WORK).unwrap(),
            ProfileRemoval::Removed
        );
        assert_eq!(
            database.delete_browser_profile(WORK).unwrap(),
            ProfileRemoval::Missing
        );
        assert_eq!(
            database
                .browser_project_profiles()
                .unwrap()
                .get(OTHER_PROJECT),
            None,
            "{UNKNOWN}"
        );
    }

    #[test]
    fn profile_recreation_drops_shares() {
        let (_state, database) = database();
        let spaces = database.spaces();
        let [home, shared] = ["Release", "Client"].map(|name| spaces.made(name));
        let make = || database.create_browser_profile(WORK, CREATED, &[], &[], GENERAL);
        let kind = ItemKind::BrowserProfile;
        make().unwrap();
        spaces.set_home(kind, WORK, home, ACTOR).unwrap();
        spaces
            .share(kind, WORK, shared, Some(Access::Use), ACTOR)
            .unwrap();
        let access = || {
            let tree = spaces.tree().unwrap();
            [home, shared].map(|space| tree.access(space, kind, WORK))
        };
        assert_eq!(access(), [Some(Access::Home), Some(Access::Use)]);

        database.delete_browser_profile(WORK).unwrap();
        make().unwrap();

        assert_eq!(access(), [None, None]);
    }
}
