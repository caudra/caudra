//! The `api_key` a `providers.toml` table writes: a key, one whole
//! `{env:NAME}` or `{file:PATH}` reference read only when the key is needed,
//! or `""`, which takes no key from config or fallbacks.

use std::fmt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use thiserror::Error;

use crate::interpolation::{
    self, ENV_OPEN, FileProblem, InterpolationError, Lookup, REFERENCE_CLOSE, is_whole_reference,
};
use crate::providers::API_KEY_FIELD;
use crate::{ConfigField, ConfigValue};

/// The keys `providers.toml` keeps unexpanded while they hold one whole
/// reference.
pub const DEFERRED_KEYS: &[&str] = &[API_KEY_FIELD];
const REDACTED: &str = "<redacted>";
/// The `api_key` of a provider and of every named endpoint table.
pub(crate) const API_KEY_CONFIG_FIELD: ConfigField = ConfigField {
    name: API_KEY_FIELD,
    ty: "string",
    default: ConfigValue::Unset,
    description: "The API key, as plain text or as one `{env:NAME}` or `{file:PATH}` reference. Caudra reads a reference each time it needs the key, and an unset variable or a missing file gives no key. A reference with other text around it is read when the file loads. Caudra uses a key saved by `caudra auth login` first, then this one, then the variable it reads by default, such as `OPENAI_API_KEY`. `\"\"` turns off this key and that variable",
    secret: true,
    ..ConfigField::GLOBAL
};
/// The `api_key` of a `[[<slug>.accounts]]` entry.
pub(crate) const ACCOUNT_API_KEY_CONFIG_FIELD: ConfigField = ConfigField {
    description: "This account's API key, as plain text or as one `{env:NAME}` or `{file:PATH}` reference that Caudra reads each time it needs the key. It takes the place of the key `caudra auth login` saved under the account's name",
    ..API_KEY_CONFIG_FIELD
};

/// An `api_key` as written. A reference stays unread until [`Self::resolve`].
#[derive(Clone, PartialEq, Eq)]
pub enum ApiKeySetting {
    Literal(String),
    /// One whole `{env:NAME}` or `{file:PATH}` reference.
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
            Self::Reference(text) => text
                .strip_prefix(ENV_OPEN)
                .and_then(|rest| rest.strip_suffix(REFERENCE_CLOSE)),
            Self::Literal(_) | Self::Disabled => None,
        }
    }

    /// The key, a reference read now as `providers_file` reads it. `None`
    /// when there is none: `""`, an unset or empty variable, or a missing or
    /// empty file.
    pub fn resolve(&self, providers_file: &Path) -> Result<Option<String>, ApiKeyError> {
        let reference = match self {
            Self::Literal(key) => return Ok(Some(key.clone())),
            Self::Disabled => return Ok(None),
            Self::Reference(reference) => reference,
        };
        match interpolation::expand_str(reference, Lookup::Global(providers_file)) {
            Ok(key) => Ok(Some(key).filter(|key| !key.is_empty())),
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

impl From<String> for ApiKeySetting {
    fn from(text: String) -> Self {
        match text.as_str() {
            "" => Self::Disabled,
            written if is_whole_reference(written) => Self::Reference(text),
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
            Self::Reference(reference) => {
                formatter.debug_tuple("Reference").field(reference).finish()
            }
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
    /// Unique to these tests, so neither the process nor a developer sets it.
    const SET: &str = "CAUDRA_TEST_API_KEY_SET";
    const UNSET: &str = "CAUDRA_TEST_API_KEY_UNSET";

    fn resolved(written: &str, dir: &TempDir) -> Result<Option<String>, ApiKeyError> {
        ApiKeySetting::from(written).resolve(&dir.path().join(PROVIDERS))
    }

    #[test_case(KEY, Some(KEY) ; "literal")]
    #[test_case("", None ; "disabled")]
    #[test_case(&format!("{{env:{UNSET}}}"), None ; "unset_variable")]
    #[test_case("{file:missing}", None ; "missing_file")]
    #[test_case(&format!("{{env:{SET}}}"), Some(KEY) ; "set_variable")]
    #[test_case(&format!("{{file:{KEY_FILE}}}"), Some(KEY) ; "present_file")]
    fn keys_resolve(written: &str, expected: Option<&str>) {
        let dir = TempDir::new().unwrap();
        fs::write(dir.path().join(KEY_FILE), format!("{KEY}\n")).unwrap();
        unsafe { std::env::set_var(SET, KEY) };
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
    #[test_case("sk-{env:OPENAI_API_KEY}", ApiKeySetting::Literal("sk-{env:OPENAI_API_KEY}".into()) ; "partial_reference")]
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
    fn env_names(written: &str, expected: Option<&str>) {
        assert_eq!(ApiKeySetting::from(written).env_name(), expected);
    }

    #[test]
    fn env_builds_a_reference() {
        assert_eq!(ApiKeySetting::env(SET).env_name(), Some(SET));
    }

    #[test]
    fn debug_hides_a_literal_key() {
        let printed = format!("{:?}", ApiKeySetting::from(KEY));
        assert!(!printed.contains(KEY), "{printed}");
    }
}
