use std::{io, time::Duration};

use mio::{Events, Interest, Poll, Token, unix::SourceFd};
use signal_hook_mio::v1_0::Signals;

#[cfg(feature = "event-stream")]
use crate::event::sys::Waker;
use crate::event::{
    Event, internal::InternalEvent, source::EventSource, sys::parse::Parser, timeout::PollTimeout,
};
use crate::terminal::sys::file_descriptor::{FileDesc, tty_fd};

// Tokens to identify file descriptor
const TTY_TOKEN: Token = Token(0);
const SIGNAL_TOKEN: Token = Token(1);
#[cfg(feature = "event-stream")]
const WAKE_TOKEN: Token = Token(2);

// I (@zrzka) wasn't able to read more than 1_022 bytes when testing
// reading on macOS/Linux -> we don't need bigger buffer and 1k of bytes
// is enough.
const TTY_BUFFER_SIZE: usize = 1_024;

pub(crate) struct UnixInternalEventSource {
    poll: Poll,
    events: Events,
    parser: Parser,
    tty_buffer: [u8; TTY_BUFFER_SIZE],
    tty_fd: FileDesc<'static>,
    signals: Signals,
    resized: bool,
    #[cfg(feature = "event-stream")]
    waker: Waker,
}

impl UnixInternalEventSource {
    pub fn new() -> io::Result<Self> {
        UnixInternalEventSource::from_file_descriptor(tty_fd()?)
    }

    pub(crate) fn from_file_descriptor(input_fd: FileDesc<'static>) -> io::Result<Self> {
        let poll = Poll::new()?;
        let registry = poll.registry();

        let tty_raw_fd = input_fd.raw_fd();
        let mut tty_ev = SourceFd(&tty_raw_fd);
        registry.register(&mut tty_ev, TTY_TOKEN, Interest::READABLE)?;

        let mut signals = Signals::new([signal_hook::consts::SIGWINCH])?;
        registry.register(&mut signals, SIGNAL_TOKEN, Interest::READABLE)?;

        #[cfg(feature = "event-stream")]
        let waker = Waker::new(registry, WAKE_TOKEN)?;

        Ok(UnixInternalEventSource {
            poll,
            events: Events::with_capacity(3),
            parser: Parser::default(),
            tty_buffer: [0u8; TTY_BUFFER_SIZE],
            tty_fd: input_fd,
            signals,
            resized: false,
            #[cfg(feature = "event-stream")]
            waker,
        })
    }

    fn take_resize(&mut self) -> io::Result<Option<InternalEvent>> {
        if !std::mem::take(&mut self.resized) {
            return Ok(None);
        }
        // TODO Should we remove tput?
        //
        // This can take a really long time, because terminal::size can
        // launch new process (tput) and then it parses its output. It's
        // not a really long time from the absolute time point of view, but
        // it's a really long time from an async executor's point of view.
        let (columns, rows) = crate::terminal::size()?;
        Ok(Some(InternalEvent::Event(Event::Resize(columns, rows))))
    }
}

impl EventSource for UnixInternalEventSource {
    fn set_terminal_query(&mut self, enabled: bool) {
        self.parser.set_terminal_query(enabled);
    }

    fn set_program_status_query(&mut self, enabled: bool) {
        self.parser.set_program_status_query(enabled);
    }

    fn set_graphics_query(&mut self, enabled: bool) {
        self.parser.set_graphics_query(enabled);
    }

    fn try_read(&mut self, timeout: Option<Duration>) -> io::Result<Option<InternalEvent>> {
        if let Some(event) = self.parser.next() {
            return Ok(Some(event));
        }
        if let Some(event) = self.take_resize()? {
            return Ok(Some(event));
        }

        let timeout = PollTimeout::new(timeout);

        loop {
            if let Err(e) = self.poll.poll(
                &mut self.events,
                self.parser.poll_timeout(timeout.leftover()),
            ) {
                // Mio will throw an interrupted error in case of cursor position retrieval. We need to retry until it succeeds.
                // Previous versions of Mio (< 0.7) would automatically retry the poll call if it was interrupted (if EINTR was returned).
                // https://docs.rs/mio/0.7.0/mio/struct.Poll.html#notes
                if e.kind() == io::ErrorKind::Interrupted {
                    if timeout.elapsed() {
                        return Ok(None);
                    }
                    continue;
                } else {
                    return Err(e);
                }
            };

            if self.events.is_empty() {
                if let Some(event) = self.parser.next() {
                    return Ok(Some(event));
                }
                if timeout.elapsed() {
                    return Ok(None);
                }
                continue;
            }

            // Mio reports each source once until it is ready again, so every source of
            // this batch must be handled before an event is returned.
            let mut readable = false;
            for token in self.events.iter().map(|x| x.token()) {
                match token {
                    TTY_TOKEN => readable = true,
                    SIGNAL_TOKEN => {
                        self.resized |= self
                            .signals
                            .pending()
                            .any(|signal| signal == signal_hook::consts::SIGWINCH)
                    }
                    #[cfg(feature = "event-stream")]
                    WAKE_TOKEN => {
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::Interrupted,
                            "Poll operation was woken up by `Waker::wake`",
                        ));
                    }
                    _ => unreachable!("Synchronize Evented handle registration & token handling"),
                }
            }

            while readable {
                match self.tty_fd.read(&mut self.tty_buffer) {
                    Ok(0) => return Ok(None),
                    Ok(read_count) => self.parser.advance(
                        &self.tty_buffer[..read_count],
                        read_count == TTY_BUFFER_SIZE,
                    ),
                    // No more data to read at the moment. We will receive another event
                    // once more data is available to read.
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => {
                        if timeout.elapsed() {
                            return Ok(None);
                        }
                        continue;
                    }
                    Err(e) => return Err(e),
                }

                if let Some(event) = self.parser.next() {
                    return Ok(Some(event));
                }
                if timeout.elapsed() {
                    return Ok(None);
                }
            }

            if let Some(event) = self.take_resize()? {
                return Ok(Some(event));
            }

            // Processing above can take some time, check if timeout expired
            if timeout.elapsed() {
                return Ok(None);
            }
        }
    }

    #[cfg(feature = "event-stream")]
    fn waker(&self) -> Waker {
        self.waker.clone()
    }
}

#[cfg(test)]
mod tests {
    #[cfg(feature = "libc")]
    use std::os::fd::IntoRawFd;
    use std::{io::Write, os::unix::net::UnixStream, time::Duration};

    use super::{FileDesc, SIGNAL_TOKEN, UnixInternalEventSource};
    use crate::event::{Event, KeyCode, internal::InternalEvent, source::EventSource};
    use signal_hook::consts::SIGWINCH;
    use test_case::test_case;

    const SIGNAL_TIMEOUT: Duration = Duration::from_secs(1);
    const TYPED: u8 = b'a';
    const LOST_INPUT: &str = "a key typed as the terminal resizes must be read";
    const LOST_RESIZE: &str = "a resize as a key is typed must be read";

    fn source() -> (UnixInternalEventSource, UnixStream) {
        let (input, writer) = UnixStream::pair().unwrap();
        input.set_nonblocking(true).unwrap();
        #[cfg(feature = "libc")]
        let input = FileDesc::new(input.into_raw_fd(), true);
        #[cfg(not(feature = "libc"))]
        let input = FileDesc::Owned(input.into());
        (
            UnixInternalEventSource::from_file_descriptor(input).unwrap(),
            writer,
        )
    }

    #[test_case(true; "resize_first")]
    #[test_case(false; "key_first")]
    #[serial_test::serial]
    fn a_key_and_a_resize_that_arrive_together_are_both_read(resize_first: bool) {
        let (mut source, mut writer) = source();
        if resize_first {
            signal_hook::low_level::raise(SIGWINCH).unwrap();
        }
        writer.write_all(&[TYPED]).unwrap();
        if !resize_first {
            signal_hook::low_level::raise(SIGWINCH).unwrap();
        }

        let read = [(); 2].map(|()| source.try_read(Some(SIGNAL_TIMEOUT)).unwrap());

        assert!(
            read.contains(&Some(InternalEvent::Event(Event::Key(
                KeyCode::Char(char::from(TYPED)).into()
            )))),
            "{LOST_INPUT}: {read:?}"
        );
        assert!(
            read.iter()
                .any(|event| matches!(event, Some(InternalEvent::Event(Event::Resize(..))))),
            "{LOST_RESIZE}: {read:?}"
        );
    }

    #[test]
    #[serial_test::serial]
    fn resize_signal_wakes_mio_and_is_drained_once() {
        let (mut source, _writer) = source();

        signal_hook::low_level::raise(SIGWINCH).unwrap();
        source
            .poll
            .poll(&mut source.events, Some(SIGNAL_TIMEOUT))
            .unwrap();
        assert!(
            source
                .events
                .iter()
                .any(|event| event.token() == SIGNAL_TOKEN)
        );
        assert_eq!(source.signals.pending().collect::<Vec<_>>(), [SIGWINCH]);
        assert!(source.signals.pending().next().is_none());
    }
}
