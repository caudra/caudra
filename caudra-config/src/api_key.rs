//! The `api_key` a `providers.toml` table writes: a key, text holding
//! `{env:NAME}` or `{file:PATH}` references read only when the key is needed,
//! or `""`, which takes no key from config or fallbacks.

use std::fmt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use thiserror::Error;

use crate::interpolation::{
    self, ENV_OPEN, FileProblem, InterpolationError, Lookup, REFERENCE_CLOSE, has_reference,
    is_whole_reference,
};
use crate::providers::API_KEY_FIELD;
use crate::{ConfigField, ConfigValue, global_env_value};

/// The keys `providers.toml` keeps unexpanded while they hold a reference.
pub const DEFERRED_KEYS: &[&str] = &[API_KEY_FIELD];
const REDACTED: &str = "<redacted>";
/// The `api_key` of a provider and of every named endpoint table.
pub(crate) const API_KEY_CONFIG_FIELD: ConfigField = ConfigField {
    name: API_KEY_FIELD,
    ty: "string",
    default: ConfigValue::Unset,
    description: "The API key, as plain text or as text holding `{env:NAME}` or `{file:PATH}` references. Caudra reads the references each time it needs the key. An unset variable or a missing file anywhere in it gives no key, and so does one that holds only whitespace. Caudra uses a key saved by `caudra auth login` first, then this one. Without this key, Caudra reads the variable the table falls back to, if any, such as `OPENAI_API_KEY`. A built-in provider reads its own variable beside this key too. `\"\"` turns off this key and that variable",
    secret: true,
    ..ConfigField::GLOBAL
};
/// The `api_key` of a `[[<slug>.accounts]]` entry.
pub(crate) const ACCOUNT_API_KEY_CONFIG_FIELD: ConfigField = ConfigField {
    description: "This account's API key, as plain text or as text holding `{env:NAME}` or `{file:PATH}` references that Caudra reads each time it needs the key. It takes the place of the key `caudra auth login` saved under the account's name",
    ..API_KEY_CONFIG_FIELD
};

/// An `api_key` as written. A reference stays unread until [`Self::resolve`].
#[derive(Clone, PartialEq, Eq)]
pub enum ApiKeySetting {
    Literal(String),
    /// Text holding `{env:NAME}` or `{file:PATH}` references, such as
    /// `{env:OPENAI_API_KEY}` or `sk-{file:key}`.
    Reference(String),
    /// `""`: no key from config or fallbacks.
    Disabled,
}

/// Why the key an `api_key` reference names cannot be read. It names the
/// file or variable, never what it holds.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ApiKeyError {
    #[error("`{API_KEY_FIELD}` reads {}, which {problem}", path.display())]
    File { path: PathBuf, problem: FileProblem },
    #[error("`{API_KEY_FIELD}` reads `{name}`, whose value is not valid Unicode")]
    NotUnicode { name: String },
    #[error("`{API_KEY_FIELD}` does not expand: {0}")]
    Reference(InterpolationError),
}

impl ApiKeySetting {
    /// A reference to the environment variable `name`.
    pub fn env(name: &str) -> Self {
        Self::Reference(format!("{ENV_OPEN}{name}{REFERENCE_CLOSE}"))
    }

    /// The text the file holds.
    pub fn as_written(&self) -> &str {
        match self {
            Self::Literal(text) | Self::Reference(text) => text,
            Self::Disabled => "",
        }
    }

    pub const fn is_disabled(&self) -> bool {
        matches!(self, Self::Disabled)
    }

    pub const fn is_reference(&self) -> bool {
        matches!(self, Self::Reference(_))
    }

    /// `NAME` of a whole `{env:NAME}`.
    pub fn env_name(&self) -> Option<&str> {
        match self {
            Self::Reference(text) if is_whole_reference(text) => text
                .strip_prefix(ENV_OPEN)
                .and_then(|rest| rest.strip_suffix(REFERENCE_CLOSE)),
            Self::Reference(_) | Self::Literal(_) | Self::Disabled => None,
        }
    }

    /// The key, its references read now as `providers_file` reads them.
    /// `None` when there is none: `""`, or a reference anywhere in it to an
    /// unset variable, a missing file, or only whitespace.
    pub fn resolve(&self, providers_file: &Path) -> Result<Option<String>, ApiKeyError> {
        let reference = match self {
            Self::Literal(key) => return Ok(Some(key.clone())),
            Self::Disabled => return Ok(None),
            Self::Reference(reference) => reference,
        };
        match interpolation::expand_str_unless_blank(reference, Lookup::Global(providers_file)) {
            Ok(key) => Ok(key),
            Err(
                InterpolationError::Unset { .. }
                | InterpolationError::File {
                    problem: FileProblem::Missing,
                    ..
                },
            ) => Ok(None),
            Err(InterpolationError::File { path, problem, .. }) => {
                Err(ApiKeyError::File { path, problem })
            }
            Err(InterpolationError::NotUnicode { name, .. }) => {
                Err(ApiKeyError::NotUnicode { name })
            }
            Err(error) => Err(ApiKeyError::Reference(error)),
        }
    }
}

/// The fallback variable `name` as the global environment sets it: the
/// process's own or the global `.env`, never a project's. `None` when it is
/// unset or empty.
pub fn env_key(name: &str) -> Result<Option<String>, ApiKeyError> {
    global_env_value(name)
        .map(|value| value.filter(|value| !value.is_empty()))
        .map_err(|_| ApiKeyError::NotUnicode {
            name: name.to_owned(),
        })
}

impl From<String> for ApiKeySetting {
    fn from(text: String) -> Self {
        match text.as_str() {
            "" => Self::Disabled,
            written if has_reference(written) => Self::Reference(text),
            _ => Self::Literal(text),
        }
    }
}

impl From<&str> for ApiKeySetting {
    fn from(text: &str) -> Self {
        Self::from(text.to_owned())
    }
}

impl fmt::Debug for ApiKeySetting {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Literal(_) => formatter.debug_tuple("Literal").field(&REDACTED).finish(),
            Self::Reference(reference) if is_whole_reference(reference) => {
                formatter.debug_tuple("Reference").field(reference).finish()
            }
            Self::Reference(_) => formatter.debug_tuple("Reference").field(&REDACTED).finish(),
            Self::Disabled => formatter.write_str("Disabled"),
        }
    }
}

impl Serialize for ApiKeySetting {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_written())
    }
}

impl<'de> Deserialize<'de> for ApiKeySetting {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer).map(Self::from)
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;

    use caudra_storage::paths::normalize_path;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::{ApiKeyError, ApiKeySetting};
    use crate::interpolation::FileProblem;

    const PROVIDERS: &str = "providers.toml";
    const KEY: &str = "sk-canary-api-key-3f9a";
    const KEY_FILE: &str = "key";
    const PREFIX: &str = "Bearer ";
    /// Unique to these tests, so neither the process nor a developer sets it.
    const SET: &str = "CAUDRA_TEST_API_KEY_SET";
    const UNSET: &str = "CAUDRA_TEST_API_KEY_UNSET";
    const BLANK: &str = "CAUDRA_TEST_API_KEY_BLANK";
    const BLANK_FILE: &str = "blank";

    fn resolved(written: &str, dir: &TempDir) -> Result<Option<String>, ApiKeyError> {
        ApiKeySetting::from(written).resolve(&dir.path().join(PROVIDERS))
    }

    #[test_case(KEY, Some(KEY) ; "literal")]
    #[test_case("", None ; "disabled")]
    #[test_case(&format!("{{env:{UNSET}}}"), None ; "unset_variable")]
    #[test_case("{file:missing}", None ; "missing_file")]
    #[test_case(&format!("{{env:{SET}}}"), Some(KEY) ; "set_variable")]
    #[test_case(&format!("{{file:{KEY_FILE}}}"), Some(KEY) ; "present_file")]
    #[test_case(&format!("{PREFIX}{{env:{SET}}}"), Some(&format!("{PREFIX}{KEY}")) ; "partial_set_variable")]
    #[test_case(&format!("{PREFIX}{{env:{UNSET}}}"), None ; "partial_unset_variable")]
    #[test_case(&format!("{PREFIX}{{file:{KEY_FILE}}}"), Some(&format!("{PREFIX}{KEY}")) ; "partial_present_file")]
    #[test_case(&format!("{{env:{SET}}}{{env:{UNSET}}}"), None ; "one_of_two_unset")]
    #[test_case(&format!("{PREFIX}{{file:missing}}"), None ; "partial_missing_file")]
    #[test_case(&format!("{PREFIX}{{env:{BLANK}}}"), None ; "partial_blank_variable")]
    #[test_case(&format!("{{env:{BLANK}}}"), None ; "blank_variable")]
    #[test_case(&format!("{PREFIX}{{file:{BLANK_FILE}}}"), None ; "partial_blank_file")]
    #[test_case(&format!("{{file:{BLANK_FILE}}}"), None ; "blank_file")]
    fn keys_resolve(written: &str, expected: Option<&str>) {
        let dir = TempDir::new().unwrap();
        fs::write(dir.path().join(KEY_FILE), format!("{KEY}\n")).unwrap();
        fs::write(dir.path().join(BLANK_FILE), " \n\t\n").unwrap();
        unsafe { std::env::set_var(SET, KEY) };
        unsafe { std::env::set_var(BLANK, " ") };
        assert_eq!(resolved(written, &dir).unwrap().as_deref(), expected);
    }

    #[test_case(|path| fs::create_dir(path).unwrap(), FileProblem::NotAFile ; "directory")]
    #[test_case(|path| fs::write(path, KEY.repeat(1 << 17)).unwrap(), FileProblem::TooLarge ; "too_large")]
    #[test_case(|path| fs::write(path, [0xff, b'k']).unwrap(), FileProblem::NotUnicode ; "not_utf8")]
    fn unreadable_files_name_the_path_alone(create: fn(&Path), problem: FileProblem) {
        let dir = TempDir::new().unwrap();
        let path = normalize_path(&dir.path().join(KEY_FILE));
        create(&path);
        let error = resolved(&format!("{{file:{KEY_FILE}}}"), &dir).unwrap_err();
        assert_eq!(
            error,
            ApiKeyError::File {
                path: path.clone(),
                problem
            }
        );
        let message = error.to_string();
        assert!(message.contains(&path.display().to_string()), "{message}");
        assert!(!message.contains(KEY), "{message}");
    }

    #[test_case(KEY, ApiKeySetting::Literal(KEY.into()) ; "literal")]
    #[test_case("", ApiKeySetting::Disabled ; "empty")]
    #[test_case("{env:OPENAI_API_KEY}", ApiKeySetting::Reference("{env:OPENAI_API_KEY}".into()) ; "variable")]
    #[test_case("{file:~/keys/openai}", ApiKeySetting::Reference("{file:~/keys/openai}".into()) ; "file")]
    #[test_case("sk-{env:OPENAI_API_KEY}", ApiKeySetting::Reference("sk-{env:OPENAI_API_KEY}".into()) ; "partial_reference")]
    #[test_case("sk-${env:OPENAI_API_KEY}", ApiKeySetting::Literal("sk-${env:OPENAI_API_KEY}".into()) ; "escaped_reference")]
    fn keys_round_trip_as_written(written: &str, expected: ApiKeySetting) {
        let setting = ApiKeySetting::from(written);
        assert_eq!(setting, expected);
        assert_eq!(
            toml::Value::try_from(&setting).unwrap().as_str(),
            Some(written)
        );
    }

    #[test_case("{env:OPENAI_API_KEY}", Some("OPENAI_API_KEY") ; "variable")]
    #[test_case("{file:key}", None ; "file")]
    #[test_case(KEY, None ; "literal")]
    #[test_case("", None ; "disabled")]
    #[test_case("sk-{env:OPENAI_API_KEY}", None ; "partial")]
    #[test_case("{env:OPENAI_API_KEY}{env:OPENAI_API_KEY}", None ; "two_variables")]
    fn env_names(written: &str, expected: Option<&str>) {
        assert_eq!(ApiKeySetting::from(written).env_name(), expected);
    }

    #[test]
    fn env_builds_a_reference() {
        assert_eq!(ApiKeySetting::env(SET).env_name(), Some(SET));
    }

    #[test_case(KEY ; "literal")]
    #[test_case(&format!("{KEY}{{env:{SET}}}") ; "partial_reference")]
    fn debug_hides_a_written_key(written: &str) {
        let printed = format!("{:?}", ApiKeySetting::from(written));
        assert!(!printed.contains(KEY), "{printed}");
    }
}
