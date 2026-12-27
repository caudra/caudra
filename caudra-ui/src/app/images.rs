//! The Images page of `/model`. The model picked there is a global state row
//! the image tool reads on every call, so a pick needs no session restart.

use caudra_config::images::ImageSpec;
use caudra_config::providers::ProvidersConfig;
use caudra_providers::images::{BackendStatus, DiscoveredImages, backend_status, discover};
use caudra_storage::StateDir;
use flume::Receiver;
use tracing::warn;

use super::App;
use super::prefs::Prefs;
use crate::components::Action;

const PICKED_PREFIX: &str = "Image model: ";
const PICKED_DEFAULT: &str = "Image model: default";
const NO_CREDENTIAL: &str = ", which has no credential yet: ";

/// The model picked on the Images page, `None` when none is or the row no
/// longer parses.
pub(super) fn picked_image_model(prefs: &Prefs) -> Option<ImageSpec> {
    prefs
        .image_model()?
        .parse()
        .inspect_err(|error| warn!(%error, "ignoring the picked image model"))
        .ok()
}

/// Asks the signed-in backends for the image models they list.
pub(super) fn discover_images(storage: StateDir) -> Receiver<DiscoveredImages> {
    let (listed, listing) = flume::bounded(1);
    smol::unblock(move || {
        let discovered = smol::block_on(discover(&storage, &ProvidersConfig::load()));
        let _ = listed.send(discovered);
    })
    .detach();
    listing
}

/// What the footer says after a pick: the model, and what to do when its
/// backend cannot run it yet.
fn picked_message(
    spec: Option<&ImageSpec>,
    status: impl FnOnce(&ImageSpec) -> BackendStatus,
) -> String {
    let Some(spec) = spec else {
        return PICKED_DEFAULT.to_owned();
    };
    match status(spec) {
        BackendStatus::Ready => format!("{PICKED_PREFIX}{spec}"),
        BackendStatus::SignedOut(hint) => format!("{PICKED_PREFIX}{spec}{NO_CREDENTIAL}{hint}"),
        BackendStatus::Unknown(error) => format!("{PICKED_PREFIX}{spec}: {error}"),
    }
}

impl App {
    pub(super) fn open_image_model_picker(&mut self) -> Vec<Action> {
        self.model_picker.open_images(
            &self.state.model,
            &self.model_policy,
            self.active_decision_endpoint(),
        );
        vec![]
    }

    pub(super) fn select_image_model(&mut self, spec: Option<ImageSpec>) {
        self.prefs
            .select_image_model(spec.as_ref().map(ImageSpec::to_string));
        let message = picked_message(spec.as_ref(), |spec| {
            backend_status(&self.storage, spec, &ProvidersConfig::load())
        });
        self.flash(message);
        self.model_picker.set_image_pick(spec);
    }
}

#[cfg(test)]
mod tests {
    use caudra_storage::images::persist_selected_image_model;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;

    const SPEC: &str = "bfl/flux-2-pro";
    const HINT: &str = "set BFL_API_KEY";
    const UNKNOWN: &str = "`bfl` is not an image backend";

    #[test_case(BackendStatus::Ready, format!("{PICKED_PREFIX}{SPEC}"); "ready")]
    #[test_case(BackendStatus::SignedOut(HINT.into()), format!("{PICKED_PREFIX}{SPEC}{NO_CREDENTIAL}{HINT}"); "signed_out")]
    #[test_case(BackendStatus::Unknown(UNKNOWN.into()), format!("{PICKED_PREFIX}{SPEC}: {UNKNOWN}"); "unknown")]
    fn a_pick_says_whether_its_backend_can_run_it(status: BackendStatus, expected: String) {
        let spec: ImageSpec = SPEC.parse().unwrap();
        assert_eq!(picked_message(Some(&spec), |_| status), expected);
    }

    #[test]
    fn the_default_needs_no_backend() {
        assert_eq!(
            picked_message(None, |_| unreachable!(
                "the default has no backend to check"
            )),
            PICKED_DEFAULT
        );
    }

    #[test_case(Some(SPEC), Some(SPEC); "picked")]
    #[test_case(Some("no-separator"), None; "unparseable")]
    #[test_case(None, None; "none")]
    fn the_picked_row_reads_back_as_a_spec(stored: Option<&str>, expected: Option<&str>) {
        let tmp = TempDir::new().unwrap();
        let dir = StateDir::from_path(tmp.path().to_path_buf());
        persist_selected_image_model(&dir, stored).unwrap();
        assert_eq!(
            picked_image_model(&Prefs::shared(&dir))
                .map(|spec| spec.to_string())
                .as_deref(),
            expected
        );
    }
}
