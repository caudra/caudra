use std::{io, time::Duration};

use super::internal::InternalEvent;
#[cfg(feature = "event-stream")]
use super::sys::Waker;

#[cfg(unix)]
pub(crate) mod unix;
#[cfg(windows)]
pub(crate) mod windows;

/// An interface for trying to read an `InternalEvent` within an optional `Duration`.
pub(crate) trait EventSource: Sync + Send {
    /// Tries to read an `InternalEvent` within the given duration.
    ///
    /// # Arguments
    ///
    /// * `timeout` - `None` block indefinitely until an event is available, `Some(duration)` blocks
    ///   for the given timeout
    ///
    /// Returns `Ok(None)` if there's no event available and timeout expires.
    fn try_read(&mut self, timeout: Option<Duration>) -> io::Result<Option<InternalEvent>>;

    fn set_program_status_query(&mut self, _enabled: bool) {}

    /// Whether replies the terminal writes into the input reach the parser
    /// rather than arriving as typed keys.
    fn reads_terminal_replies(&self) -> bool {
        true
    }

    #[cfg(unix)]
    fn set_graphics_query(&mut self, _enabled: bool) {}

    #[cfg(unix)]
    fn set_terminal_query(&mut self, _enabled: bool) {}

    /// Returns a `Waker` allowing to wake/force the `try_read` method to return `Ok(None)`.
    #[cfg(feature = "event-stream")]
    fn waker(&self) -> Waker;
}
