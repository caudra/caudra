//! `/web`: opens the web UI of this state directory's server off the loop.

use std::sync::Arc;

use caudra_storage::id::SessionId;
use flume::{Receiver, Sender};
use tracing::info;

use super::EventLoop;
use crate::components::{DisplayMessage, DisplayRole};

pub(super) const NO_WEB: &str = "This TUI cannot open the web UI";
pub(super) const OPENING_WEB: &str = "Opening the web UI…";
pub(super) const STILL_OPENING_WEB: &str = "Still opening the web UI";

/// Opens the web UI of this state directory's server, starting one where none runs, and blocks
/// until it answers. Says what happened in the words the transcript shows, or why it failed.
pub type WebOpener = Arc<dyn Fn() -> Result<String, String> + Send + Sync>;

/// What an opening said, for the tab of the session that asked.
pub(super) struct WebOpened {
    session: SessionId,
    said: Result<String, String>,
}

pub(super) struct Web {
    opener: Option<WebOpener>,
    /// An opening is on its way, which a second `/web` waits for rather than starting a server
    /// of its own.
    opening: bool,
    opened_tx: Sender<WebOpened>,
    pub(super) opened: Receiver<WebOpened>,
}

impl Web {
    pub(super) fn new(opener: Option<WebOpener>) -> Self {
        let (opened_tx, opened) = flume::unbounded();
        Self {
            opener,
            opening: false,
            opened_tx,
            opened,
        }
    }
}

impl EventLoop<'_> {
    pub(super) fn open_web(&mut self, index: usize) {
        let web = &mut self.ctx.web;
        let app = &mut self.sessions[index].app;
        if web.opening {
            return app.flash(STILL_OPENING_WEB.into());
        }
        let Some(opener) = web.opener.clone() else {
            return app.flash(NO_WEB.into());
        };
        web.opening = true;
        app.flash(OPENING_WEB.into());
        let session = self.sessions[index].id();
        let opened = web.opened_tx.clone();
        info!(%session, "opening the web UI");
        smol::spawn(async move {
            let said = smol::unblock(move || opener()).await;
            let _ = opened.send(WebOpened { session, said });
        })
        .detach();
    }

    /// Says in the asking tab, or the focused one once it closed, what the opening did.
    pub(super) fn land_web(&mut self, WebOpened { session, said }: WebOpened) {
        self.ctx.web.opening = false;
        let index = self.position(session).unwrap_or(self.focused);
        let row = match said {
            Ok(text) => DisplayMessage::new(DisplayRole::Notice, text),
            Err(error) => DisplayMessage::new(DisplayRole::Error, error),
        };
        self.sessions[index].app.main_chat().push(row);
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use test_case::test_case;

    use super::*;
    use crate::components::Action;
    use crate::event_loop::config_reload::tests::tab_roots_only;
    use crate::event_loop::tests::{
        drive_while, idle_runtime_with_context, quiet_event_loop, undrawn_terminal,
    };

    const OPENED: &str = "Opened the web UI";
    const FAILED: &str = "caudra serve did not start";

    fn with_loop(opener: Option<WebOpener>, run: impl FnOnce(&mut EventLoop<'_>)) {
        let (runtime, mut ctx) = idle_runtime_with_context();
        ctx.web = Web::new(opener);
        let reload = tab_roots_only(&PathBuf::from(&runtime.app.state.session.cwd));
        let mut terminal = undrawn_terminal();
        let mut event_loop = quiet_event_loop(&mut terminal, vec![runtime], ctx, reload);
        run(&mut event_loop);
    }

    fn last_row(event_loop: &mut EventLoop<'_>) -> Option<(DisplayRole, String)> {
        let chat = event_loop.sessions[0].app.main_chat();
        chat.message_count()
            .checked_sub(1)
            .and_then(|last| chat.message_at(last))
            .map(|row| (row.role.clone(), row.text.clone()))
    }

    #[test_case(Ok(OPENED.to_owned()), DisplayRole::Notice, OPENED ; "opened")]
    #[test_case(Err(FAILED.to_owned()), DisplayRole::Error, FAILED ; "failed")]
    fn the_tab_that_asked_shows_what_the_opening_said(
        said: Result<String, String>,
        role: DisplayRole,
        text: &str,
    ) {
        let opener: WebOpener = Arc::new(move || said.clone());
        with_loop(Some(opener), |event_loop| {
            event_loop.dispatch(0, vec![Action::OpenWeb]);
            assert_eq!(
                event_loop.sessions[0].app.status_bar.flash_text(),
                Some(OPENING_WEB)
            );
            drive_while(event_loop, |event_loop| event_loop.ctx.web.opening);

            assert_eq!(last_row(event_loop), Some((role, text.to_owned())));
        });
    }

    #[test]
    fn without_an_opener_the_tab_says_so() {
        with_loop(None, |event_loop| {
            event_loop.dispatch(0, vec![Action::OpenWeb]);

            assert_eq!(
                event_loop.sessions[0].app.status_bar.flash_text(),
                Some(NO_WEB)
            );
            assert!(!event_loop.ctx.web.opening);
        });
    }
}
