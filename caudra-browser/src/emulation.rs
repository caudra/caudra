//! What `emulate` sets on a tab the agent controls: a slower or offline network, a slower CPU and
//! a disabled cache. It belongs to the agent's hold of the tab, so the user taking the tab over,
//! the agent handing it to them, and the tab closing clear it in Chromium.

use std::sync::Arc;

use serde::{Deserialize, Serialize, Serializer};
use serde_json::{Value, json};

use crate::BrowserError;
use crate::cdp::Cdp;
use crate::tabs::Browser;

/// DevTools' Slow 3G: 500 kbps down and up at 80 %, and 400 ms of latency × 5.
const SLOW_3G: Throttle = Throttle {
    latency_ms: 2000.0,
    download_kbps: 400.0,
    upload_kbps: 400.0,
};
/// DevTools' Fast 3G: 1.6 Mbps down and 750 kbps up at 90 %, and 150 ms of latency × 3.75.
const FAST_3G: Throttle = Throttle {
    latency_ms: 562.5,
    download_kbps: 1440.0,
    upload_kbps: 675.0,
};
const UNTHROTTLED_NETWORK: &str = "none";
const BYTES_PER_KILOBIT: f64 = 125.0;
/// What `Network.emulateNetworkConditions` takes for a throughput it leaves alone.
const UNTHROTTLED_THROUGHPUT: f64 = -1.0;
const UNTHROTTLED_RATE: f64 = 1.0;
pub const MAX_CPU_RATE: f64 = 20.0;
pub const MAX_LATENCY_MS: f64 = 60_000.0;
const EMULATE_NETWORK: &str = "Network.emulateNetworkConditions";
const THROTTLE_CPU: &str = "Emulation.setCPUThrottlingRate";
const DISABLE_CACHE: &str = "Network.setCacheDisabled";
pub const BAD_NETWORK: &str = "network takes \"slow-3g\", \"fast-3g\", \"offline\", \"none\" or { latency_ms, download_kbps, upload_kbps }";
pub const BAD_THROTTLE: &str = "a network of your own takes latency_ms from 0 to 60000, and download_kbps and upload_kbps above 0";
pub const BAD_RATE: &str =
    "cpu takes how many times slower the CPU runs, from 1 to 20; 1 stops throttling";
pub const RESET_ALONE: &str = "reset clears every emulation, so it takes no network, cpu or cache";
pub const NOTHING_TO_EMULATE: &str = "emulate takes network, cpu, cache or reset: true";
/// What `emulate` tells the agent while it throttles the CPU.
pub const PROCESS_WIDE: &str = "CPU throttling slows the tab's whole renderer process, so other tabs that share the process slow down too";

/// A DevTools network preset.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Preset {
    #[serde(rename = "slow-3g")]
    Slow3g,
    #[serde(rename = "fast-3g")]
    Fast3g,
    #[serde(rename = "offline")]
    Offline,
}

/// A network of the agent's own, as `emulate` takes it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Throttle {
    pub latency_ms: f64,
    pub download_kbps: f64,
    pub upload_kbps: f64,
}

/// The network `emulate` sets: none, which stops throttling, a DevTools preset, or the agent's
/// own.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(try_from = "Value")]
pub enum NetworkSetting {
    Unthrottled,
    Preset(Preset),
    Custom(Throttle),
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Cache {
    #[default]
    Enabled,
    Disabled,
}

/// The network a tab emulates: offline, or throttled to the latency and throughputs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Conditions {
    /// The DevTools preset these are, `None` for the agent's own.
    pub preset: Option<Preset>,
    pub offline: bool,
    pub latency_ms: f64,
    pub download_kbps: f64,
    pub upload_kbps: f64,
}

/// What the agent emulates on a tab, as the tab list shows it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Emulation {
    pub network: Option<Conditions>,
    /// How many times slower the CPU runs, `None` when it is not throttled.
    pub cpu: Option<f64>,
    pub cache: Cache,
}

#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum EmulationError {
    #[error("{BAD_THROTTLE}")]
    Throttle,
    #[error("{BAD_RATE}")]
    Rate,
    #[error("{RESET_ALONE}")]
    ResetAlone,
    #[error("{NOTHING_TO_EMULATE}")]
    Nothing,
}

impl From<EmulationError> for BrowserError {
    fn from(error: EmulationError) -> Self {
        Self::Refused(error.to_string())
    }
}

/// What one `emulate` call changes, checked. A field it leaves out keeps its setting.
#[derive(Debug, Clone, PartialEq)]
pub enum Change {
    Reset,
    Set {
        network: Option<Option<Conditions>>,
        cpu: Option<Option<f64>>,
        cache: Option<Cache>,
    },
}

/// The CDP calls that bring a tab's registry session `session` from one emulation to another.
pub(crate) struct Calls {
    session: String,
    calls: Vec<(&'static str, Value)>,
}

impl TryFrom<Value> for NetworkSetting {
    type Error = String;

    fn try_from(value: Value) -> Result<Self, Self::Error> {
        let setting = match &value {
            Value::String(name) if name == UNTHROTTLED_NETWORK => return Ok(Self::Unthrottled),
            Value::String(_) => serde_json::from_value(value).map(Self::Preset),
            Value::Object(_) => serde_json::from_value(value).map(Self::Custom),
            _ => return Err(BAD_NETWORK.to_owned()),
        };
        setting.map_err(|error| format!("{BAD_NETWORK} ({error})"))
    }
}

impl Serialize for NetworkSetting {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Unthrottled => serializer.serialize_str(UNTHROTTLED_NETWORK),
            Self::Preset(preset) => preset.serialize(serializer),
            Self::Custom(throttle) => throttle.serialize(serializer),
        }
    }
}

impl NetworkSetting {
    fn conditions(self) -> Result<Option<Conditions>, EmulationError> {
        match self {
            Self::Unthrottled => Ok(None),
            Self::Preset(Preset::Offline) => Ok(Some(Conditions {
                preset: Some(Preset::Offline),
                offline: true,
                latency_ms: 0.0,
                download_kbps: 0.0,
                upload_kbps: 0.0,
            })),
            Self::Preset(preset @ Preset::Slow3g) => {
                Ok(Some(Conditions::throttled(Some(preset), SLOW_3G)))
            }
            Self::Preset(preset @ Preset::Fast3g) => {
                Ok(Some(Conditions::throttled(Some(preset), FAST_3G)))
            }
            Self::Custom(throttle) => {
                let latency = (0.0..=MAX_LATENCY_MS).contains(&throttle.latency_ms);
                let positive = |kbps: f64| kbps.is_finite() && kbps > 0.0;
                match latency && positive(throttle.download_kbps) && positive(throttle.upload_kbps)
                {
                    true => Ok(Some(Conditions::throttled(None, throttle))),
                    false => Err(EmulationError::Throttle),
                }
            }
        }
    }
}

impl Conditions {
    fn throttled(preset: Option<Preset>, throttle: Throttle) -> Self {
        Self {
            preset,
            offline: false,
            latency_ms: throttle.latency_ms,
            download_kbps: throttle.download_kbps,
            upload_kbps: throttle.upload_kbps,
        }
    }
}

impl Change {
    pub fn of(
        network: Option<NetworkSetting>,
        cpu: Option<f64>,
        cache: Option<Cache>,
        reset: bool,
    ) -> Result<Self, EmulationError> {
        let changes = network.is_some() || cpu.is_some() || cache.is_some();
        match (reset, changes) {
            (true, true) => Err(EmulationError::ResetAlone),
            (true, false) => Ok(Self::Reset),
            (false, false) => Err(EmulationError::Nothing),
            (false, true) => Ok(Self::Set {
                network: network.map(NetworkSetting::conditions).transpose()?,
                cpu: cpu.map(throttling_rate).transpose()?,
                cache,
            }),
        }
    }

    pub fn applied_to(&self, from: &Emulation) -> Emulation {
        match self {
            Self::Reset => Emulation::default(),
            Self::Set {
                network,
                cpu,
                cache,
            } => Emulation {
                network: network.clone().unwrap_or_else(|| from.network.clone()),
                cpu: cpu.unwrap_or(from.cpu),
                cache: cache.unwrap_or(from.cache),
            },
        }
    }
}

/// `rate` as Chromium throttles the CPU by it: `None` for 1, which does not.
fn throttling_rate(rate: f64) -> Result<Option<f64>, EmulationError> {
    match (UNTHROTTLED_RATE..=MAX_CPU_RATE).contains(&rate) {
        true => Ok(Some(rate).filter(|rate| *rate > UNTHROTTLED_RATE)),
        false => Err(EmulationError::Rate),
    }
}

impl Emulation {
    pub fn is_active(&self) -> bool {
        *self != Self::default()
    }

    /// The CDP calls that change what a tab emulates from this to `to`: one per setting that
    /// differs, so nothing the agent did not change reaches Chromium.
    pub fn calls_to(&self, to: &Self) -> Vec<(&'static str, Value)> {
        let mut calls = Vec::new();
        if self.network != to.network {
            let params = match &to.network {
                Some(network) => json!({
                    "offline": network.offline,
                    "latency": network.latency_ms,
                    "downloadThroughput": network.download_kbps * BYTES_PER_KILOBIT,
                    "uploadThroughput": network.upload_kbps * BYTES_PER_KILOBIT,
                }),
                None => json!({
                    "offline": false,
                    "latency": 0,
                    "downloadThroughput": UNTHROTTLED_THROUGHPUT,
                    "uploadThroughput": UNTHROTTLED_THROUGHPUT,
                }),
            };
            calls.push((EMULATE_NETWORK, params));
        }
        if self.cpu != to.cpu {
            calls.push((
                THROTTLE_CPU,
                json!({ "rate": to.cpu.unwrap_or(UNTHROTTLED_RATE) }),
            ));
        }
        if self.cache != to.cache {
            calls.push((
                DISABLE_CACHE,
                json!({ "cacheDisabled": to.cache == Cache::Disabled }),
            ));
        }
        calls
    }

    /// What `emulate` answers for tab `tab`, with [`PROCESS_WIDE`] while the CPU is throttled.
    pub(crate) fn answer(&self, tab: &str) -> Value {
        let network = self.network.as_ref().map(|network| {
            json!({
                "preset": network.preset,
                "offline": network.offline,
                "latency_ms": network.latency_ms,
                "download_kbps": network.download_kbps,
                "upload_kbps": network.upload_kbps,
            })
        });
        let mut answer = json!({
            "tab": tab,
            "network": network,
            "cpu": self.cpu,
            "cache": self.cache,
            "untrusted": true,
        });
        if self.cpu.is_some() {
            answer["note"] = json!(PROCESS_WIDE);
        }
        answer
    }
}

impl Calls {
    pub(crate) fn new(session: String, from: &Emulation, to: &Emulation) -> Self {
        Self {
            session,
            calls: from.calls_to(to),
        }
    }

    async fn run(&self, cdp: &Cdp) -> Result<(), BrowserError> {
        for (method, params) in &self.calls {
            cdp.call(method, params.clone(), Some(&self.session))
                .await?;
        }
        Ok(())
    }

    /// [`Self::run`], logging a failure, which the tab closing or the browser ending explain.
    pub(crate) async fn undo(&self, cdp: &Cdp) {
        if let Err(error) = self.run(cdp).await {
            tracing::debug!(%error, session = %self.session, "could not clear a tab's emulation");
        }
    }

    /// [`Self::undo`] on a task of its own, for a caller that cannot wait.
    pub(crate) fn undo_soon(self, cdp: &Arc<Cdp>) {
        if self.calls.is_empty() {
            return;
        }
        let cdp = Arc::clone(cdp);
        tokio::spawn(async move { self.undo(&cdp).await });
    }
}

impl Browser {
    /// Applies `change` to tab `id` for the agent of `session`, let use the tab after the user's
    /// `takeovers` takeovers of it, and answers with what the tab emulates then. Calls that fail
    /// are undone. Once the user took the tab over meanwhile, what this set is undone too and the
    /// call refused, as the takeover found nothing to clear yet.
    pub(crate) async fn emulate(
        &self,
        id: &str,
        session: Option<&str>,
        takeovers: u64,
        change: &Change,
    ) -> Result<Emulation, BrowserError> {
        let (registry_session, from) = self
            .with_tab(id, |tab| (tab.session.clone(), tab.emulation.clone()))
            .ok_or_else(|| BrowserError::NoTab(id.to_owned()))?;
        let to = change.applied_to(&from);
        let applying = Calls::new(registry_session.clone(), &from, &to);
        if let Err(error) = applying.run(&self.cdp).await {
            Calls::new(registry_session, &to, &from)
                .undo(&self.cdp)
                .await;
            return Err(error);
        }
        match self.keep_emulation(id, session, takeovers, to.clone()) {
            Ok(changed) => {
                if changed {
                    self.publish_tabs();
                }
                Ok(to)
            }
            Err(refusal) => {
                Calls::new(registry_session, &to, &Emulation::default())
                    .undo(&self.cdp)
                    .await;
                Err(refusal)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    fn network(value: Value) -> Result<Option<Conditions>, String> {
        let setting: NetworkSetting =
            serde_json::from_value(value).map_err(|error| error.to_string())?;
        setting.conditions().map_err(|error| error.to_string())
    }

    fn throttled(latency_ms: f64, download_kbps: f64, upload_kbps: f64) -> Conditions {
        Conditions {
            preset: None,
            offline: false,
            latency_ms,
            download_kbps,
            upload_kbps,
        }
    }

    #[test_case(json!("slow-3g"), Some(Conditions { preset: Some(Preset::Slow3g), ..throttled(2000.0, 400.0, 400.0) }) ; "slow_3g_is_devtools_slow_3g")]
    #[test_case(json!("fast-3g"), Some(Conditions { preset: Some(Preset::Fast3g), ..throttled(562.5, 1440.0, 675.0) }) ; "fast_3g_is_devtools_fast_3g")]
    #[test_case(json!("offline"), Some(Conditions { preset: Some(Preset::Offline), offline: true, ..throttled(0.0, 0.0, 0.0) }) ; "offline")]
    #[test_case(json!("none"), None ; "none_stops_throttling")]
    #[test_case(json!({ "latency_ms": 300, "download_kbps": 750, "upload_kbps": 250 }), Some(throttled(300.0, 750.0, 250.0)) ; "custom")]
    fn networks_parse_as_devtools_sets_them(value: Value, expected: Option<Conditions>) {
        assert_eq!(network(value), Ok(expected));
    }

    #[test_case(json!("4g") ; "unknown_preset")]
    #[test_case(json!(3) ; "a_number")]
    #[test_case(json!({ "latency_ms": 300, "download_kbps": 750 }) ; "custom_missing_upload")]
    #[test_case(json!({ "latency_ms": 300, "download_kbps": 750, "upload_kbps": 250, "jitter": 5 }) ; "custom_with_an_unknown_field")]
    fn unreadable_networks_say_what_network_takes(value: Value) {
        let refused = network(value).unwrap_err();
        assert!(refused.contains(BAD_NETWORK), "{refused}");
    }

    #[test_case(json!({ "latency_ms": -1, "download_kbps": 750, "upload_kbps": 250 }) ; "negative_latency")]
    #[test_case(json!({ "latency_ms": 60001, "download_kbps": 750, "upload_kbps": 250 }) ; "latency_past_a_minute")]
    #[test_case(json!({ "latency_ms": 300, "download_kbps": 0, "upload_kbps": 250 }) ; "no_download")]
    #[test_case(json!({ "latency_ms": 300, "download_kbps": 750, "upload_kbps": -5 }) ; "negative_upload")]
    fn custom_networks_out_of_range_are_refused(value: Value) {
        assert_eq!(network(value), Err(BAD_THROTTLE.to_owned()));
    }

    #[test_case(1.0, Ok(None) ; "one_stops_throttling")]
    #[test_case(4.0, Ok(Some(4.0)) ; "four")]
    #[test_case(20.0, Ok(Some(20.0)) ; "twenty")]
    #[test_case(0.5, Err(EmulationError::Rate) ; "faster_than_the_cpu")]
    #[test_case(20.5, Err(EmulationError::Rate) ; "past_twenty")]
    #[test_case(f64::NAN, Err(EmulationError::Rate) ; "not_a_number")]
    fn cpu_rates_run_from_one_to_twenty(rate: f64, expected: Result<Option<f64>, EmulationError>) {
        assert_eq!(throttling_rate(rate), expected);
    }

    #[test_case(None, None, None, true, Ok(Change::Reset) ; "reset")]
    #[test_case(None, Some(4.0), None, true, Err(EmulationError::ResetAlone) ; "reset_with_a_setting")]
    #[test_case(None, None, None, false, Err(EmulationError::Nothing) ; "nothing")]
    #[test_case(Some(NetworkSetting::Unthrottled), None, Some(Cache::Disabled), false, Ok(Change::Set { network: Some(None), cpu: None, cache: Some(Cache::Disabled) }) ; "set")]
    fn a_change_takes_settings_or_reset(
        network: Option<NetworkSetting>,
        cpu: Option<f64>,
        cache: Option<Cache>,
        reset: bool,
        expected: Result<Change, EmulationError>,
    ) {
        assert_eq!(Change::of(network, cpu, cache, reset), expected);
    }

    #[test]
    fn a_setting_left_out_keeps_its_value_and_reaches_no_call() {
        let from = Change::of(
            Some(NetworkSetting::Preset(Preset::Slow3g)),
            Some(4.0),
            None,
            false,
        )
        .unwrap()
        .applied_to(&Emulation::default());

        let to = Change::of(None, None, Some(Cache::Disabled), false)
            .unwrap()
            .applied_to(&from);

        assert_eq!((&to.network, to.cpu), (&from.network, from.cpu));
        assert_eq!(
            from.calls_to(&to),
            [(DISABLE_CACHE, json!({ "cacheDisabled": true }))]
        );
    }

    #[test]
    fn clearing_an_emulation_calls_only_what_it_set() {
        let emulated = Emulation {
            network: NetworkSetting::Preset(Preset::Offline)
                .conditions()
                .unwrap(),
            cpu: Some(4.0),
            cache: Cache::Enabled,
        };

        let calls = emulated.calls_to(&Change::Reset.applied_to(&emulated));

        assert_eq!(
            calls,
            [
                (
                    EMULATE_NETWORK,
                    json!({ "offline": false, "latency": 0, "downloadThroughput": UNTHROTTLED_THROUGHPUT, "uploadThroughput": UNTHROTTLED_THROUGHPUT })
                ),
                (THROTTLE_CPU, json!({ "rate": UNTHROTTLED_RATE })),
            ]
        );
    }

    #[test]
    fn slow_3g_throttles_in_bytes_per_second() {
        let slow = Emulation {
            network: NetworkSetting::Preset(Preset::Slow3g).conditions().unwrap(),
            ..Emulation::default()
        };

        let calls = Emulation::default().calls_to(&slow);

        assert_eq!(
            calls,
            [(
                EMULATE_NETWORK,
                json!({ "offline": false, "latency": 2000.0, "downloadThroughput": 50_000.0, "uploadThroughput": 50_000.0 })
            )]
        );
    }

    #[test_case(NetworkSetting::Unthrottled, json!("none") ; "none")]
    #[test_case(NetworkSetting::Preset(Preset::Fast3g), json!("fast-3g") ; "preset")]
    #[test_case(NetworkSetting::Custom(SLOW_3G), json!({ "latency_ms": 2000.0, "download_kbps": 400.0, "upload_kbps": 400.0 }) ; "custom")]
    fn networks_travel_as_the_agent_wrote_them(setting: NetworkSetting, written: Value) {
        assert_eq!(json!(setting), written);
        assert_eq!(
            serde_json::from_value::<NetworkSetting>(written).unwrap(),
            setting
        );
    }
}
