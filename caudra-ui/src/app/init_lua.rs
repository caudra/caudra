//! `/init-lua`: whether the project `init.lua` runs, and the only way to
//! trust its exact files or revoke that trust. Granting takes a command the
//! user typed, never one a plugin ran through `caudra.api.run_command`.

use caudra_lua::UntrustedInit;
use caudra_storage::init_lua_trust;

use super::{App, ExitRequest, subcommand};
use crate::components::Action;
use crate::components::command::words::{REVOKE_ARG, TRUST_ARG};

const INIT_LUA_USAGE: &str = "Usage: /init-lua [trust|revoke]";
const UNTRUSTED_PREFIX: &str = "Project init.lua did not run: these exact files are not trusted";
const UNTRUSTED_ADVICE: &str =
    "Read .caudra/init.lua, .caudra/lua/ and .caudra/plugin.toml, then run /init-lua trust";
const NOTHING_WAITS: &str =
    "No project init.lua here is waiting for trust. /init-lua revoke stops trusting one";
const TYPED_ONLY: &str = "Only /init-lua trust typed in the composer can trust project Lua";
const TRUST_FAILED: &str = "Could not trust the project init.lua";
const NOTHING_TO_REVOKE: &str = "This project's init.lua was not trusted";
const REVOKE_FAILED: &str = "Could not revoke trust in the project init.lua";
const NOT_LOCAL: &str = "A remote workspace runs no project init.lua";
/// Enough of a digest for the user to tell two versions apart.
const SHORT_DIGEST_LEN: usize = 12;

impl App {
    /// The project `init.lua` startup skipped, when it belongs to the
    /// directory this tab works in.
    pub(super) fn untrusted_init_lua_here(&self) -> Option<&UntrustedInit> {
        let here = self.local_directory()?;
        self.untrusted_init_lua
            .as_ref()
            .filter(|untrusted| untrusted.project == here)
    }

    pub(super) fn init_lua_status(&self) -> String {
        match self.untrusted_init_lua_here() {
            Some(untrusted) => format!(
                "{UNTRUSTED_PREFIX} (sha256 {}). {UNTRUSTED_ADVICE}",
                &untrusted.digest[..SHORT_DIGEST_LEN]
            ),
            None => NOTHING_WAITS.to_owned(),
        }
    }

    /// `depth` is the `caudra.api.run_command` hop count, 0 when typed.
    pub(super) fn init_lua_command(&mut self, args: &str, depth: u8) -> Vec<Action> {
        match subcommand(args) {
            (word, "") if word.is_empty() => {
                let status = self.init_lua_status();
                self.flash(status);
                Vec::new()
            }
            (word, "") if word == TRUST_ARG && depth > 0 => self.flash_usage(TYPED_ONLY),
            (word, "") if word == TRUST_ARG => self.trust_init_lua(),
            (word, "") if word == REVOKE_ARG => self.revoke_init_lua(),
            _ => self.flash_usage(INIT_LUA_USAGE),
        }
    }

    /// Trusts the files startup checked, not whatever is on disk now, and
    /// reloads so they run. Files changed since then fail the check again.
    fn trust_init_lua(&mut self) -> Vec<Action> {
        let Some(untrusted) = self.untrusted_init_lua_here().cloned() else {
            return self.flash_usage(NOTHING_WAITS);
        };
        match init_lua_trust::trust(&self.storage, &untrusted.project, &untrusted.digest) {
            Ok(()) => self.quit_with(ExitRequest::Reload),
            Err(error) => {
                self.flash(format!("{TRUST_FAILED}: {error}"));
                Vec::new()
            }
        }
    }

    fn revoke_init_lua(&mut self) -> Vec<Action> {
        let Some(project) = self.local_directory() else {
            return self.flash_usage(NOT_LOCAL);
        };
        match init_lua_trust::revoke(&self.storage, &project) {
            Ok(true) => self.quit_with(ExitRequest::Reload),
            Ok(false) => self.flash_usage(NOTHING_TO_REVOKE),
            Err(error) => {
                self.flash(format!("{REVOKE_FAILED}: {error}"));
                Vec::new()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;
    use crate::app::tests::tempdir_app;

    const DIGEST: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    /// An app whose startup skipped an untrusted project `init.lua` in its
    /// own directory.
    fn skipped_app() -> (TempDir, App, UntrustedInit) {
        let (temp, _, _, mut app) = tempdir_app();
        let project = app.local_directory().unwrap();
        let untrusted = UntrustedInit {
            path: project.join(".caudra/init.lua"),
            project,
            digest: DIGEST.to_owned(),
        };
        app.untrusted_init_lua = Some(untrusted.clone());
        (temp, app, untrusted)
    }

    fn is_trusted(app: &App, untrusted: &UntrustedInit) -> bool {
        init_lua_trust::is_trusted(&app.storage, &untrusted.project, &untrusted.digest).unwrap()
    }

    #[test]
    fn typed_trust_grants_the_skipped_digest_and_reloads() {
        let (_temp, mut app, untrusted) = skipped_app();

        let actions = app.init_lua_command(TRUST_ARG, 0);

        assert!(is_trusted(&app, &untrusted));
        assert!(matches!(actions.as_slice(), [Action::ManualExit]));
        assert!(matches!(app.exit_request, ExitRequest::Reload));
    }

    #[test_case(1; "a_plugin_command")]
    #[test_case(2; "a_nested_plugin_command")]
    fn a_plugin_cannot_grant_trust(depth: u8) {
        let (_temp, mut app, untrusted) = skipped_app();

        assert!(app.init_lua_command(TRUST_ARG, depth).is_empty());

        assert!(!is_trusted(&app, &untrusted), "{TYPED_ONLY}");
    }

    #[test]
    fn revoking_ends_trust_and_reloads() {
        let (_temp, mut app, untrusted) = skipped_app();
        app.init_lua_command(TRUST_ARG, 0);
        app.clear_exit_request();

        let actions = app.init_lua_command(REVOKE_ARG, 0);

        assert!(!is_trusted(&app, &untrusted));
        assert!(matches!(actions.as_slice(), [Action::ManualExit]));
        assert!(app.init_lua_command(REVOKE_ARG, 0).is_empty());
    }

    #[test]
    fn the_status_names_the_skipped_version() {
        let (_temp, mut app, _) = skipped_app();

        let status = app.init_lua_status();
        app.untrusted_init_lua = None;

        assert!(status.starts_with(UNTRUSTED_PREFIX), "{status}");
        assert!(status.contains(&DIGEST[..SHORT_DIGEST_LEN]), "{status}");
        assert_eq!(app.init_lua_status(), NOTHING_WAITS);
    }
}
