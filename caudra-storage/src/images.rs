//! The image model picked on the Images page of `/model`, a global state row.

use tracing::warn;

use crate::state::{self, SCOPE_GLOBAL, StateKey};
use crate::{StateClass, StateDir, StorageError};

const SELECTED: StateKey = StateKey {
    name: "images.selected",
    class: StateClass::Persistent,
};

/// The picked model as `<backend>/<model>`. An absent or unreadable row
/// leaves the choice to `[images] model`.
pub fn read_selected_image_model(dir: &StateDir) -> Option<String> {
    state::get::<String>(dir, SCOPE_GLOBAL, SELECTED)
        .unwrap_or_else(|error| {
            warn!(%error, "failed to read the selected image model");
            None
        })
        .filter(|spec| !spec.is_empty())
}

/// `None` hands the choice back to `[images] model`. The error reaches the
/// caller because the user asked for the switch and must learn when it failed.
pub fn persist_selected_image_model(
    dir: &StateDir,
    spec: Option<&str>,
) -> Result<(), StorageError> {
    match spec {
        Some(spec) => state::set(dir, SCOPE_GLOBAL, SELECTED, &spec),
        None => state::delete(dir, SCOPE_GLOBAL, SELECTED).map(drop),
    }
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;

    const SUNBURST: &str = "chatgpt/gpt-image-2.5-sunburst";
    const FLUX: &str = "bfl/flux-2-pro";

    #[test_case(&[Some(SUNBURST)], Some(SUNBURST); "set")]
    #[test_case(&[Some(SUNBURST), Some(FLUX)], Some(FLUX); "replace")]
    #[test_case(&[Some(SUNBURST), None], None; "cleared")]
    #[test_case(&[], None; "absent")]
    fn selected_image_model_round_trip(writes: &[Option<&str>], expected: Option<&str>) {
        let tmp = TempDir::new().unwrap();
        let dir = StateDir::from_path(tmp.path().to_path_buf());
        for spec in writes {
            persist_selected_image_model(&dir, *spec).unwrap();
        }
        assert_eq!(read_selected_image_model(&dir).as_deref(), expected);
    }
}
