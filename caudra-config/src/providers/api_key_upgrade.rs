//! Version 6 of `providers.toml`: `api_key` replaces `api_key_env`, which
//! becomes `api_key = "{env:NAME}"`, and the variable a section falls back to
//! applies without being written.

use toml_edit::{Item, Table, TableLike, Value};

use super::provider_accounts::ACCOUNTS_KEY;
use super::{API_KEY_FIELD, PROVIDERS_FILE, RESERVED_KEYS, custom_api_key_env};
use crate::api_key::ApiKeySetting;
use crate::decisions::{DECISIONS_TABLE, DecisionPreset, DecisionProtocol};
use crate::embeddings::{EMBEDDINGS_TABLE, EmbeddingPreset, EmbeddingProtocol};
use crate::images::IMAGES_TABLE;
use crate::interpolation::has_reference;
use crate::migration::{MigrationError, Upgrade};
use crate::named_endpoint::is_env_name;

pub(super) const API_KEY_WHY: &str =
    "`api_key` replaces `api_key_env`, and takes `{env:NAME}` to read a variable";
const API_KEY_ENV_KEY: &str = "api_key_env";
const PROTOCOL_KEY: &str = "protocol";
const BASE_URL_KEY: &str = "base_url";
const NAME_KEY: &str = "name";
/// The account that takes a provider's written key when it sets
/// `api_key_env` too, as the pool named that key.
const CONFIG_ACCOUNT: &str = "config";
/// The slugs version 5 served itself, which read neither `protocol` nor
/// `api_key_env`.
const VERSION_5_BUILTINS: [&str; 16] = [
    "anthropic",
    "openai",
    "google",
    "copilot",
    "copilot-enterprise",
    "ollama",
    "llama-cpp",
    "mistral",
    "zai",
    "deepseek",
    "openrouter",
    "synthetic",
    "tensorx",
    "opencode",
    "xai",
    "aperture",
];
const BUILTIN_WHY: &str = "a built-in provider never read `api_key_env`; set `api_key = \"{env:NAME}\"` to read a variable";
const FALLBACK_WHY: &str =
    "Caudra reads this variable when no key is saved or written, so it needs no line";
const INVALID_WHY: &str = "it names no environment variable, so it never held a key";
const SHADOWED_WHY: &str = "`api_key` is set too, and it takes the place of this variable";
const BOTH_WHY: &str = "the written key moves to an account named `config`, as Caudra already called it, so `api_key` can read the variable";
const KEYLESS_WHY: &str = "`\"\"` keeps it keyless now that it would read a variable by default";
const CONFIG_ACCOUNT_REFUSED: &str = "a provider that sets both `api_key` and `api_key_env` gets an account named `config` for the written key, but it already has one: rename that account, or remove `api_key_env` or `api_key`, and start Caudra again";

/// Rewrites each provider, account and endpoint that sets `api_key_env`,
/// and writes `api_key = ""` where a fallback would start sending a key
/// to what ran keyless.
pub(super) fn upgrade_from_5(upgrade: &mut Upgrade<'_>) -> Result<(), MigrationError> {
    let slugs: Vec<String> = upgrade
        .document()
        .iter()
        .filter(|(key, item)| item.is_table_like() && !RESERVED_KEYS.contains(key))
        .map(|(slug, _)| slug.to_owned())
        .collect();
    for slug in &slugs {
        upgrade_provider(upgrade, slug)?;
        upgrade_accounts(upgrade, slug)?;
    }
    for section in [DECISIONS_TABLE, EMBEDDINGS_TABLE, IMAGES_TABLE] {
        let names: Vec<String> = upgrade
            .document()
            .get(section)
            .and_then(Item::as_table_like)
            .map(|endpoints| {
                endpoints
                    .iter()
                    .filter(|(_, item)| item.is_table_like())
                    .map(|(name, _)| name.to_owned())
                    .collect()
            })
            .unwrap_or_default();
        for name in &names {
            upgrade_endpoint(upgrade, section, name)?;
        }
    }
    Ok(())
}

fn upgrade_provider(upgrade: &mut Upgrade<'_>, slug: &str) -> Result<(), MigrationError> {
    let path = [slug];
    let Some(provider) = upgrade.document().get(slug).and_then(Item::as_table_like) else {
        return Ok(());
    };
    let custom = provider.contains_key(PROTOCOL_KEY) && !VERSION_5_BUILTINS.contains(&slug);
    let written = string(provider, API_KEY_FIELD);
    let keyed = provider.contains_key(API_KEY_FIELD);
    let Some(variable) = string(provider, API_KEY_ENV_KEY) else {
        if custom && !keyed {
            upgrade
                .because(KEYLESS_WHY)
                .insert_key(&path, API_KEY_FIELD, &Value::from(""));
        }
        return Ok(());
    };
    if !custom {
        upgrade
            .because(BUILTIN_WHY)
            .retire_key(&path, API_KEY_ENV_KEY);
    } else if !is_env_name(&variable) {
        upgrade
            .because(INVALID_WHY)
            .retire_key(&path, API_KEY_ENV_KEY);
    } else if let Some(written) = written {
        if account_names(provider)
            .iter()
            .any(|name| name == CONFIG_ACCOUNT)
        {
            return Err(MigrationError::Refused {
                file: PROVIDERS_FILE,
                reason: CONFIG_ACCOUNT_REFUSED,
            });
        }
        let mut account = Table::new();
        account.insert(NAME_KEY, toml_edit::value(CONFIG_ACCOUNT));
        account.insert(API_KEY_FIELD, toml_edit::value(written));
        upgrade
            .because(BOTH_WHY)
            .append_table(&path, ACCOUNTS_KEY, &account, NAME_KEY);
        upgrade.retire_key(&path, API_KEY_FIELD);
        upgrade
            .because(API_KEY_WHY)
            .replace_key(&path, API_KEY_ENV_KEY, API_KEY_FIELD, |_| {
                Some(Value::from(env_reference(&variable)))
            })?;
    } else if variable == custom_api_key_env(slug) {
        upgrade
            .because(FALLBACK_WHY)
            .retire_key(&path, API_KEY_ENV_KEY);
    } else {
        upgrade
            .because(API_KEY_WHY)
            .replace_key(&path, API_KEY_ENV_KEY, API_KEY_FIELD, |_| {
                Some(Value::from(env_reference(&variable)))
            })?;
    }
    Ok(())
}

fn upgrade_accounts(upgrade: &mut Upgrade<'_>, slug: &str) -> Result<(), MigrationError> {
    let path = [slug, ACCOUNTS_KEY];
    upgrade
        .because(SHADOWED_WHY)
        .retire_key_where(&path, API_KEY_ENV_KEY, |account| {
            account.contains_key(API_KEY_FIELD)
        });
    upgrade
        .because(INVALID_WHY)
        .retire_key_where(&path, API_KEY_ENV_KEY, |account| {
            string(account, API_KEY_ENV_KEY).is_some_and(|variable| !is_env_name(&variable))
        });
    upgrade
        .because(API_KEY_WHY)
        .replace_key(&path, API_KEY_ENV_KEY, API_KEY_FIELD, |account| {
            string(account, API_KEY_ENV_KEY)
                .filter(|variable| is_env_name(variable))
                .map(|variable| Value::from(env_reference(&variable)))
        })
}

fn upgrade_endpoint(
    upgrade: &mut Upgrade<'_>,
    section: &str,
    name: &str,
) -> Result<(), MigrationError> {
    let path = [section, name];
    let Some(endpoint) = upgrade
        .document()
        .get(section)
        .and_then(|endpoints| endpoints.get(name))
        .and_then(Item::as_table_like)
    else {
        return Ok(());
    };
    let fallback = fallback_env(section, endpoint);
    let keyed = endpoint.contains_key(API_KEY_FIELD);
    let Some(variable) = string(endpoint, API_KEY_ENV_KEY) else {
        if (fallback.is_some() || address_unknown(section, endpoint)) && !keyed {
            upgrade
                .because(KEYLESS_WHY)
                .insert_key(&path, API_KEY_FIELD, &Value::from(""));
        }
        return Ok(());
    };
    if keyed {
        upgrade
            .because(SHADOWED_WHY)
            .retire_key(&path, API_KEY_ENV_KEY);
    } else if !is_env_name(&variable) {
        upgrade
            .because(INVALID_WHY)
            .retire_key(&path, API_KEY_ENV_KEY);
    } else if fallback == Some(variable.as_str()) {
        upgrade
            .because(FALLBACK_WHY)
            .retire_key(&path, API_KEY_ENV_KEY);
    } else {
        upgrade
            .because(API_KEY_WHY)
            .replace_key(&path, API_KEY_ENV_KEY, API_KEY_FIELD, |_| {
                Some(Value::from(env_reference(&variable)))
            })?;
    }
    Ok(())
}

/// The variable the endpoint at `endpoint` falls back to from version 6
/// on: that of the preset whose server it reaches as written.
fn fallback_env(section: &str, endpoint: &dyn TableLike) -> Option<&'static str> {
    let protocol = string(endpoint, PROTOCOL_KEY)?;
    let base_url = string(endpoint, BASE_URL_KEY)?;
    match section {
        DECISIONS_TABLE => {
            let protocol = DecisionProtocol::ALL
                .into_iter()
                .find(|known| known.as_str() == protocol)?;
            DecisionPreset::serving(&protocol, &base_url)?.fallback_env
        }
        EMBEDDINGS_TABLE => {
            let protocol = EmbeddingProtocol::ALL
                .into_iter()
                .find(|known| known.as_str() == protocol)?;
            EmbeddingPreset::serving(protocol, &base_url)?.fallback_env
        }
        _ => None,
    }
}

/// Whether the endpoint at `endpoint` takes its address from a reference,
/// so the upgrade cannot tell whether it reaches a preset's server.
fn address_unknown(section: &str, endpoint: &dyn TableLike) -> bool {
    [DECISIONS_TABLE, EMBEDDINGS_TABLE].contains(&section)
        && string(endpoint, BASE_URL_KEY).is_some_and(|base_url| has_reference(&base_url))
}

fn account_names(provider: &dyn TableLike) -> Vec<String> {
    let names = |entries: Vec<&dyn TableLike>| {
        entries
            .into_iter()
            .filter_map(|entry| string(entry, NAME_KEY))
            .collect()
    };
    match provider.get(ACCOUNTS_KEY) {
        Some(Item::ArrayOfTables(array)) => {
            names(array.iter().map(|entry| entry as &dyn TableLike).collect())
        }
        Some(Item::Value(Value::Array(array))) => names(
            array
                .iter()
                .filter_map(Value::as_inline_table)
                .map(|entry| entry as &dyn TableLike)
                .collect(),
        ),
        _ => Vec::new(),
    }
}

fn string(table: &dyn TableLike, key: &str) -> Option<String> {
    table.get(key).and_then(Item::as_str).map(str::to_owned)
}

fn env_reference(variable: &str) -> String {
    ApiKeySetting::env(variable).as_written().to_owned()
}

#[cfg(test)]
mod tests {
    use std::fs;

    use test_case::test_case;
    use toml_edit::{DocumentMut, Item};

    use super::{API_KEY_FIELD, CONFIG_ACCOUNT, CONFIG_ACCOUNT_REFUSED};
    use crate::decisions::DECISIONS_TABLE;
    use crate::embeddings::EMBEDDINGS_TABLE;
    use crate::images::IMAGES_TABLE;
    use crate::migration::{self, MigrationError};
    use crate::providers::tests::parse_config;
    use crate::providers::{PROVIDERS_FILE, PROVIDERS_FORMAT, PROVIDERS_VERSION, ProvidersConfig};

    const VERSION_5: &str = r#"# my providers
version = 5

# built-in, which never read it
[anthropic]
protocol = "anthropic"
api_key_env = "MY_ANTHROPIC_KEY"

# built-in that ignores its protocol
[ollama]
protocol = "openai"

# own variable
[proxy]
protocol = "openai"
base_url = "https://proxy.example/v1"
api_key_env = "PROXY_TOKEN" # team token

# the variable it falls back to
[lan]
protocol = "openai"
base_url = "http://10.0.0.2/v1"
api_key_env = "LAN_API_KEY"

# both keys
[both]
protocol = "openai"
base_url = "https://both.example/v1"
api_key = "sk-written"
api_key_env = "BOTH_TOKEN"

[[both.accounts]]
name = "work"

# not a variable
[typo]
protocol = "openai"
base_url = "https://typo.example/v1"
api_key_env = "sk-live-123"

# keyless
[local]
protocol = "openai"
base_url = "http://127.0.0.1:8080/v1"

# keyless but for its accounts
[team]
protocol = "openai"
base_url = "https://team.example/v1"

[[team.accounts]]
name = "work"

[[openai.accounts]]
name = "work"
api_key_env = "OPENAI_WORK_KEY" # work key

[[openai.accounts]]
name = "both"
api_key = "sk-account"
api_key_env = "OPENAI_BOTH_KEY"

[[openai.accounts]]
name = "typo"
api_key_env = "not a variable"

[decisions.openai]
protocol = "openai"
base_url = "https://api.openai.com/v1"
api_key_env = "OPENAI_API_KEY"

[decisions.own]
protocol = "openai"
base_url = "https://api.openai.com/v1"
api_key_env = "MY_DECISIONS_KEY"

[decisions.quiet]
protocol = "openai"
base_url = "https://api.openai.com/v1"

[embeddings.lan]
protocol = "openai"
base_url = "http://127.0.0.1:11434/v1"
model = "m"

[images.together]
wire = "openai"
base_url = "https://api.together.xyz/v1"
api_key_env = "TOGETHER_API_KEY"
models = ["x"]
"#;
    const UPGRADED: &str = r#"# Upgraded by Caudra 9.9.9 on 2026-10-20: version 5 → 6.
#
# my providers
version = 6

# built-in, which never read it
[anthropic]
protocol = "anthropic"
# Upgraded by Caudra 9.9.9 on 2026-10-20: retired `anthropic.api_key_env`, because a built-in provider never read `api_key_env`; set `api_key = "{env:NAME}"` to read a variable.
# api_key_env = "MY_ANTHROPIC_KEY"

# built-in that ignores its protocol
[ollama]
protocol = "openai"

# own variable
[proxy]
protocol = "openai"
base_url = "https://proxy.example/v1"
# Upgraded by Caudra 9.9.9 on 2026-10-20: replaced `proxy.api_key_env = "PROXY_TOKEN"` with `api_key = "{env:PROXY_TOKEN}"`, because `api_key` replaces `api_key_env`, and takes `{env:NAME}` to read a variable.
api_key = "{env:PROXY_TOKEN}" # team token

# the variable it falls back to
[lan]
protocol = "openai"
base_url = "http://10.0.0.2/v1"
# Upgraded by Caudra 9.9.9 on 2026-10-20: retired `lan.api_key_env`, because Caudra reads this variable when no key is saved or written, so it needs no line.
# api_key_env = "LAN_API_KEY"

# both keys
[both]
protocol = "openai"
base_url = "https://both.example/v1"
# Upgraded by Caudra 9.9.9 on 2026-10-20: retired `both.api_key`, because the written key moves to an account named `config`, as Caudra already called it, so `api_key` can read the variable.
# api_key = "sk-written"
# Upgraded by Caudra 9.9.9 on 2026-10-20: replaced `both.api_key_env = "BOTH_TOKEN"` with `api_key = "{env:BOTH_TOKEN}"`, because `api_key` replaces `api_key_env`, and takes `{env:NAME}` to read a variable.
api_key = "{env:BOTH_TOKEN}"

[[both.accounts]]
name = "work"

[[both.accounts]]
# Upgraded by Caudra 9.9.9 on 2026-10-20: added an entry to `both.accounts`, because the written key moves to an account named `config`, as Caudra already called it, so `api_key` can read the variable.
name = "config"
api_key = "sk-written"

# not a variable
[typo]
protocol = "openai"
base_url = "https://typo.example/v1"
# Upgraded by Caudra 9.9.9 on 2026-10-20: retired `typo.api_key_env`, because it names no environment variable, so it never held a key.
# api_key_env = "sk-live-123"

# keyless
[local]
protocol = "openai"
base_url = "http://127.0.0.1:8080/v1"
# Upgraded by Caudra 9.9.9 on 2026-10-20: added `local.api_key = ""`, because `""` keeps it keyless now that it would read a variable by default.
api_key = ""

# keyless but for its accounts
[team]
protocol = "openai"
base_url = "https://team.example/v1"
# Upgraded by Caudra 9.9.9 on 2026-10-20: added `team.api_key = ""`, because `""` keeps it keyless now that it would read a variable by default.
api_key = ""

[[team.accounts]]
name = "work"

[[openai.accounts]]
name = "work"
# Upgraded by Caudra 9.9.9 on 2026-10-20: replaced `openai.accounts.api_key_env = "OPENAI_WORK_KEY"` with `api_key = "{env:OPENAI_WORK_KEY}"`, because `api_key` replaces `api_key_env`, and takes `{env:NAME}` to read a variable.
api_key = "{env:OPENAI_WORK_KEY}" # work key

[[openai.accounts]]
name = "both"
api_key = "sk-account"
# Upgraded by Caudra 9.9.9 on 2026-10-20: retired `openai.accounts.api_key_env`, because `api_key` is set too, and it takes the place of this variable.
# api_key_env = "OPENAI_BOTH_KEY"

[[openai.accounts]]
name = "typo"
# Upgraded by Caudra 9.9.9 on 2026-10-20: retired `openai.accounts.api_key_env`, because it names no environment variable, so it never held a key.
# api_key_env = "not a variable"

[decisions.openai]
protocol = "openai"
base_url = "https://api.openai.com/v1"
# Upgraded by Caudra 9.9.9 on 2026-10-20: retired `decisions.openai.api_key_env`, because Caudra reads this variable when no key is saved or written, so it needs no line.
# api_key_env = "OPENAI_API_KEY"

[decisions.own]
protocol = "openai"
base_url = "https://api.openai.com/v1"
# Upgraded by Caudra 9.9.9 on 2026-10-20: replaced `decisions.own.api_key_env = "MY_DECISIONS_KEY"` with `api_key = "{env:MY_DECISIONS_KEY}"`, because `api_key` replaces `api_key_env`, and takes `{env:NAME}` to read a variable.
api_key = "{env:MY_DECISIONS_KEY}"

[decisions.quiet]
protocol = "openai"
base_url = "https://api.openai.com/v1"
# Upgraded by Caudra 9.9.9 on 2026-10-20: added `decisions.quiet.api_key = ""`, because `""` keeps it keyless now that it would read a variable by default.
api_key = ""

[embeddings.lan]
protocol = "openai"
base_url = "http://127.0.0.1:11434/v1"
model = "m"

[images.together]
wire = "openai"
base_url = "https://api.together.xyz/v1"
# Upgraded by Caudra 9.9.9 on 2026-10-20: replaced `images.together.api_key_env = "TOGETHER_API_KEY"` with `api_key = "{env:TOGETHER_API_KEY}"`, because `api_key` replaces `api_key_env`, and takes `{env:NAME}` to read a variable.
api_key = "{env:TOGETHER_API_KEY}"
models = ["x"]
"#;
    const PROVIDER: &str = "proxy";
    const VARIABLE: &str = "TEAM_KEY";
    const TEAM: &str = "team";

    fn upgraded(text: &str) -> String {
        migration::migrate(text, &PROVIDERS_FORMAT, &migration::test_stamp())
            .unwrap()
            .text
            .unwrap()
    }

    fn written_keys(config: &ProvidersConfig, slug: &str) -> Vec<(String, Option<String>)> {
        config
            .get(slug)
            .unwrap()
            .accounts
            .iter()
            .map(|account| {
                (
                    account.name.clone(),
                    account
                        .api_key
                        .as_ref()
                        .map(|key| key.as_written().to_owned()),
                )
            })
            .collect()
    }

    fn upgraded_api_key(text: &str, path: &[&str]) -> Option<String> {
        let document: DocumentMut = upgraded(text).parse().unwrap();
        path.iter()
            .try_fold(document.as_item(), |item, key| item.get(key))
            .and_then(|table| table.get(API_KEY_FIELD))
            .and_then(Item::as_str)
            .map(str::to_owned)
    }

    #[test]
    fn every_api_key_env_becomes_api_key_with_a_note() {
        assert_eq!(upgraded(VERSION_5), UPGRADED);
    }

    #[test_case(DECISIONS_TABLE, "", Some("") ; "decisions_keyless")]
    #[test_case(EMBEDDINGS_TABLE, "", Some("") ; "embeddings_keyless")]
    #[test_case(DECISIONS_TABLE, "api_key_env = \"OPENAI_API_KEY\"\n", Some("{env:OPENAI_API_KEY}") ; "preset_variable_kept")]
    #[test_case(IMAGES_TABLE, "", None ; "images_read_no_variable")]
    fn an_endpoint_whose_address_is_a_reference_keeps_its_key(
        section: &str,
        key_line: &str,
        expected: Option<&str>,
    ) {
        let text = format!(
            "version = 5\n[{section}.{TEAM}]\nprotocol = \"openai\"\nbase_url = \"{{env:{VARIABLE}}}\"\n{key_line}"
        );

        assert_eq!(
            upgraded_api_key(&text, &[section, TEAM]).as_deref(),
            expected
        );
    }

    #[test]
    fn the_upgraded_file_loads_with_the_same_keys_and_accounts() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(PROVIDERS_FILE);
        fs::write(&path, VERSION_5).unwrap();

        let config = ProvidersConfig::parse_file(&path).unwrap();
        let written = |slug: &str| {
            config
                .get(slug)
                .unwrap()
                .api_key
                .as_ref()
                .map(|key| key.as_written().to_owned())
        };

        assert_eq!(written(PROVIDER).as_deref(), Some("{env:PROXY_TOKEN}"));
        assert_eq!(written("lan"), None);
        assert_eq!(written("both").as_deref(), Some("{env:BOTH_TOKEN}"));
        assert_eq!(written("local").as_deref(), Some(""));
        assert_eq!(written("team").as_deref(), Some(""));
        assert_eq!(written("anthropic"), None);
        assert_eq!(written("ollama"), None);
        assert_eq!(
            written_keys(&config, "both"),
            [
                ("work".to_owned(), None),
                (CONFIG_ACCOUNT.to_owned(), Some("sk-written".to_owned())),
            ]
        );
        assert_eq!(
            written_keys(&config, "openai"),
            [
                ("work".to_owned(), Some("{env:OPENAI_WORK_KEY}".to_owned())),
                ("both".to_owned(), Some("sk-account".to_owned())),
                ("typo".to_owned(), None),
            ]
        );
    }

    #[test_case(4, "credentials" ; "version_4_credentials")]
    #[test_case(5, "accounts" ; "version_5_accounts")]
    fn inline_accounts_upgrade_in_place(version: u32, table: &str) {
        let text = format!(
            "version = {version}\n[{PROVIDER}]\nprotocol = \"openai\"\nbase_url = \"https://proxy.example/v1\"\n{table} = [{{ name = \"{TEAM}\", api_key_env = \"{VARIABLE}\" }}] # team\n"
        );

        let loaded = migration::upgrade_text(text, &PROVIDERS_FORMAT).unwrap();
        let config = parse_config(&loaded.text).unwrap();

        assert!(loaded.text.contains("# team"), "{}", loaded.text);
        assert!(
            loaded
                .text
                .contains(&format!("version = {PROVIDERS_VERSION}\n")),
            "{}",
            loaded.text
        );
        assert_eq!(
            written_keys(&config, PROVIDER),
            [(TEAM.to_owned(), Some(format!("{{env:{VARIABLE}}}")))]
        );
    }

    #[test]
    fn a_version_4_file_upgrades_through_accounts_to_api_key() {
        let text = format!(
            "version = 4\n[{PROVIDER}]\nprotocol = \"openai\"\nbase_url = \"https://proxy.example/v1\"\n\n[[{PROVIDER}.credentials]]\nname = \"{TEAM}\"\napi_key_env = \"{VARIABLE}\"\n"
        );

        let loaded = migration::upgrade_text(text, &PROVIDERS_FORMAT).unwrap();
        let config = parse_config(&loaded.text).unwrap();

        assert_eq!((loaded.from, loaded.migrated), (4, true));
        assert_eq!(
            written_keys(&config, PROVIDER),
            [(TEAM.to_owned(), Some(format!("{{env:{VARIABLE}}}")))]
        );
    }

    #[test]
    fn both_keys_beside_a_config_account_are_refused() {
        let text = format!(
            "version = 5\n[{PROVIDER}]\nprotocol = \"openai\"\nbase_url = \"https://proxy.example/v1\"\napi_key = \"sk-written\"\napi_key_env = \"{VARIABLE}\"\n\n[[{PROVIDER}.accounts]]\nname = \"{CONFIG_ACCOUNT}\"\n"
        );

        assert_eq!(
            migration::upgrade_text(text, &PROVIDERS_FORMAT).unwrap_err(),
            MigrationError::Refused {
                file: PROVIDERS_FILE,
                reason: CONFIG_ACCOUNT_REFUSED,
            }
        );
    }
}
