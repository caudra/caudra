use std::sync::{Arc, LazyLock, Mutex, Weak};

use caudra_storage::id::CaudraId;

type Capability = dyn Fn() -> bool + Send + Sync;
static HOSTS: LazyLock<Mutex<Vec<Host>>> = LazyLock::new(Mutex::default);

struct Host {
    session: CaudraId,
    capability: Weak<Capability>,
}

/// Keeps a session's render capability registered for its host's lifetime.
pub struct RenderHost {
    _capability: Arc<Capability>,
}

impl RenderHost {
    pub fn new(session: CaudraId, available: impl Fn() -> bool + Send + Sync + 'static) -> Self {
        let capability: Arc<Capability> = Arc::new(available);
        let mut hosts = HOSTS.lock().unwrap_or_else(|error| error.into_inner());
        hosts.retain(|host| host.capability.strong_count() > 0);
        hosts.push(Host {
            session,
            capability: Arc::downgrade(&capability),
        });
        Self {
            _capability: capability,
        }
    }
}

pub fn available(session: CaudraId) -> bool {
    let hosts: Vec<_> = HOSTS
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .iter()
        .filter(|host| host.session == session)
        .filter_map(|host| host.capability.upgrade())
        .collect();
    hosts.iter().any(|host| host())
}
