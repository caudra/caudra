//! The named endpoint a class of endpoints uses, such as decision or
//! embedding endpoints, kept in one global state row per class.

use std::fs::File;

use tracing::warn;

use crate::auth::AUTH_FILE_MODE;
use crate::state::{self, SCOPE_GLOBAL, StateKey};
use crate::{StateClass, StateDir, StorageError, exclusive_state_lock};

const ENDPOINTS_LOCK: &str = "endpoints.lock";
/// Counts every save and deletion of a named endpoint's key, of any class.
const KEY_GENERATION: StateKey = StateKey {
    name: "endpoints.key_generation",
    class: StateClass::Persistent,
};

/// Holds every other process's edit of the named endpoints, their keys and
/// active rows off until the returned file drops, so an edit checks what it
/// read and writes in one step.
pub fn lock_endpoints(dir: &StateDir) -> Result<File, StorageError> {
    exclusive_state_lock(&dir.persistent_path().join(ENDPOINTS_LOCK), AUTH_FILE_MODE)
}

/// What moves each time a named endpoint's key is saved or deleted, so a
/// revision of the endpoints changes with a key it never reads.
pub fn key_generation(dir: &StateDir) -> u64 {
    state::get(dir, SCOPE_GLOBAL, KEY_GENERATION)
        .unwrap_or_else(|error| {
            warn!(%error, "failed to read the endpoint key generation");
            None
        })
        .unwrap_or_default()
}

pub fn advance_key_generation(dir: &StateDir) -> Result<(), StorageError> {
    state::update(dir, SCOPE_GLOBAL, KEY_GENERATION, |generation: &mut u64| {
        *generation = generation.wrapping_add(1);
    })
}

pub struct ActiveEndpoint {
    key: StateKey,
    /// What the class is, as a failed read logs it.
    class: &'static str,
}

impl ActiveEndpoint {
    pub(crate) const fn new(row: &'static str, class: &'static str) -> Self {
        Self {
            key: StateKey {
                name: row,
                class: StateClass::Persistent,
            },
            class,
        }
    }

    /// The active endpoint's name. An absent or unreadable row means none is.
    pub fn read(&self, dir: &StateDir) -> Option<String> {
        state::get::<String>(dir, SCOPE_GLOBAL, self.key)
            .unwrap_or_else(|error| {
                warn!(%error, class = self.class, "failed to read the active endpoint");
                None
            })
            .filter(|name| !name.is_empty())
    }

    /// `None` turns the class off. The error reaches the caller because the
    /// user asked for the switch and has to hear when it did not stick.
    pub fn persist(&self, dir: &StateDir, name: Option<&str>) -> Result<(), StorageError> {
        match name {
            Some(name) => state::set(dir, SCOPE_GLOBAL, self.key, &name),
            None => state::delete(dir, SCOPE_GLOBAL, self.key).map(drop),
        }
    }
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;

    const TYPESAFE: &str = "typesafe";
    const TUNNEL: &str = "tunnel";
    const FIRST: ActiveEndpoint = ActiveEndpoint::new("test.first", "first");
    const SECOND: ActiveEndpoint = ActiveEndpoint::new("test.second", "second");

    #[test_case(&[Some(TYPESAFE)], Some(TYPESAFE); "set")]
    #[test_case(&[Some(TYPESAFE), Some(TUNNEL)], Some(TUNNEL); "replace")]
    #[test_case(&[Some(TYPESAFE), None], None; "off")]
    #[test_case(&[None], None; "off_without_row")]
    #[test_case(&[], None; "absent")]
    fn active_endpoint_round_trip(writes: &[Option<&str>], expected: Option<&str>) {
        let tmp = TempDir::new().unwrap();
        let dir = StateDir::from_path(tmp.path().to_path_buf());
        for name in writes {
            FIRST.persist(&dir, *name).unwrap();
        }
        assert_eq!(FIRST.read(&dir).as_deref(), expected);
    }

    #[test]
    fn the_key_generation_moves_with_each_advance() {
        let tmp = TempDir::new().unwrap();
        let dir = StateDir::from_path(tmp.path().to_path_buf());
        let before = key_generation(&dir);
        advance_key_generation(&dir).unwrap();
        let after = key_generation(&dir);
        advance_key_generation(&dir).unwrap();
        assert_ne!(before, after);
        assert_ne!(after, key_generation(&dir));
    }

    #[test]
    fn classes_keep_rows_of_their_own() {
        let tmp = TempDir::new().unwrap();
        let dir = StateDir::from_path(tmp.path().to_path_buf());
        FIRST.persist(&dir, Some(TYPESAFE)).unwrap();
        SECOND.persist(&dir, Some(TUNNEL)).unwrap();
        FIRST.persist(&dir, None).unwrap();
        assert_eq!(FIRST.read(&dir), None);
        assert_eq!(SECOND.read(&dir).as_deref(), Some(TUNNEL));
    }
}
