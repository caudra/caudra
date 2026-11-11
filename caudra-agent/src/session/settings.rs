use std::sync::Arc;

use arc_swap::ArcSwapOption;

use super::control::SessionSettings;
use crate::prompt::profile::SystemPromptProfile;

/// Where a host leaves [`SessionSettings`] for one session, which adopts the
/// latest when its next turn starts, and the profile the session builds from.
#[derive(Clone, Default)]
pub struct LiveSettings {
    pending: Arc<ArcSwapOption<SessionSettings>>,
    adopted: Arc<ArcSwapOption<SystemPromptProfile>>,
}

impl LiveSettings {
    pub fn publish(&self, settings: SessionSettings) {
        self.pending.store(Some(Arc::new(settings)));
    }

    pub fn take(&self) -> Option<SessionSettings> {
        self.pending.swap(None).map(Arc::unwrap_or_clone)
    }

    /// Notes the profile the session's turns build from now.
    pub(crate) fn adopt_profile(&self, profile: Option<&Arc<SystemPromptProfile>>) {
        self.adopted.store(profile.cloned());
    }

    /// The profile the session's next turn builds from: the one it adopted, as the settings
    /// published since read it.
    pub fn profile(&self) -> Option<Arc<SystemPromptProfile>> {
        let mut profile = self.adopted.load_full();
        if let Some(pending) = self.pending.load().as_deref() {
            pending.prompt_profiles.refresh(&mut profile);
        }
        profile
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
