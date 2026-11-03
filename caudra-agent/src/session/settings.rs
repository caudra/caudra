use std::sync::Arc;

use arc_swap::ArcSwapOption;

use super::control::SessionSettings;

/// Where a host leaves [`SessionSettings`] for one session, which adopts the
/// latest when its next turn starts.
#[derive(Clone, Default)]
pub struct LiveSettings(Arc<ArcSwapOption<SessionSettings>>);

impl LiveSettings {
    pub fn publish(&self, settings: SessionSettings) {
        self.0.store(Some(Arc::new(settings)));
    }

    pub fn take(&self) -> Option<SessionSettings> {
        self.0.swap(None).map(Arc::unwrap_or_clone)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use crate::AgentConfig;

    use super::{LiveSettings, SessionSettings};

    const OLDER_LIMIT: usize = 1_000;
    const NEWER_LIMIT: usize = 2_000;

    fn settings(max_output_lines: usize) -> SessionSettings {
        SessionSettings {
            config: AgentConfig {
                max_output_lines,
                ..AgentConfig::default()
            },
            prompt_profiles: Arc::default(),
            mcp: None,
        }
    }

    #[test]
    fn the_latest_publication_is_adopted_once() {
        let live = LiveSettings::default();
        live.publish(settings(OLDER_LIMIT));
        live.publish(settings(NEWER_LIMIT));

        let adopted = live.take().unwrap();

        assert_eq!(adopted.config.max_output_lines, NEWER_LIMIT);
        assert!(live.take().is_none());
    }
}
