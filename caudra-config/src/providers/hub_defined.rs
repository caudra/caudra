//! Providers that the hub managing this node defines and sends with the
//! credentials it lends. They live in this process only: [`ProvidersConfig::load`]
//! adds them under a slug `providers.toml` leaves free, and no edit of the
//! file ever writes one.
//!
//! [`ProvidersConfig::load`]: super::ProvidersConfig::load

use std::collections::BTreeMap;
use std::mem;
use std::sync::{PoisonError, RwLock};

use super::{ProviderDef, ProvidersConfig};

static HUB_DEFINED: RwLock<BTreeMap<String, ProviderDef>> = RwLock::new(BTreeMap::new());

/// Makes `providers`, by slug, the hub-defined providers, replacing and
/// returning those told before. An empty map drops them all.
pub fn replace_hub_defined(
    providers: BTreeMap<String, ProviderDef>,
) -> BTreeMap<String, ProviderDef> {
    mem::replace(
        &mut HUB_DEFINED.write().unwrap_or_else(PoisonError::into_inner),
        providers,
    )
}

/// The hub-defined providers by slug, those `providers.toml` shadows too.
pub fn hub_defined() -> BTreeMap<String, ProviderDef> {
    HUB_DEFINED
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}

/// Adds each hub-defined provider whose slug `config` leaves free, and
/// marks each other refused.
pub(super) fn merge_into(config: &mut ProvidersConfig) {
    for (slug, definition) in HUB_DEFINED
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
    {
        if config.providers.contains_key(slug) {
            config.hub_refused.insert(slug.clone());
        } else {
            config.providers.insert(slug.clone(), definition.clone());
            config.hub_defined.insert(slug.clone());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::Protocol;

    const SLUG: &str = "ninfer";
    const HUB_URL: &str = "https://ninfer.example.com/v1";
    const OWN_URL: &str = "http://localhost:9000/v1";

    fn defined(base_url: &str) -> ProviderDef {
        ProviderDef {
            protocol: Some(Protocol::Openai),
            base_url: Some(base_url.to_owned()),
            ..ProviderDef::default()
        }
    }

    #[test]
    fn a_hub_definition_fills_only_a_free_slug_and_goes_when_replaced() {
        replace_hub_defined(BTreeMap::from([(SLUG.to_owned(), defined(HUB_URL))]));
        let mut free = ProvidersConfig::default();
        let mut taken = ProvidersConfig::default();
        taken.upsert(SLUG.to_owned(), defined(OWN_URL));

        merge_into(&mut free);
        merge_into(&mut taken);

        assert_eq!(free.providers[SLUG].base_url.as_deref(), Some(HUB_URL));
        assert!(free.is_hub_defined(SLUG));
        assert_eq!(taken.providers[SLUG].base_url.as_deref(), Some(OWN_URL));
        assert!(!taken.is_hub_defined(SLUG));
        assert!(taken.refuses_hub_provider(SLUG));
        assert!(!free.refuses_hub_provider(SLUG));
        let dropped = replace_hub_defined(BTreeMap::new());
        let mut emptied = ProvidersConfig::default();
        merge_into(&mut emptied);
        assert!(dropped.contains_key(SLUG));
        assert!(emptied.get(SLUG).is_none());
    }
}
