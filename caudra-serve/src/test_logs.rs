//! One process-wide log subscriber for the tests that read what the server
//! logs. The server logs from its own runtime's threads, which a scoped
//! dispatcher never reaches, so the subscriber is global and installed once,
//! and each test reads only what was logged while its [`LogCapture`] lived.

use std::sync::{Mutex, MutexGuard, Once, PoisonError};

use tracing::Level;
use tracing_subscriber::fmt::MakeWriter;

static LOGS: Mutex<Vec<u8>> = Mutex::new(Vec::new());
static CAPTURING: Mutex<()> = Mutex::new(());
static INSTALLED: Once = Once::new();

/// What the process logged since [`capture_logs`] returned it. Captures run
/// one at a time, so another capturing test never writes into this one.
pub(crate) struct LogCapture {
    _turn: MutexGuard<'static, ()>,
    start: usize,
}

pub(crate) fn capture_logs() -> LogCapture {
    INSTALLED.call_once(|| {
        let _ = tracing::subscriber::set_global_default(
            tracing_subscriber::fmt()
                .with_max_level(Level::TRACE)
                .with_ansi(false)
                .with_writer(|| LOGS.make_writer())
                .finish(),
        );
    });
    let turn = CAPTURING.lock().unwrap_or_else(PoisonError::into_inner);
    LogCapture {
        _turn: turn,
        start: logs().len(),
    }
}

impl LogCapture {
    pub(crate) fn text(&self) -> String {
        String::from_utf8_lossy(&logs()[self.start..]).into_owned()
    }
}

fn logs() -> MutexGuard<'static, Vec<u8>> {
    LOGS.lock().unwrap_or_else(PoisonError::into_inner)
}
