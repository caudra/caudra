mod bundled;
mod convert;
mod current;
mod refresh;

#[cfg(test)]
use caudra_models::{ModelEntry, Payload, Snapshot, validate};

#[cfg(test)]
pub(crate) use current::install;
pub use current::{Current, current, initialize_bundled};
pub use refresh::{RefreshError, RefreshOutcome, refresh, start_refresh};

#[cfg(test)]
pub(crate) fn edit_model(slug: &str, id: &str, edit: impl FnOnce(&mut ModelEntry)) {
    edit_payload(|payload| {
        let provider = payload
            .providers
            .iter_mut()
            .find(|provider| provider.slug == slug)
            .unwrap();
        let entry = provider
            .models
            .iter_mut()
            .find(|entry| entry.prefixes.iter().any(|prefix| prefix == id))
            .unwrap();
        edit(entry);
    });
}

/// Installs the bundled snapshot after `edit`, which must leave it valid.
#[cfg(test)]
pub(crate) fn edit_payload(edit: impl FnOnce(&mut Payload)) {
    let mut snapshot = bundled::snapshot();
    edit(&mut snapshot.payload);
    let snapshot = Snapshot::stamp(snapshot.payload, None, snapshot.updated_at);
    validate(&snapshot).unwrap();
    install(snapshot);
}
