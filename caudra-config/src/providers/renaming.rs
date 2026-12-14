//! A custom provider's slug renamed in `providers.toml` and the global
//! `caudra.toml`: its table and every place either file names it.

use std::path::Path;

use toml_edit::{DocumentMut, Item, Key, Table, Value};

use super::{API_KEY_FIELD, EndpointTable, MIN_PROVIDER_ORDER, ProvidersFile, ProvidersFileError};
use crate::api_key::ApiKeySetting;
use crate::global_file::{GlobalDocument, GlobalFileError};
use crate::model_glob;
use crate::toml_document::set_value;

const SPEC_SEPARATOR: char = '/';
const PROVIDER_TABLE: &str = "provider";
const DEFAULT_MODEL_KEY: &str = "default_model";
/// The lists of model globs, which a rename never rewrites.
const MODEL_FILTER_KEYS: [&str; 2] = ["allowed_models", "excluded_models"];
const STEERING_MODELS: [&str; 3] = ["agent", "steering", "models"];

/// What a rename changed in the global `caudra.toml`, and the model filters
/// it left as written that name the old slug.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct GlobalConfigRenamed {
    pub changed: bool,
    /// `(key, pattern)` of each `[provider]` filter entry that matches the
    /// old slug and not the new one.
    pub model_filters: Vec<(String, String)>,
    /// Each `[agent.steering.models]` key naming the old slug that stays,
    /// since the same model under the new slug has one already.
    pub steering_kept: Vec<String>,
}

impl ProvidersFile {
    /// Moves `[from]`, its accounts and switching with it, to `[to]` where it
    /// stands, its own `default_model` from `from/<model>` to `to/<model>`,
    /// and `from` in the provider order to `to`. `key_env` is written as the
    /// provider's `api_key = "{env:<key_env>}"` when it has none, for a key
    /// read from the variable its old slug fell back to. The order follows even without a
    /// `[from]`, as for a provider the managing hub defines. False when
    /// nothing in the file names `from`, as after the same rename.
    pub fn rename_provider(
        &mut self,
        from: &str,
        to: &str,
        key_env: Option<&str>,
    ) -> Result<bool, ProvidersFileError> {
        let ordered = self.provider_order().iter().any(|slug| slug == from);
        if ordered {
            let mut order: Vec<String> = Vec::new();
            for slug in self.provider_order() {
                let slug = if slug == from { to } else { slug.as_str() };
                if !order.iter().any(|listed| listed == slug) {
                    order.push(slug.to_owned());
                }
            }
            if order.len() < MIN_PROVIDER_ORDER {
                order.clear();
            }
            self.set_provider_order(&order)?;
        }
        let Some(mut def) = self.config.providers.remove(from) else {
            return Ok(ordered);
        };
        let respec = |model: &str| {
            model
                .strip_prefix(&prefix(from))
                .map(|model| format!("{}{model}", prefix(to)))
        };
        let table = self.document.as_table_mut();
        if let Some((key, mut item)) = table.remove_entry(from) {
            if let Some(provider) = item.as_table_like_mut() {
                if let Some(env) = key_env
                    && def.api_key.is_none()
                {
                    let key = ApiKeySetting::env(env);
                    set_value(provider, API_KEY_FIELD, Value::from(key.as_written()));
                    def.api_key = Some(key);
                }
                if let Some(model) = provider
                    .get(DEFAULT_MODEL_KEY)
                    .and_then(Item::as_str)
                    .and_then(respec)
                {
                    set_value(provider, DEFAULT_MODEL_KEY, Value::from(model));
                }
            }
            table.insert_formatted(&renamed_key(&key, to), item);
        }
        if let Some(model) = def.default_model.as_deref().and_then(respec) {
            def.default_model = Some(model);
        }
        self.config.providers.insert(to.to_owned(), def);
        Ok(true)
    }

    /// Moves the endpoint table `[<T::TABLE>.<from>]` to `to` where it
    /// stands, comments and all. False when the file has no such endpoint,
    /// as after the same rename. An inline table is written anew.
    pub fn rename_endpoint<T: EndpointTable>(
        &mut self,
        from: &str,
        to: &str,
    ) -> Result<bool, ProvidersFileError> {
        let Some(def) = T::entries(&self.config).get(from).cloned() else {
            return Ok(false);
        };
        let moved = self
            .document
            .get_mut(T::TABLE)
            .and_then(Item::as_table_mut)
            .and_then(|table| {
                let (key, item) = table.remove_entry(from)?;
                table.insert_formatted(&renamed_key(&key, to), item);
                Some(())
            });
        if moved.is_none() {
            self.remove_endpoint::<T>(from);
            return self.upsert_endpoint(to, &def).map(|()| true);
        }
        let entries = T::entries_mut(&mut self.config);
        entries.remove(from);
        entries.insert(to.to_owned(), def);
        Ok(true)
    }
}

/// Moves the global `caudra.toml`'s `[provider] default_model` and its
/// `[agent.steering.models]` keys from `from/<model>` to `to/<model>`,
/// committing only when one changed.
pub fn rename_provider_in_global_config(
    path: &Path,
    from: &str,
    to: &str,
) -> Result<GlobalConfigRenamed, GlobalFileError> {
    let file = GlobalDocument::load(path)?;
    let mut document = file.document.clone();
    let mut renamed = GlobalConfigRenamed {
        changed: false,
        model_filters: model_filters(&document, from, to),
        steering_kept: Vec::new(),
    };
    let (old, new) = (prefix(from), prefix(to));
    if let Some(provider) = document
        .get_mut(PROVIDER_TABLE)
        .and_then(Item::as_table_like_mut)
        && let Some(model) = provider.get(DEFAULT_MODEL_KEY).and_then(Item::as_str)
        && let Some(rest) = model.strip_prefix(&old)
    {
        let model = format!("{new}{rest}");
        set_value(provider, DEFAULT_MODEL_KEY, Value::from(model));
        renamed.changed = true;
    }
    if let Some(models) = table_at(&mut document, &STEERING_MODELS) {
        let named: Vec<String> = models
            .iter()
            .map(|(key, _)| key.to_owned())
            .filter(|key| key.starts_with(&old))
            .collect();
        for key in named {
            let target = format!("{new}{}", &key[old.len()..]);
            if models.contains_key(&target) {
                renamed.steering_kept.push(key);
                continue;
            }
            if let Some((key, item)) = models.remove_entry(&key) {
                models.insert_formatted(&renamed_key(&key, &target), item);
                renamed.changed = true;
            }
        }
    }
    if renamed.changed {
        file.commit(&document)?;
    }
    Ok(renamed)
}

fn prefix(slug: &str) -> String {
    format!("{slug}{SPEC_SEPARATOR}")
}

fn renamed_key(key: &Key, to: &str) -> Key {
    Key::new(to).with_leaf_decor(key.leaf_decor().clone())
}

fn table_at<'a>(document: &'a mut DocumentMut, path: &[&str]) -> Option<&'a mut Table> {
    let mut table = document.as_table_mut();
    for name in path {
        table = table.get_mut(name)?.as_table_mut()?;
    }
    Some(table)
}

/// Each `[provider]` model filter entry whose provider part matches `from`
/// and not `to`.
fn model_filters(document: &DocumentMut, from: &str, to: &str) -> Vec<(String, String)> {
    let Some(provider) = document.get(PROVIDER_TABLE).and_then(Item::as_table_like) else {
        return Vec::new();
    };
    MODEL_FILTER_KEYS
        .into_iter()
        .filter_map(|key| Some((key, provider.get(key)?.as_array()?)))
        .flat_map(|(key, patterns)| {
            patterns
                .iter()
                .filter_map(Value::as_str)
                .filter(|pattern| {
                    let provider = pattern
                        .split_once(SPEC_SEPARATOR)
                        .map_or(*pattern, |(provider, _)| provider);
                    model_glob(provider).is_ok_and(|glob| {
                        let glob = glob.compile_matcher();
                        glob.is_match(from) && !glob.is_match(to)
                    })
                })
                .map(move |pattern| (key.to_owned(), pattern.to_owned()))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::fs;

    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;
    use crate::config_file::{CONFIG_FILE, CONFIG_VERSION};
    use crate::decisions::DecisionEndpointDef;
    use crate::embeddings::EmbeddingEndpointDef;

    const FROM: &str = "ninfer-4090";
    const TO: &str = "ninfer";
    const OTHER: &str = "openai";
    const KEY_ENV: &str = "NINFER_4090_API_KEY";
    const PROVIDERS: &str = r#"# my providers
version = 6

[openai]
base_url = "https://openai.example/v1"

# the 4090 box
[ninfer-4090]
base_url = "http://4090.lan/v1" # lan only
protocol = "openai"
default_model = "ninfer-4090/qwen3" # pinned

# fast pace
[ninfer-4090.switching]
strategy = "paced"

# home key
[[ninfer-4090.accounts]]
name = "home"

[[ninfer-4090.accounts]]
name = "work"

# last provider
[zai]
base_url = "https://zai.example/v1"

# order note
[switching]
providers = ["ninfer-4090", "openai"]
"#;
    const GLOBAL: &str = r#"# defaults
[provider]
default_model = "ninfer-4090/qwen3" # mine
allowed_models = ["ninfer-4090/*", "openai/*"]
excluded_models = ["*/*-preview"]

[agent.steering.models."ninfer-4090/qwen3"]
enabled = false

[agent.steering.models."openai/gpt-5"]
enabled = false
"#;
    const COMMENTS: [&str; 7] = [
        "# my providers",
        "# the 4090 box",
        "# lan only",
        "# fast pace",
        "# home key",
        "# last provider",
        "# order note",
    ];

    fn renamed(key_env: Option<&str>) -> ProvidersFile {
        let mut file = ProvidersFile::parse(PROVIDERS).unwrap();
        assert!(file.rename_provider(FROM, TO, key_env).unwrap());
        file
    }

    #[test]
    fn the_table_moves_in_place_with_its_comments_accounts_and_order() {
        let file = renamed(None);
        let rendered = file.render();

        for comment in COMMENTS {
            assert!(rendered.contains(comment), "{comment} lost:\n{rendered}");
        }
        assert!(!rendered.contains(FROM), "{rendered}");
        let reparsed = ProvidersFile::parse(&rendered).unwrap();
        let def = reparsed.get(TO).unwrap();
        let accounts: Vec<&str> = def
            .accounts
            .iter()
            .map(|account| account.name.as_str())
            .collect();
        assert_eq!(accounts, ["home", "work"]);
        assert!(def.switching.is_some());
        assert_eq!(def.default_model.as_deref(), Some("ninfer/qwen3"));
        assert!(rendered.contains("# pinned"), "{rendered}");
        assert_eq!(reparsed.provider_order(), [TO, OTHER]);
        assert!(reparsed.get(FROM).is_none());
        let (zai, renamed) = (
            rendered.find("[zai]").unwrap(),
            rendered.find("[ninfer]").unwrap(),
        );
        assert!(
            renamed < zai,
            "the table must stay where it stood:\n{rendered}"
        );
    }

    #[test]
    fn a_key_read_by_the_old_slug_is_written_down() {
        let file = renamed(Some(KEY_ENV));

        let reparsed = ProvidersFile::parse(&file.render()).unwrap();

        assert_eq!(
            reparsed
                .get(TO)
                .unwrap()
                .api_key
                .as_ref()
                .and_then(ApiKeySetting::env_name),
            Some(KEY_ENV)
        );
    }

    #[test]
    fn a_second_rename_changes_nothing() {
        let mut file = renamed(None);
        let settled = file.render();

        assert!(!file.rename_provider(FROM, TO, None).unwrap());
        assert_eq!(file.render(), settled);
    }

    #[test_case(&[FROM, OTHER], &[TO, OTHER] ; "listed_once")]
    #[test_case(&[FROM, OTHER, TO], &[TO, OTHER] ; "listed_under_both")]
    #[test_case(&[FROM, TO], &[] ; "nothing_else_listed")]
    fn the_order_follows_a_provider_the_file_has_no_table_for(listed: &[&str], followed: &[&str]) {
        let order: Vec<String> = listed.iter().map(|slug| (*slug).to_owned()).collect();
        let mut file = ProvidersFile::parse("version = 6\n").unwrap();
        file.set_provider_order(&order).unwrap();

        assert!(file.rename_provider(FROM, TO, None).unwrap());

        let reparsed = ProvidersFile::parse(&file.render()).unwrap();
        assert_eq!(reparsed.provider_order(), followed);
        assert!(reparsed.get(TO).is_none());
        assert!(!file.rename_provider(FROM, TO, None).unwrap());
    }

    #[test]
    fn the_global_config_follows_and_names_the_filters_it_keeps() {
        let directory = TempDir::new().unwrap();
        let path = directory.path().join(CONFIG_FILE);
        fs::write(&path, format!("version = {CONFIG_VERSION}\n{GLOBAL}")).unwrap();

        let renamed = rename_provider_in_global_config(&path, FROM, TO).unwrap();
        let written = fs::read_to_string(&path).unwrap();

        assert!(renamed.changed);
        assert_eq!(
            renamed.model_filters,
            [("allowed_models".to_owned(), format!("{FROM}/*"))]
        );
        assert!(
            written.contains("default_model = \"ninfer/qwen3\" # mine"),
            "{written}"
        );
        assert!(
            written.contains("[agent.steering.models.\"ninfer/qwen3\"]"),
            "{written}"
        );
        assert!(
            written.contains("[agent.steering.models.\"openai/gpt-5\"]"),
            "{written}"
        );
        assert!(
            written.contains(&format!("\"{FROM}/*\"")),
            "filters stay as written"
        );
        assert!(written.contains("# defaults"), "{written}");
    }

    #[test_case("ninfer-4090/*", true ; "the_old_slug")]
    #[test_case("ninfer-*/*", true ; "a_glob_matching_only_the_old_slug")]
    #[test_case("ninfer-4090*", true ; "a_pattern_without_a_model_part")]
    #[test_case("ninfer*/*", false ; "a_glob_matching_both")]
    #[test_case("*/*-preview", false ; "any_provider")]
    #[test_case("old-ninfer-4090/*", false ; "a_slug_holding_the_old_one")]
    #[test_case("openai/*", false ; "another_provider")]
    fn a_filter_is_named_when_it_matches_the_old_slug_and_not_the_new(pattern: &str, named: bool) {
        let document: DocumentMut = format!("[provider]\nexcluded_models = [\"{pattern}\"]\n")
            .parse()
            .unwrap();

        let filters = model_filters(&document, FROM, TO);

        assert_eq!(
            filters,
            named
                .then(|| ("excluded_models".to_owned(), pattern.to_owned()))
                .into_iter()
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn a_steering_key_the_new_slug_has_already_stays_and_is_named() {
        let directory = TempDir::new().unwrap();
        let path = directory.path().join(CONFIG_FILE);
        fs::write(
            &path,
            format!(
                "version = {CONFIG_VERSION}\n{GLOBAL}\n[agent.steering.models.\"{TO}/qwen3\"]\nenabled = true\n"
            ),
        )
        .unwrap();

        let renamed = rename_provider_in_global_config(&path, FROM, TO).unwrap();
        let written = fs::read_to_string(&path).unwrap();

        assert_eq!(renamed.steering_kept, [format!("{FROM}/qwen3")]);
        assert!(
            written.contains(&format!("[agent.steering.models.\"{FROM}/qwen3\"]")),
            "{written}"
        );
    }

    #[test]
    fn an_endpoint_table_moves_in_place_with_its_comments() {
        const ENDPOINTS: &str = r#"version = 6

# local box
[decisions.ninfer-4090]
protocol = "openai" # mine
base_url = "http://127.0.0.1:8080/v1"

# hosted
[decisions.typesafe]
protocol = "typesafe"
base_url = "https://typesafe.example/v1"
"#;
        let mut file = ProvidersFile::parse(ENDPOINTS).unwrap();

        assert!(
            file.rename_endpoint::<DecisionEndpointDef>(FROM, TO)
                .unwrap()
        );
        let rendered = file.render();

        for comment in ["# local box", "# mine", "# hosted"] {
            assert!(rendered.contains(comment), "{comment} lost:\n{rendered}");
        }
        assert!(!rendered.contains(FROM), "{rendered}");
        let (renamed, other) = (
            rendered.find(&format!("[decisions.{TO}]")).unwrap(),
            rendered.find("[decisions.typesafe]").unwrap(),
        );
        assert!(
            renamed < other,
            "the table must stay where it stood:\n{rendered}"
        );
        let reparsed = ProvidersFile::parse(&rendered).unwrap();
        let tables = reparsed.endpoints::<DecisionEndpointDef>();
        assert_eq!(tables.keys().collect::<Vec<_>>(), [TO, "typesafe"]);
        assert_eq!(file.endpoints::<DecisionEndpointDef>(), tables);
        assert!(
            !file
                .rename_endpoint::<DecisionEndpointDef>(FROM, TO)
                .unwrap()
        );
    }

    #[test]
    fn an_inline_endpoint_table_is_written_anew() {
        let mut file = ProvidersFile::parse(&format!(
            "version = 6\nembeddings = {{ {FROM} = {{ protocol = \"openai\", base_url = \"http://127.0.0.1:8080/v1\", model = \"embedder\" }} }}\n"
        ))
        .unwrap();

        assert!(
            file.rename_endpoint::<EmbeddingEndpointDef>(FROM, TO)
                .unwrap()
        );

        let reparsed = ProvidersFile::parse(&file.render()).unwrap();
        let tables = reparsed.endpoints::<EmbeddingEndpointDef>();
        assert_eq!(tables.keys().collect::<Vec<_>>(), [TO]);
        assert_eq!(tables[TO].model, "embedder");
    }

    #[test]
    fn a_global_config_naming_nothing_is_left_alone() {
        let directory = TempDir::new().unwrap();
        let path = directory.path().join(CONFIG_FILE);

        let renamed = rename_provider_in_global_config(&path, FROM, TO).unwrap();

        assert_eq!(renamed, GlobalConfigRenamed::default());
        assert!(!path.exists());
    }
}
