use std::path::Path;
use std::str::FromStr;

use caudra_connect::api::DEFAULT_DEVICE_ZONE;
use caudra_connect::location::{EU_LOCATION_ID, US_LOCATION_ID};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use toml_edit::{Item, Table, Value};
use url::Url;

use crate::global_file::{GlobalDocument, GlobalFileError};
use crate::toml_document::set_value;
use crate::{ConfigField, ConfigValue};

pub const CONNECT_TABLE: &str = "connect";
const AUTO_LOCATION_ID: &str = "auto";
pub const LOCATION_CHOICES: [&str; 3] = [AUTO_LOCATION_ID, EU_LOCATION_ID, US_LOCATION_ID];
const ENABLED_FIELD: &str = "enabled";
const RELAY_FIELD: &str = "relay";
const LOCATION_FIELD: &str = "location";
pub const OWN_LOCATION_CONFLICT: &str = "location must be auto or unset when relay is set";
const INVALID_LOCATION: &str = "location must be auto, eu, or us";
const DEVICE_ZONE_FIELD: &str = "device_zone";
const HTTP3_FIELD: &str = "http3";
const DIRECT_FIELD: &str = "direct";
const HTTPS_SCHEME: &str = "https";
const HTTP_SCHEME: &str = "http";
const NOT_RELAY: &str = "is not an https:// URL of a relay, such as \"https://relay.example.net\"";
const UNEXPECTED_LAYOUT: &str = "[connect] must be a table";
const MAX_DNS_NAME: usize = 253;
const MAX_DNS_LABEL: usize = 63;
const INVALID_DEVICE_ZONE: &str = "device_zone must be a lowercase DNS name";

/// The `[connect]` table as written. Global-only, so a repository cannot put
/// the web server on the internet.
#[derive(Deserialize, Default, Debug, Clone)]
#[serde(default, deny_unknown_fields)]
pub struct ConnectFileConfig {
    pub enabled: Option<bool>,
    pub relay: Option<String>,
    pub location: Option<LocationChoice>,
    pub device_zone: Option<String>,
    pub http3: Option<bool>,
    pub direct: Option<bool>,
}

impl ConnectFileConfig {
    pub(crate) fn merge(&mut self, overlay: Self) {
        self.enabled = overlay.enabled.or(self.enabled);
        self.http3 = overlay.http3.or(self.http3);
        self.direct = overlay.direct.or(self.direct);
        self.relay = overlay.relay.or(self.relay.take());
        self.location = overlay.location.or(self.location.take());
        self.device_zone = overlay.device_zone.or(self.device_zone.take());
    }
}

/// Whether `caudra serve` keeps a tunnel open to a relay, which makes it
/// reachable at `https://<name>.<device zone>` from anywhere.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectConfig {
    pub enabled: bool,
    pub relay: RelayChoice,
    pub device_zone: String,
    /// Whether browsers may reach the server over HTTP/3 when the relay takes client QUIC.
    pub http3: bool,
    /// Whether clients may reach the server directly over the tunnel's own UDP socket.
    pub direct: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LocationChoice {
    #[default]
    Auto,
    Eu,
    Us,
}

impl LocationChoice {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Auto => AUTO_LOCATION_ID,
            Self::Eu => EU_LOCATION_ID,
            Self::Us => US_LOCATION_ID,
        }
    }
}

impl FromStr for LocationChoice {
    type Err = ConnectConfigError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            AUTO_LOCATION_ID => Ok(Self::Auto),
            EU_LOCATION_ID => Ok(Self::Eu),
            US_LOCATION_ID => Ok(Self::Us),
            _ => Err(ConnectConfigError(INVALID_LOCATION.to_owned())),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RelayChoice {
    Hosted(LocationChoice),
    Own(Url),
}

#[derive(Debug, Error, PartialEq, Eq)]
#[error("invalid config: connect: {0}")]
pub struct ConnectConfigError(String);

#[derive(Debug, Error)]
pub enum ConnectWriteError {
    #[error(transparent)]
    File(#[from] GlobalFileError),
    #[error(transparent)]
    Config(#[from] ConnectConfigError),
}

impl Default for ConnectConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            relay: RelayChoice::Hosted(LocationChoice::default()),
            device_zone: DEFAULT_DEVICE_ZONE.to_owned(),
            http3: true,
            direct: false,
        }
    }
}

impl ConnectConfig {
    pub const FIELDS: &[ConfigField] = &[
        ConfigField {
            name: ENABLED_FIELD,
            ty: "bool",
            default: ConfigValue::Bool(false),
            min: None,
            max: None,
            env: None,
            choices: &[],
            description: "Keeps a tunnel from `caudra serve` to the relay open, so browsers and linked nodes reach the server from anywhere. `caudra connect` turns it on and `caudra connect disable` off",
            ..ConfigField::GLOBAL
        },
        ConfigField {
            name: DEVICE_ZONE_FIELD,
            ty: "string",
            default: ConfigValue::Str(DEFAULT_DEVICE_ZONE),
            min: None,
            max: None,
            env: None,
            choices: &[],
            description: "The DNS zone for a self-hosted relay's device names. Ignored when relay is unset, since hosted locations always use d.caudra.net",
            ..ConfigField::GLOBAL
        },
        ConfigField {
            name: DIRECT_FIELD,
            ty: "bool",
            default: ConfigValue::Bool(false),
            min: None,
            max: None,
            env: None,
            choices: &[],
            description: "Lets clients reach the server directly over the UDP socket of its QUIC tunnel, skipping the relay when the network allows. The server then accepts QUIC on that socket and shows its addresses in `caudra connect status`. Has no effect when the tunnel runs over WebSocket or through a proxy",
            ..ConfigField::GLOBAL
        },
        ConfigField {
            name: HTTP3_FIELD,
            ty: "bool",
            default: ConfigValue::Bool(true),
            min: None,
            max: None,
            env: None,
            choices: &[],
            description: "Serves browsers over HTTP/3 when the relay accepts QUIC, and tells them so with an Alt-Svc header. Off keeps every browser on HTTP/2 and HTTP/1.1",
            ..ConfigField::GLOBAL
        },
        ConfigField {
            name: LOCATION_FIELD,
            ty: "string",
            default: ConfigValue::Str(AUTO_LOCATION_ID),
            min: None,
            max: None,
            env: None,
            choices: &LOCATION_CHOICES,
            description: "The hosted relay location. Auto measures latency from this server at registration and keeps the fastest location. Changing location gives the device a new address",
            ..ConfigField::GLOBAL
        },
        ConfigField {
            name: RELAY_FIELD,
            ty: "string",
            default: ConfigValue::Unset,
            min: None,
            max: None,
            env: None,
            choices: &[],
            description: "A self-hosted relay URL. Leave unset to use the hosted locations. When set, location must be auto or unset. The relay sees host names, addresses, timing, and volume, never content",
            secret: true,
            ..ConfigField::GLOBAL
        },
    ];

    pub(crate) fn from_file(file: ConnectFileConfig) -> Result<Self, ConnectConfigError> {
        let location = file.location.unwrap_or_default();
        let relay = match file.relay {
            Some(relay) => {
                if location != LocationChoice::Auto {
                    return Err(ConnectConfigError(OWN_LOCATION_CONFLICT.to_owned()));
                }
                RelayChoice::Own(parse_relay(&relay).ok_or_else(|| {
                    ConnectConfigError(format!("{RELAY_FIELD}: \"{relay}\" {NOT_RELAY}"))
                })?)
            }
            None => RelayChoice::Hosted(location),
        };
        let defaults = Self::default();
        let device_zone = match relay {
            RelayChoice::Hosted(_) => defaults.device_zone,
            RelayChoice::Own(_) => file.device_zone.unwrap_or(defaults.device_zone),
        };
        if device_zone.len() > MAX_DNS_NAME
            || !device_zone.split('.').all(|label| {
                !label.is_empty()
                    && label.len() <= MAX_DNS_LABEL
                    && !label.starts_with('-')
                    && !label.ends_with('-')
                    && label.bytes().all(|byte| {
                        byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-'
                    })
            })
        {
            return Err(ConnectConfigError(INVALID_DEVICE_ZONE.to_owned()));
        }
        Ok(Self {
            enabled: file.enabled.unwrap_or(defaults.enabled),
            relay,
            device_zone,
            http3: file.http3.unwrap_or(defaults.http3),
            direct: file.direct.unwrap_or(defaults.direct),
        })
    }
}

/// A relay is reached over HTTPS. Plain HTTP is for a relay on this machine,
/// such as one a test starts.
fn parse_relay(entry: &str) -> Option<Url> {
    let url = Url::parse(entry.trim()).ok()?;
    let secure = url.scheme() == HTTPS_SCHEME
        || (url.scheme() == HTTP_SCHEME && caudra_proxy::numeric_loopback(&url));
    (secure && url.host().is_some() && url.username().is_empty() && url.password().is_none())
        .then_some(url)
}

/// Writes `enabled = <enabled>` under `[connect]` of the global config at
/// `path`, creating the table when it is absent.
pub fn set_connect_enabled(path: &Path, enabled: bool) -> Result<(), ConnectWriteError> {
    set_connect_value(path, ENABLED_FIELD, Value::from(enabled))
}

pub fn set_connect_location(path: &Path, choice: LocationChoice) -> Result<(), ConnectWriteError> {
    set_connect_value(path, LOCATION_FIELD, Value::from(choice.as_str()))
}

fn set_connect_value(path: &Path, field: &str, value: Value) -> Result<(), ConnectWriteError> {
    let file = GlobalDocument::load(path)?;
    let mut document = file.document.clone();
    let Some(connect) = document
        .entry(CONNECT_TABLE)
        .or_insert(Item::Table(Table::new()))
        .as_table_like_mut()
    else {
        return Err(GlobalFileError::Invalid {
            path: path.to_path_buf(),
            message: UNEXPECTED_LAYOUT.into(),
        }
        .into());
    };
    set_value(connect, field, value);
    if connect.get(RELAY_FIELD).is_some()
        && connect
            .get(LOCATION_FIELD)
            .and_then(Item::as_str)
            .is_some_and(|location| location != LocationChoice::Auto.as_str())
    {
        return Err(ConnectConfigError(OWN_LOCATION_CONFLICT.to_owned()).into());
    }
    file.commit(&document)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::fs;

    use caudra_connect::location::{EU_LOCATION_ID, US_LOCATION_ID};
    use tempfile::TempDir;
    use test_case::test_case;

    use super::{
        ConnectConfig, ConnectConfigError, ConnectFileConfig, DEFAULT_DEVICE_ZONE,
        INVALID_DEVICE_ZONE, INVALID_LOCATION, LocationChoice, NOT_RELAY, OWN_LOCATION_CONFLICT,
        RELAY_FIELD, RelayChoice, set_connect_enabled, set_connect_location,
    };
    use crate::config_file::{CONFIG_FILE, load_global_config};

    const OWN_RELAY: &str = "https://relay.example.net/";
    const LOCAL_RELAY: &str = "http://127.0.0.1:8443/";
    const OWN_ZONE: &str = "d.example.net";
    const KEPT: &str =
        "version = 14\n# keep this\n[connect]\nrelay = \"https://relay.example.net\"\n";

    fn connect(text: &str) -> Result<ConnectConfig, ConnectConfigError> {
        ConnectConfig::from_file(toml::from_str(text).unwrap())
    }

    #[test_case((); "default")]
    fn connect_is_off_and_chooses_the_closest_location_by_default(_: ()) {
        let config = connect("").unwrap();

        assert_eq!(config.device_zone, DEFAULT_DEVICE_ZONE);
        assert!(!config.enabled);
        assert!(config.http3);
        assert!(!config.direct);
        assert_eq!(config.relay, RelayChoice::Hosted(LocationChoice::Auto));
    }

    #[test_case(OWN_RELAY ; "own_relay")]
    #[test_case(LOCAL_RELAY ; "plain_http_on_loopback")]
    fn connect_reads_every_key(relay: &str) {
        let config = connect(&format!(
            "enabled = true\nrelay = \"{relay}\"\ndevice_zone = \"{OWN_ZONE}\"\nhttp3 = false\ndirect = true"
        ))
        .unwrap();

        assert!(config.enabled);
        assert!(!config.http3);
        assert!(config.direct);
        assert_eq!(config.relay, RelayChoice::Own(relay.parse().unwrap()));
        assert_eq!(config.device_zone, OWN_ZONE);
    }

    #[test_case("" ; "empty_zone")]
    #[test_case("d.example.net/evil" ; "path")]
    #[test_case("d..example.net" ; "empty_label")]
    #[test_case("-example.net" ; "leading_hyphen")]
    fn device_zone_must_be_a_dns_name(zone: &str) {
        let error = connect(&format!(
            "relay = \"{OWN_RELAY}\"\ndevice_zone = \"{zone}\""
        ))
        .unwrap_err();
        assert_eq!(error, ConnectConfigError(INVALID_DEVICE_ZONE.to_owned()));
    }

    #[test_case("http://relay.example.net" ; "plain_http_beyond_loopback")]
    #[test_case("relay.example.net" ; "no_scheme")]
    #[test_case("https://user@relay.example.net" ; "user_name")]
    fn connect_refuses_a_relay_it_cannot_trust(relay: &str) {
        assert_eq!(
            connect(&format!("relay = \"{relay}\"")),
            Err(ConnectConfigError(format!(
                "{RELAY_FIELD}: \"{relay}\" {NOT_RELAY}"
            )))
        );
    }

    #[test]
    fn connect_refuses_an_unknown_key() {
        assert!(toml::from_str::<ConnectFileConfig>("zone = \"d.example.net\"").is_err());
    }

    #[test_case(OWN_ZONE; "custom_zone")]
    #[test_case("not a domain"; "invalid_zone")]
    fn hosted_locations_ignore_device_zone(zone: &str) {
        assert_eq!(
            connect(&format!("device_zone = \"{zone}\""))
                .unwrap()
                .device_zone,
            DEFAULT_DEVICE_ZONE
        );
    }

    #[test_case("auto", LocationChoice::Auto; "automatic")]
    #[test_case(EU_LOCATION_ID, LocationChoice::Eu; "europe")]
    #[test_case(US_LOCATION_ID, LocationChoice::Us; "united_states")]
    fn location_parses_and_persists(value: &str, choice: LocationChoice) {
        assert_eq!(
            connect(&format!("location = \"{value}\"")).unwrap().relay,
            RelayChoice::Hosted(choice.clone())
        );
        let directory = TempDir::new().unwrap();
        let path = directory.path().join(CONFIG_FILE);
        set_connect_location(&path, choice.clone()).unwrap();
        let saved = load_global_config(&path)
            .unwrap()
            .settings
            .into_config(false)
            .unwrap();
        assert_eq!(saved.connect.relay, RelayChoice::Hosted(choice));
    }

    #[test_case(EU_LOCATION_ID; "europe")]
    #[test_case(US_LOCATION_ID; "united_states")]
    fn own_relay_refuses_a_fixed_location(location: &str) {
        assert_eq!(
            connect(&format!(
                "relay = \"{OWN_RELAY}\"\nlocation = \"{location}\""
            )),
            Err(ConnectConfigError(OWN_LOCATION_CONFLICT.to_owned()))
        );
    }

    #[test_case(LocationChoice::Eu; "europe")]
    #[test_case(LocationChoice::Us; "united_states")]
    fn writing_a_fixed_location_preserves_an_own_relay_config(choice: LocationChoice) {
        let directory = TempDir::new().unwrap();
        let path = directory.path().join(CONFIG_FILE);
        fs::write(&path, KEPT).unwrap();
        let error = set_connect_location(&path, choice).unwrap_err();
        assert_eq!(
            error.to_string(),
            ConnectConfigError(OWN_LOCATION_CONFLICT.to_owned()).to_string()
        );
        assert_eq!(fs::read_to_string(path).unwrap(), KEPT);
    }

    #[test_case((); "own_relay_automatic")]
    fn an_own_relay_accepts_auto(_: ()) {
        let config = connect(&format!("relay = \"{OWN_RELAY}\"\nlocation = \"auto\"")).unwrap();
        assert_eq!(config.relay, RelayChoice::Own(OWN_RELAY.parse().unwrap()));
    }

    #[test_case("asia"; "unknown")]
    #[test_case("EU"; "uppercase")]
    fn unknown_locations_are_refused(value: &str) {
        assert!(toml::from_str::<ConnectFileConfig>(&format!("location = \"{value}\"")).is_err());
        assert_eq!(
            value.parse::<LocationChoice>(),
            Err(ConnectConfigError(INVALID_LOCATION.to_owned()))
        );
    }

    #[test_case(None ; "a_new_file")]
    #[test_case(Some(KEPT) ; "a_file_with_a_relay")]
    fn enabling_writes_the_global_config_and_keeps_the_rest(contents: Option<&str>) {
        let directory = TempDir::new().unwrap();
        let path = directory.path().join(CONFIG_FILE);
        if let Some(contents) = contents {
            fs::write(&path, contents).unwrap();
        }

        set_connect_enabled(&path, true).unwrap();
        set_connect_enabled(&path, false).unwrap();
        set_connect_enabled(&path, true).unwrap();

        let config = load_global_config(&path)
            .unwrap()
            .settings
            .into_config(false)
            .unwrap()
            .connect;
        assert!(config.enabled);
        if contents.is_some() {
            assert_eq!(config.relay, RelayChoice::Own(OWN_RELAY.parse().unwrap()));
            assert!(fs::read_to_string(&path).unwrap().contains("# keep this"));
        }
    }
}
