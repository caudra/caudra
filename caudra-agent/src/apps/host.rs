//! What an app's tool reaches from an agent session: the system clock, the secrets the session's
//! shell commands receive, and requests through the installed transport under `[apps]`'s network
//! policy. A session's cancellation stops the call.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use caudra_apps::{AppHost, FailureKind, HostFailure, HttpAnswer, OutboundRequest, Secret};
use caudra_config::global_env_value;
use caudra_config::shell_env::ShellEnvConfig;
use futures_lite::future;
use smol::Task;
use workcell_js_runtime::StopHandle;

use super::{AppTransport, settings};
use crate::cancel::CancelToken;
use crate::secrets::SessionSecrets;

pub const UNSET_SECRET: &str = "is not set: save it with request_secret, or in /secrets";
pub const NO_TRANSPORT: &str = "HTTP is unavailable in this process";
pub const CANCELLED: &str = "the call was cancelled";

/// Where a session's secrets come from, in the order a name is looked up.
#[derive(Clone, Default)]
pub struct SecretSources {
    pub session: Option<SessionSecrets>,
    pub shell_env: ShellEnvConfig,
}

/// One call's host. Each call gets its own, and the session's cancellation stops the call
/// until the host is dropped.
pub struct AgentAppHost {
    secrets: SecretSources,
    transport: Option<Arc<dyn AppTransport>>,
    allow_private_network: bool,
    cancel: CancelToken,
    watcher: Mutex<Option<Task<()>>>,
}

impl AgentAppHost {
    pub fn new(secrets: SecretSources, cancel: CancelToken) -> Self {
        let settings = settings();
        Self {
            secrets,
            transport: settings.transport,
            allow_private_network: settings.config.allow_private_network,
            cancel,
            watcher: Mutex::default(),
        }
    }

    fn lookup(&self, name: &str) -> Option<String> {
        let session = self.secrets.session.as_ref().and_then(|secrets| {
            secrets
                .overlay()
                .into_iter()
                .find(|(variable, _)| variable == name)
                .and_then(|(_, value)| value.into_string().ok())
        });
        session
            .or_else(|| self.secrets.shell_env.set.get(name).cloned())
            .or_else(|| global_env_value(name).ok().flatten())
            .filter(|value| !value.is_empty())
    }
}

impl AppHost for AgentAppHost {
    fn now_ms(&self) -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| {
                u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
            })
    }

    fn secret(&self, name: &str) -> Result<Secret, HostFailure> {
        self.lookup(name)
            .map(Secret::new)
            .ok_or_else(|| HostFailure::new(FailureKind::Refused, format!("{name} {UNSET_SECRET}")))
    }

    fn send(&self, request: OutboundRequest) -> Result<HttpAnswer, HostFailure> {
        let Some(transport) = &self.transport else {
            return Err(HostFailure::new(FailureKind::Unavailable, NO_TRANSPORT));
        };
        let sending = transport.send(request, self.allow_private_network);
        let cancelled = async {
            self.cancel.cancelled().await;
            Err(HostFailure::new(FailureKind::Unavailable, CANCELLED))
        };
        smol::block_on(future::or(cancelled, sending))
    }

    fn watch(&self, stop: StopHandle) {
        let cancel = self.cancel.clone();
        let watcher = smol::spawn(async move {
            cancel.cancelled().await;
            stop.stop();
        });
        *self.watcher.lock().unwrap_or_else(PoisonError::into_inner) = Some(watcher);
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    const NAME: &str = "CAUDRA_TEST_APP_HOST_TOKEN";
    const CONFIGURED: &str = "from-shell-env";

    fn host(set: &[(&str, &str)]) -> AgentAppHost {
        let shell_env = ShellEnvConfig {
            set: set
                .iter()
                .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
                .collect::<BTreeMap<_, _>>(),
            ..ShellEnvConfig::default()
        };
        AgentAppHost::new(
            SecretSources {
                session: None,
                shell_env,
            },
            CancelToken::none(),
        )
    }

    #[test]
    fn a_secret_comes_from_the_shell_environment_config() {
        assert_eq!(
            host(&[(NAME, CONFIGURED)]).lookup(NAME).as_deref(),
            Some(CONFIGURED)
        );
    }

    #[test]
    fn an_unset_secret_is_refused_by_name() {
        let failure = host(&[]).secret(NAME).unwrap_err();
        assert_eq!(failure.kind, FailureKind::Refused);
        assert_eq!(failure.message, format!("{NAME} {UNSET_SECRET}"));
    }
}
