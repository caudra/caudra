//! Input waiting for the terminal, in the order clients sent it, and what
//! the holder took and wrote of each source, so a client that sends an
//! input again, as after a restart, never has it written twice.

use std::collections::VecDeque;
use std::io::{self, ErrorKind, Write};

use crate::protocol::InputMark;

/// Input waiting for the terminal beyond which a client is dropped: one
/// that waits for each input's `Written` never sends this much.
pub(crate) const MAX_PENDING_INPUT: usize = 1024 * 1024;
/// Sources whose marks the holder keeps, the oldest forgotten first.
const MAX_SOURCES: usize = 64;

/// The client sent more input than may wait for the terminal.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct TooMuch;

struct Pending {
    source: String,
    seq: u64,
    /// Empty for an input taken before, which is only answered.
    bytes: Vec<u8>,
    written: usize,
}

#[derive(Default)]
pub(crate) struct Inputs {
    pending: VecDeque<Pending>,
    pending_bytes: usize,
    marks: VecDeque<InputMark>,
}

impl Inputs {
    /// Queues input `seq` of `source`, or only its answer when it was taken
    /// before.
    pub(crate) fn take(&mut self, source: String, seq: u64, bytes: Vec<u8>) -> Result<(), TooMuch> {
        let taken_before = self.mark(&source).is_some_and(|mark| mark.accepted >= seq);
        let bytes = if taken_before { Vec::new() } else { bytes };
        if self.pending_bytes + bytes.len() > MAX_PENDING_INPUT {
            return Err(TooMuch);
        }
        if !taken_before {
            self.mark_mut(&source).accepted = seq;
        }
        self.pending_bytes += bytes.len();
        self.pending.push_back(Pending {
            source,
            seq,
            bytes,
            written: 0,
        });
        Ok(())
    }

    /// Whether input waits for room in the terminal.
    pub(crate) fn waiting(&self) -> bool {
        self.pending_bytes > 0
    }

    /// Writes what waits to `terminal` until it has no room, and tells
    /// `done` of each input written whole, in order.
    pub(crate) fn write(
        &mut self,
        mut terminal: impl Write,
        mut done: impl FnMut(&str, u64),
    ) -> io::Result<()> {
        loop {
            while let Some(finished) = self
                .pending
                .pop_front_if(|front| front.written == front.bytes.len())
            {
                let mark = self.mark_mut(&finished.source);
                mark.written = mark.written.max(finished.seq);
                done(&finished.source, finished.seq);
            }
            let Some(front) = self.pending.front_mut() else {
                return Ok(());
            };
            match terminal.write(&front.bytes[front.written..]) {
                Ok(0) => return Err(ErrorKind::WriteZero.into()),
                Ok(written) => {
                    front.written += written;
                    self.pending_bytes -= written;
                }
                Err(error) if error.kind() == ErrorKind::WouldBlock => return Ok(()),
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
    }

    /// Forgets the input waiting, which the terminal refused.
    pub(crate) fn clear(&mut self) {
        self.pending.clear();
        self.pending_bytes = 0;
    }

    pub(crate) fn marks(&self) -> Vec<InputMark> {
        self.marks.iter().cloned().collect()
    }

    fn mark(&self, source: &str) -> Option<&InputMark> {
        self.marks.iter().find(|mark| mark.source == source)
    }

    fn mark_mut(&mut self, source: &str) -> &mut InputMark {
        let index = match self.marks.iter().position(|mark| mark.source == source) {
            Some(index) => index,
            None => {
                if self.marks.len() == MAX_SOURCES {
                    self.marks.pop_front();
                }
                self.marks.push_back(InputMark {
                    source: source.to_owned(),
                    accepted: 0,
                    written: 0,
                });
                self.marks.len() - 1
            }
        };
        &mut self.marks[index]
    }
}

#[cfg(test)]
mod tests {
    use std::io::{self, ErrorKind, Write};

    use super::{Inputs, MAX_PENDING_INPUT, TooMuch};
    use crate::protocol::InputMark;

    const PAGE: &str = "page";

    /// A terminal with room for `room` bytes.
    struct Terminal {
        room: usize,
        got: Vec<u8>,
    }

    impl Write for Terminal {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            if self.room == 0 {
                return Err(ErrorKind::WouldBlock.into());
            }
            let taken = bytes.len().min(self.room);
            self.room -= taken;
            self.got.extend_from_slice(&bytes[..taken]);
            Ok(taken)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn written(inputs: &mut Inputs, terminal: &mut Terminal) -> Vec<u64> {
        let mut done = Vec::new();
        inputs.write(terminal, |_, seq| done.push(seq)).unwrap();
        done
    }

    #[test]
    fn input_taken_before_is_answered_without_writing_it_again() {
        let mut inputs = Inputs::default();
        let mut terminal = Terminal {
            room: usize::MAX,
            got: Vec::new(),
        };
        inputs.take(PAGE.into(), 1, b"ls\n".to_vec()).unwrap();
        inputs.take(PAGE.into(), 1, b"ls\n".to_vec()).unwrap();

        assert_eq!(written(&mut inputs, &mut terminal), [1, 1]);
        assert_eq!(terminal.got, b"ls\n");
        assert_eq!(
            inputs.marks(),
            [InputMark {
                source: PAGE.into(),
                accepted: 1,
                written: 1
            }]
        );
    }

    #[test]
    fn input_the_terminal_has_no_room_for_waits_and_is_answered_once_written() {
        let mut inputs = Inputs::default();
        let mut terminal = Terminal {
            room: 2,
            got: Vec::new(),
        };
        inputs.take(PAGE.into(), 1, b"abc".to_vec()).unwrap();

        assert!(written(&mut inputs, &mut terminal).is_empty());
        assert!(inputs.waiting());
        assert_eq!(inputs.marks()[0].written, 0);
        terminal.room = 1;
        assert_eq!(written(&mut inputs, &mut terminal), [1]);
        assert!(!inputs.waiting());
    }

    #[test]
    fn input_past_the_bound_is_refused() {
        let mut inputs = Inputs::default();
        inputs
            .take(PAGE.into(), 1, vec![0; MAX_PENDING_INPUT])
            .unwrap();

        assert_eq!(inputs.take(PAGE.into(), 2, vec![0]), Err(TooMuch));
        assert_eq!(inputs.marks()[0].accepted, 1);
    }
}
