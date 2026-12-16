//! What an agent's `computer` calls do with a terminal inside a computer: type into it, read what
//! it printed after a cursor, read its screen, and resize it. A terminal on this machine is
//! refused, as the agent's own shell already reaches this machine.

use std::sync::Arc;

use tokio::task;
use tokio_tungstenite::tungstenite::Bytes;

use super::screen::Screen;
use super::{
    Input, Inside, MAX_INPUT_BYTES, Terminal, TerminalId, TerminalRefusal, TerminalSize, Terminals,
    lock,
};

/// The input source an agent's keys come from, kept apart from every page's.
const AGENT_CLIENT: &str = "agent";

/// What a terminal printed from `from` on, as the ring holds it.
pub(crate) struct Printed {
    pub bytes: Vec<u8>,
    pub from: u64,
    pub exited: bool,
    /// The ring dropped output between the cursor and `from`, so `bytes` may start inside a
    /// character or an escape sequence.
    pub cut: bool,
}

/// A terminal's screen as text, and its size.
pub(crate) struct Shown {
    pub text: String,
    pub cols: u16,
    pub rows: u16,
    pub exited: bool,
}

/// The computer a terminal runs inside, and its size.
pub(crate) struct Placed {
    pub computer: Inside,
    pub cols: u16,
    pub rows: u16,
}

impl From<u64> for TerminalId {
    fn from(id: u64) -> Self {
        Self(id)
    }
}

impl Terminals {
    fn in_computer(&self, id: TerminalId) -> Result<Arc<Terminal>, TerminalRefusal> {
        let terminal = self.get(id)?;
        match terminal.computer {
            Some(_) => Ok(terminal),
            None => Err(TerminalRefusal::NotInComputer(id)),
        }
    }

    pub(crate) fn placed(&self, id: TerminalId) -> Result<Placed, TerminalRefusal> {
        let terminal = self.get(id)?;
        let computer = terminal
            .computer
            .clone()
            .ok_or(TerminalRefusal::NotInComputer(id))?;
        let size = &terminal.shared.screen().size;
        Ok(Placed {
            computer,
            cols: size.cols,
            rows: size.rows,
        })
    }

    /// Queues `keys` for the terminal's shell, behind what pages typed before.
    pub(crate) async fn type_keys(
        &self,
        id: TerminalId,
        keys: Vec<u8>,
    ) -> Result<(), TerminalRefusal> {
        if keys.len() > MAX_INPUT_BYTES {
            return Err(TerminalRefusal::InputTooLarge);
        }
        let terminal = self.in_computer(id)?;
        let queue = lock(&terminal.input)
            .clone()
            .ok_or(TerminalRefusal::Closed(id))?;
        let source = terminal.sources.source(AGENT_CLIENT);
        let input = Input {
            bytes: Bytes::from(keys),
            seq: source.next(),
            source,
        };
        queue
            .send(input)
            .await
            .map_err(|_| TerminalRefusal::Closed(id))
    }

    /// What the terminal printed after `cursor`, or all the ring holds without one, at most the
    /// newest `max_bytes` of it.
    pub(crate) fn printed(
        &self,
        id: TerminalId,
        cursor: Option<u64>,
        max_bytes: usize,
    ) -> Result<Printed, TerminalRefusal> {
        let terminal = self.in_computer(id)?;
        let output = terminal.shared.output();
        let (start, end) = (output.ring.start_offset(), output.ring.end_offset());
        let from = cursor
            .unwrap_or(start)
            .clamp(start, end)
            .max(end.saturating_sub(max_bytes as u64));
        let mut bytes = Vec::new();
        output.ring.copy(
            from,
            usize::try_from(end - from).unwrap_or(max_bytes),
            &mut bytes,
        );
        Ok(Printed {
            bytes,
            from,
            exited: output.exited,
            cut: from > cursor.unwrap_or_default(),
        })
    }

    /// The screen a page shows, or one drawn now from what the ring holds when no page shows it.
    /// The drawing runs off the async workers, with no lock held.
    pub(crate) async fn shown(&self, id: TerminalId) -> Result<Shown, TerminalRefusal> {
        let terminal = self.in_computer(id)?;
        let shared = &terminal.shared;
        let (size, pixels) = {
            let drawing = shared.screen();
            if let Some(drawn) = &drawing.drawn {
                return Ok(Shown {
                    text: drawn.screen.text(),
                    cols: drawing.size.cols,
                    rows: drawing.size.rows,
                    exited: shared.exited(),
                });
            }
            (drawing.size, drawing.pixels.clone())
        };
        let (held, exited) = {
            let output = shared.output();
            let ring = &output.ring;
            let start = output.boundaries.start(ring.start_offset());
            let mut held = start.restore;
            let len = usize::try_from(ring.end_offset() - start.at).unwrap_or_default();
            ring.copy(start.at, len, &mut held);
            (held, output.exited)
        };
        let text = task::spawn_blocking(move || {
            let mut screen = Screen::new(size.rows, size.cols, pixels);
            screen.feed(&held);
            screen.text()
        })
        .await?;
        Ok(Shown {
            text,
            cols: size.cols,
            rows: size.rows,
            exited,
        })
    }

    pub(crate) async fn resize_in_computer(
        &self,
        id: TerminalId,
        cols: u16,
        rows: u16,
    ) -> Result<(), TerminalRefusal> {
        let terminal = self.in_computer(id)?;
        let pixels = terminal.shared.screen().pixels.clone();
        task::spawn_blocking(move || terminal.resize(&TerminalSize { cols, rows, pixels })).await?
    }

    pub(crate) async fn close_in_computer(
        self: Arc<Self>,
        id: TerminalId,
    ) -> Result<(), TerminalRefusal> {
        self.in_computer(id)?;
        task::spawn_blocking(move || self.close(id)).await?
    }
}
