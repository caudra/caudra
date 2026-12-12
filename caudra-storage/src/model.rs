//! The selected model and the short list of recent ones. Both are global state
//! rows.

use serde::{Deserialize, Serialize};
use tracing::warn;

use crate::sessions::StoredMode;
use crate::state::{self, SCOPE_GLOBAL, StateKey};
use crate::{StateClass, StateDir, StorageError};

/// The model last chosen in each mode, so planning and building can run on
/// different ones. Keyed by mode because the two are chosen for different work:
/// carrying a build pick into plan mode means planning on whatever happened to
/// write code last. Global rather than per project, matching the thinking level.
pub(crate) const SELECTED_BY_MODE: StateKey = StateKey {
    name: "model.selected_by_mode",
    class: StateClass::Persistent,
};

/// The single model chosen before the setting became per mode. Read as the
/// fallback for a mode with no choice of its own, so upgrading keeps the model
/// already in use instead of silently resetting to a default.
pub(crate) const SELECTED: StateKey = StateKey {
    name: "model.selected",
    class: StateClass::Persistent,
};
pub(crate) const RECENT: StateKey = StateKey {
    name: "model.recent",
    class: StateClass::Persistent,
};
/// Models the user marked by hand, newest first. Never capped: unlike recents,
/// nothing adds to it behind the user's back.
pub(crate) const FAVORITES: StateKey = StateKey {
    name: "model.favorites",
    class: StateClass::Persistent,
};
/// The model each workload purpose is bound to, which the providers' model
/// registry owns.
pub const PURPOSES: StateKey = StateKey {
    name: "model.purposes",
    class: StateClass::Persistent,
};
/// The models the pstack roles seat, which the agent's `/settings` owns.
pub const PSTACK_ROLES: StateKey = StateKey {
    name: "pstack.roles",
    class: StateClass::Persistent,
};
const MAX_RECENTS: usize = 10;

#[derive(Debug, Default, Serialize, Deserialize)]
struct ModeModels {
    plan: Option<String>,
    build: Option<String>,
}

impl ModeModels {
    fn slot(&mut self, mode: StoredMode) -> &mut Option<String> {
        match mode {
            StoredMode::Plan => &mut self.plan,
            StoredMode::Build => &mut self.build,
        }
    }

    fn chosen(&self, mode: StoredMode) -> Option<&String> {
        match mode {
            StoredMode::Plan => self.plan.as_ref(),
            StoredMode::Build => self.build.as_ref(),
        }
    }

    /// The entry for `mode`, then the other mode's. The cross-mode fallback is
    /// what keeps a pair that never diverged behaving as one choice.
    fn resolve(&self, mode: StoredMode) -> Option<&String> {
        let other = match mode {
            StoredMode::Plan => StoredMode::Build,
            StoredMode::Build => StoredMode::Plan,
        };
        self.chosen(mode).or_else(|| self.chosen(other))
    }
}

/// Every stored model choice, read at once so a caller can answer
/// [`read_model`] from memory and keep it current as the user picks.
#[derive(Debug, Default)]
pub struct ModelChoices {
    by_mode: ModeModels,
    legacy: Option<String>,
}

impl ModelChoices {
    pub fn load(dir: &StateDir) -> Self {
        Self {
            by_mode: state::get(dir, SCOPE_GLOBAL, SELECTED_BY_MODE)
                .unwrap_or_else(|error| {
                    warn!(%error, "failed to read selected models");
                    None
                })
                .unwrap_or_default(),
            legacy: state::get(dir, SCOPE_GLOBAL, SELECTED).unwrap_or_else(|error| {
                warn!(%error, "failed to read selected model");
                None
            }),
        }
    }

    /// The model last chosen for `mode`, falling back to the other mode's
    /// choice and then to the pre-split setting.
    pub fn resolve(&self, mode: StoredMode) -> Option<String> {
        self.by_mode
            .resolve(mode)
            .or(self.legacy.as_ref())
            .filter(|spec| !spec.is_empty())
            .cloned()
    }

    /// What [`persist_model`] stores.
    pub fn choose(&mut self, mode: StoredMode, spec: &str) {
        *self.by_mode.slot(mode) = Some(spec.to_owned());
    }

    /// What [`persist_model_for_every_mode`] stores.
    pub fn choose_for_every_mode(&mut self, spec: &str) {
        self.by_mode = ModeModels {
            plan: Some(spec.to_owned()),
            build: Some(spec.to_owned()),
        };
    }
}

pub fn persist_model(dir: &StateDir, mode: StoredMode, spec: &str) {
    let stored = state::update(
        dir,
        SCOPE_GLOBAL,
        SELECTED_BY_MODE,
        |models: &mut ModeModels| {
            *models.slot(mode) = Some(spec.to_owned());
        },
    );
    if let Err(error) = stored {
        warn!(%error, %mode, "failed to persist selected model");
    }
}

/// For a provider that was just configured: its default model is the choice for
/// every mode, because nothing about the setup names one.
pub fn persist_model_for_every_mode(dir: &StateDir, spec: &str) {
    let stored = state::set(
        dir,
        SCOPE_GLOBAL,
        SELECTED_BY_MODE,
        &ModeModels {
            plan: Some(spec.to_owned()),
            build: Some(spec.to_owned()),
        },
    );
    if let Err(error) = stored {
        warn!(%error, "failed to persist selected model");
    }
}

/// The model last chosen for `mode`, falling back to the other mode's choice and
/// then to the pre-split setting.
pub fn read_model(dir: &StateDir, mode: StoredMode) -> Option<String> {
    ModelChoices::load(dir).resolve(mode)
}

pub fn push_recent(dir: &StateDir, spec: &str) -> Vec<String> {
    let mut recents = read_recents(dir);
    add_recent(&mut recents, spec);
    if let Err(error) = state::set(dir, SCOPE_GLOBAL, RECENT, &recents) {
        warn!(%error, "failed to persist recent models");
    }
    recents
}

/// Moves `spec` to the front of `recents` as [`push_recent`] stores it.
pub fn add_recent(recents: &mut Vec<String>, spec: &str) {
    recents.retain(|s| s != spec);
    recents.insert(0, spec.to_owned());
    recents.truncate(MAX_RECENTS);
}

pub fn read_recents(dir: &StateDir) -> Vec<String> {
    state::get::<Vec<String>>(dir, SCOPE_GLOBAL, RECENT)
        .unwrap_or_else(|error| {
            warn!(%error, "failed to read recent models");
            None
        })
        .unwrap_or_default()
}

/// Marks `spec` as a favorite, or unmarks it when it already is one, and
/// answers the list as stored. The error reaches the caller because the user
/// asked for this change and has to hear when it did not stick.
pub fn toggle_favorite(dir: &StateDir, spec: &str) -> Result<Vec<String>, StorageError> {
    mark_favorite(dir, spec, |marked| !marked)
}

/// Marks or unmarks `spec` whatever it was, so a client that missed
/// another's change still gets the state it asked for.
pub fn set_favorite(
    dir: &StateDir,
    spec: &str,
    favorite: bool,
) -> Result<Vec<String>, StorageError> {
    mark_favorite(dir, spec, |_| favorite)
}

/// Gives `spec` the mark `wanted` picks from the one it has, a new one
/// first, and answers the list as stored.
fn mark_favorite(
    dir: &StateDir,
    spec: &str,
    wanted: impl FnOnce(bool) -> bool,
) -> Result<Vec<String>, StorageError> {
    state::update(
        dir,
        SCOPE_GLOBAL,
        FAVORITES,
        |favorites: &mut Vec<String>| {
            let favorite = wanted(favorites.iter().any(|favorite| favorite == spec));
            mark_favorite_in(favorites, spec, favorite);
            favorites.clone()
        },
    )
}

/// Gives `spec` the mark `favorite` in `favorites` as [`set_favorite`]
/// stores it, a new one first.
pub fn mark_favorite_in(favorites: &mut Vec<String>, spec: &str, favorite: bool) {
    let position = favorites.iter().position(|marked| marked == spec);
    match (position, favorite) {
        (Some(index), false) => {
            favorites.remove(index);
        }
        (None, true) => favorites.insert(0, spec.to_owned()),
        (Some(_), true) | (None, false) => {}
    }
}

pub fn read_favorites(dir: &StateDir) -> Vec<String> {
    state::get::<Vec<String>>(dir, SCOPE_GLOBAL, FAVORITES)
        .unwrap_or_else(|error| {
            warn!(%error, "failed to read favorite models");
            None
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;

    const PLAN_MODEL: &str = "anthropic/claude-opus-5";
    const BUILD_MODEL: &str = "anthropic/claude-sonnet-5";
    const LEGACY_MODEL: &str = "openai/gpt-5.4-nano";
    const MODES_LEAKED: &str = "a model chosen in one mode must not reach the other";
    const CHOICE_LOST: &str = "a mode without a choice must inherit one rather than answer nothing";

    fn state_dir() -> (TempDir, StateDir) {
        let tmp = TempDir::new().unwrap();
        let dir = StateDir::from_path(tmp.path().to_path_buf());
        (tmp, dir)
    }

    #[test_case(StoredMode::Plan ; "plan")]
    #[test_case(StoredMode::Build ; "build")]
    fn round_trip(mode: StoredMode) {
        let (_tmp, dir) = state_dir();

        assert!(read_model(&dir, mode).is_none());

        persist_model(&dir, mode, PLAN_MODEL);
        assert_eq!(read_model(&dir, mode).as_deref(), Some(PLAN_MODEL));

        persist_model(&dir, mode, LEGACY_MODEL);
        assert_eq!(read_model(&dir, mode).as_deref(), Some(LEGACY_MODEL));
    }

    #[test]
    fn a_model_chosen_in_one_mode_does_not_reach_the_other() {
        let (_tmp, dir) = state_dir();

        persist_model(&dir, StoredMode::Plan, PLAN_MODEL);
        persist_model(&dir, StoredMode::Build, BUILD_MODEL);

        assert_eq!(
            read_model(&dir, StoredMode::Plan).as_deref(),
            Some(PLAN_MODEL),
            "{MODES_LEAKED}"
        );
        assert_eq!(
            read_model(&dir, StoredMode::Build).as_deref(),
            Some(BUILD_MODEL),
            "{MODES_LEAKED}"
        );
    }

    #[test_case(StoredMode::Plan, StoredMode::Build ; "plan_inherits_build")]
    #[test_case(StoredMode::Build, StoredMode::Plan ; "build_inherits_plan")]
    fn a_mode_with_no_choice_inherits_the_other_modes_model(
        chosen: StoredMode,
        unchosen: StoredMode,
    ) {
        let (_tmp, dir) = state_dir();

        persist_model(&dir, chosen, PLAN_MODEL);

        assert_eq!(
            read_model(&dir, unchosen).as_deref(),
            Some(PLAN_MODEL),
            "{CHOICE_LOST}"
        );
    }

    /// The pre-split row is what an upgrading install carries, so both modes
    /// have to open on it rather than resetting to a config default.
    #[test_case(StoredMode::Plan ; "plan")]
    #[test_case(StoredMode::Build ; "build")]
    fn a_mode_with_no_choice_inherits_the_pre_split_selection(mode: StoredMode) {
        let (_tmp, dir) = state_dir();
        state::set(&dir, SCOPE_GLOBAL, SELECTED, &LEGACY_MODEL).unwrap();

        assert_eq!(
            read_model(&dir, mode).as_deref(),
            Some(LEGACY_MODEL),
            "{CHOICE_LOST}"
        );
    }

    /// A choice of its own outranks the pre-split row, or the upgrade would pin
    /// every mode to whatever was selected before it.
    #[test]
    fn a_chosen_model_outranks_the_pre_split_selection() {
        let (_tmp, dir) = state_dir();
        state::set(&dir, SCOPE_GLOBAL, SELECTED, &LEGACY_MODEL).unwrap();

        persist_model(&dir, StoredMode::Plan, PLAN_MODEL);

        assert_eq!(
            read_model(&dir, StoredMode::Plan).as_deref(),
            Some(PLAN_MODEL)
        );
    }

    #[test]
    fn persisting_for_every_mode_answers_both() {
        let (_tmp, dir) = state_dir();
        persist_model(&dir, StoredMode::Plan, PLAN_MODEL);

        persist_model_for_every_mode(&dir, BUILD_MODEL);

        assert_eq!(
            read_model(&dir, StoredMode::Plan).as_deref(),
            Some(BUILD_MODEL),
            "{MODES_LEAKED}"
        );
        assert_eq!(
            read_model(&dir, StoredMode::Build).as_deref(),
            Some(BUILD_MODEL),
            "{MODES_LEAKED}"
        );
    }

    #[test]
    fn push_recent_dedupes_and_orders_most_recent_first() {
        let (_tmp, dir) = state_dir();

        push_recent(&dir, PLAN_MODEL);
        push_recent(&dir, LEGACY_MODEL);
        assert_eq!(read_recents(&dir), [LEGACY_MODEL, PLAN_MODEL]);

        push_recent(&dir, PLAN_MODEL);
        assert_eq!(read_recents(&dir), [PLAN_MODEL, LEGACY_MODEL]);
    }

    #[test]
    fn push_recent_caps_at_max() {
        let (_tmp, dir) = state_dir();

        for i in 0..(MAX_RECENTS + 3) {
            push_recent(&dir, &format!("p/model-{i}"));
        }
        let recents = read_recents(&dir);
        assert_eq!(recents.len(), MAX_RECENTS);
        assert_eq!(recents[0], format!("p/model-{}", MAX_RECENTS + 2));
    }

    #[test]
    fn push_recent_returns_final_list() {
        let (_tmp, dir) = state_dir();

        let recents = push_recent(&dir, "a/b");
        assert_eq!(recents, vec!["a/b".to_string()]);
        assert_eq!(recents, read_recents(&dir));
    }

    #[test]
    fn read_recents_handles_missing_state() {
        let (_tmp, dir) = state_dir();

        assert!(read_recents(&dir).is_empty());
    }

    #[test]
    fn toggle_favorite_adds_newest_first_and_removes_on_repeat() {
        let (_tmp, dir) = state_dir();

        toggle_favorite(&dir, PLAN_MODEL).unwrap();
        let favorites = toggle_favorite(&dir, BUILD_MODEL).unwrap();
        assert_eq!(favorites, [BUILD_MODEL, PLAN_MODEL]);
        assert_eq!(read_favorites(&dir), favorites);

        let favorites = toggle_favorite(&dir, PLAN_MODEL).unwrap();
        assert_eq!(favorites, [BUILD_MODEL]);
        assert_eq!(read_favorites(&dir), favorites);
    }

    #[test_case(true, &[BUILD_MODEL, PLAN_MODEL] ; "marking_a_favorite_keeps_its_place")]
    #[test_case(false, &[BUILD_MODEL] ; "unmarking_removes_it")]
    fn set_favorite_gives_the_mark_asked_for_whatever_it_was(favorite: bool, expected: &[&str]) {
        let (_tmp, dir) = state_dir();
        toggle_favorite(&dir, PLAN_MODEL).unwrap();
        toggle_favorite(&dir, BUILD_MODEL).unwrap();

        for _ in 0..2 {
            assert_eq!(set_favorite(&dir, PLAN_MODEL, favorite).unwrap(), expected);
        }
        assert_eq!(read_favorites(&dir), expected);
    }

    #[test]
    fn read_favorites_handles_missing_state() {
        let (_tmp, dir) = state_dir();

        assert!(read_favorites(&dir).is_empty());
    }
}
