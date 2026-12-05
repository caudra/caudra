//! Apps in an agent process: the invocation service every session shares, the limits and network
//! policy `[apps]` sets, and the transport their requests go out on. The binary installs the
//! transport, so this crate needs no HTTP client of its own.

pub mod host;
pub mod skill;

use std::collections::HashMap;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, LazyLock, Mutex, PoisonError, RwLock};
use std::time::Duration;

use caudra_apps::{AppLimits, Apps, HostFailure, HttpAnswer, InvokeError, OutboundRequest};
use caudra_config::AppsConfig;
use caudra_storage::StateDir;
use caudra_storage::sessions::{SessionDatabase, SessionError};
use thiserror::Error;

/// A request on its way. Dropping it cancels the request.
pub type Sending = Pin<Box<dyn Future<Output = Result<HttpAnswer, HostFailure>> + Send>>;

/// Sends apps' requests once, without retries, following only same-origin redirects.
pub trait AppTransport: Send + Sync {
    /// Refuses loopback and private hosts unless `allow_private_network`.
    fn send(&self, request: OutboundRequest, allow_private_network: bool) -> Sending;
}

#[derive(Debug, Error)]
pub enum OpenError {
    #[error("the app database did not open: {0}")]
    Database(#[from] SessionError),
    #[error(transparent)]
    Apps(#[from] InvokeError),
}

#[derive(Clone, Default)]
struct Settings {
    config: AppsConfig,
    transport: Option<Arc<dyn AppTransport>>,
}

static SETTINGS: LazyLock<RwLock<Settings>> = LazyLock::new(RwLock::default);
static SHARED: LazyLock<Mutex<HashMap<PathBuf, Arc<Apps>>>> = LazyLock::new(Mutex::default);

/// Applies `[apps]` and the transport requests go out on, for calls that start from now.
pub fn configure(config: AppsConfig, transport: Option<Arc<dyn AppTransport>>) {
    *SETTINGS.write().unwrap_or_else(PoisonError::into_inner) = Settings { config, transport };
}

fn settings() -> Settings {
    SETTINGS
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}

/// The limits `config` sets on one call, the rest at their defaults.
pub fn limits(config: &AppsConfig) -> AppLimits {
    AppLimits {
        wall_time: Duration::from_secs(config.wall_time_secs.into()),
        memory_bytes: usize::try_from(config.memory_bytes()).unwrap_or(usize::MAX),
        host_calls: config.host_calls,
        state_bytes: config.state_bytes(),
        ..AppLimits::default()
    }
}

/// The invocation service of `state`, opened once per process and again when `[apps]` changes
/// its limits.
pub fn shared(state: &StateDir) -> Result<Arc<Apps>, OpenError> {
    let limits = limits(&settings().config);
    let mut shared = SHARED.lock().unwrap_or_else(PoisonError::into_inner);
    let key = state.path().to_path_buf();
    if let Some(apps) = shared.get(&key).filter(|apps| *apps.limits() == limits) {
        return Ok(Arc::clone(apps));
    }
    let database = Arc::new(Mutex::new(SessionDatabase::open_state(state)?));
    let apps = Arc::new(Apps::new(state, database, limits)?);
    shared.insert(key, Arc::clone(&apps));
    Ok(apps)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_config_keeps_the_engines_default_limits() {
        assert_eq!(limits(&AppsConfig::default()), AppLimits::default());
    }
}
