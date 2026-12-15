//! A terminal socket's control messages beside output: the page's hello and
//! pings, which of its inputs the shell got, and when the echo of each had
//! time to come back, so the page can tell a missing echo from a late one.

use std::collections::VecDeque;
use std::future;
use std::iter;
use std::mem;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, watch};
use tokio::time;

use super::open::{OpenFeed, OpenRefused, OpenTarget};

/// Pages a terminal remembers the inputs of, so a page that reconnects
/// resends only what the shell did not get.
const MAX_SOURCES: usize = 64;
/// The longest id a page names itself by.
pub(super) const MAX_CLIENT_ID: usize = 64;
/// How long after the shell got an input its echo has to show before the
/// page may count it missing, as mosh waits.
pub(super) const ECHO_DELAY: Duration = Duration::from_millis(50);
/// Written inputs a socket keeps waiting out [`ECHO_DELAY`]. Past it the
/// oldest goes, since a later echo ack covers it.
const MAX_WAITING_ECHOES: usize = 64;
/// Pings a socket answers ahead of its output before it drops more.
pub(super) const QUEUED_PONGS: usize = 8;

/// A control message from a page.
#[derive(Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) enum PageControl {
    /// The first message of every socket.
    Hello(Hello),
    /// The page's clock, which the server sends straight back.
    Ping(f64),
    /// A sync socket's page drew this frame and every one before it.
    Ack(u32),
}

/// What a socket sends its page.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(super) enum Mode {
    /// The terminal's output, byte for byte.
    Raw,
    /// Frames of the terminal's screen, as fast as the page draws them.
    Sync,
}

#[derive(Debug, Deserialize, PartialEq)]
pub(super) struct Hello {
    /// The page's id, the same across its sockets to one terminal.
    pub client: String,
    /// The number of the first input this socket carries. Each input after
    /// it counts one more.
    pub seq: u64,
    /// The output to replay from, `-1` or none for output from now on.
    pub cursor: Option<i64>,
    pub mode: Mode,
}

/// What the server tells a page beside output.
#[derive(Clone, Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub(super) enum Notice {
    /// The last input the shell got.
    InputAck(u64),
    /// Every output the shell wrote within [`ECHO_DELAY`] of getting this
    /// input went to the page before this notice.
    EchoAck(u64),
    Pong(f64),
    /// A program in the terminal asked the page to open this file.
    Open(OpenTarget),
    OpenRefused(OpenRefused),
}

/// When the shell got one page's input.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Written {
    pub seq: u64,
    pub at: Instant,
}

/// One page's inputs to a terminal, across its sockets.
pub(super) struct InputSource {
    /// The page's id, by which a holder keeps what it took of its inputs.
    #[cfg(unix)]
    client: String,
    /// The highest input handed to the shell's queue.
    queued: AtomicU64,
    written: watch::Sender<Written>,
}

impl InputSource {
    fn new(#[cfg_attr(windows, expect(unused_variables))] client: &str) -> Self {
        Self {
            #[cfg(unix)]
            client: client.to_owned(),
            queued: AtomicU64::new(0),
            written: watch::Sender::new(Written {
                seq: 0,
                at: Instant::now(),
            }),
        }
    }

    /// Whether input `seq` comes after every one queued before, as a resend
    /// of one the shell already has does not. It counts as queued from now.
    pub(super) fn admit(&self, seq: u64) -> bool {
        self.queued.fetch_max(seq, Ordering::SeqCst) < seq
    }

    /// The number of an input that follows every one queued before, for a source that never
    /// resends, which counts as queued from now.
    #[cfg(target_os = "linux")]
    pub(super) fn next(&self) -> u64 {
        self.queued.fetch_add(1, Ordering::SeqCst) + 1
    }

    #[cfg(unix)]
    pub(super) fn client(&self) -> &str {
        &self.client
    }

    /// The newest input the shell got.
    #[cfg(all(unix, test))]
    pub(super) fn written(&self) -> u64 {
        self.written.borrow().seq
    }

    pub(super) fn wrote(&self, seq: u64) {
        self.written.send_replace(Written {
            seq,
            at: Instant::now(),
        });
    }

    fn subscribe(&self) -> watch::Receiver<Written> {
        let mut written = self.written.subscribe();
        written.mark_changed();
        written
    }
}

/// The pages a terminal took input from, the one heard from last at the end.
#[derive(Default)]
pub(super) struct InputSources(Mutex<VecDeque<(String, Arc<InputSource>)>>);

impl InputSources {
    pub(super) fn source(&self, client: &str) -> Arc<InputSource> {
        let mut known = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let source = match known.iter().position(|(id, _)| id == client) {
            Some(index) => known.remove(index).map(|(_, source)| source),
            None => None,
        }
        .unwrap_or_else(|| Arc::new(InputSource::new(client)));
        if known.len() == MAX_SOURCES {
            known.pop_front();
        }
        known.push_back((client.to_owned(), Arc::clone(&source)));
        source
    }

    /// The page named `client`, unless the terminal never heard from it or
    /// forgot it.
    #[cfg(unix)]
    pub(super) fn get(&self, client: &str) -> Option<Arc<InputSource>> {
        let known = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        known
            .iter()
            .find(|(id, _)| id == client)
            .map(|(_, source)| Arc::clone(source))
    }

    /// Takes what a holder says it took and wrote of `client`'s inputs, so
    /// an input the page sends again after a restart is not written twice.
    #[cfg(unix)]
    pub(super) fn seed(&self, client: &str, accepted: u64, written: u64) {
        let source = self.source(client);
        source.queued.fetch_max(accepted, Ordering::SeqCst);
        if written > source.written.borrow().seq {
            source.wrote(written);
        }
    }
}

/// Inputs the shell got, each until its echo had [`ECHO_DELAY`] to show, and
/// then the newest of them until the page has the output written by then.
#[derive(Default)]
struct Echoes {
    waiting: VecDeque<Written>,
    /// An input whose echo had its time, and where the output ended then.
    closed: Option<(u64, u64)>,
}

impl Echoes {
    fn wrote(&mut self, written: Written) {
        if self.waiting.len() == MAX_WAITING_ECHOES {
            self.waiting.pop_front();
        }
        self.waiting.push_back(written);
    }

    /// The input whose echo the page can judge now that it has the output
    /// up to `cursor`, and the shell's output ends at `end`.
    fn due(&mut self, now: Instant, cursor: u64, end: u64) -> Option<u64> {
        while let Some(written) = self
            .waiting
            .front()
            .filter(|written| written.at + ECHO_DELAY <= now)
        {
            self.closed = Some((written.seq, end));
            self.waiting.pop_front();
        }
        let (seq, _) = self.closed.filter(|&(_, until)| cursor >= until)?;
        self.closed = None;
        Some(seq)
    }

    fn deadline(&self) -> Option<Instant> {
        self.waiting.front().map(|written| written.at + ECHO_DELAY)
    }
}

/// A socket's side of its page's inputs, for the half
/// that sends output.
pub(super) struct PageLink {
    written: watch::Receiver<Written>,
    echoes: Echoes,
    pongs: mpsc::Receiver<f64>,
    /// Pings [`Self::wake`] took off `pongs` for [`Self::due`] to answer.
    heard: Vec<f64>,
    /// [`Self::wake`] saw `written` change, which marks it seen.
    fresh: bool,
    opens: OpenFeed,
    /// The open [`Self::wake`] took off `opens` for [`Self::due`] to tell.
    opened: Option<Notice>,
}

impl PageLink {
    pub(super) fn new(source: &InputSource, pongs: mpsc::Receiver<f64>, opens: OpenFeed) -> Self {
        Self {
            written: source.subscribe(),
            echoes: Echoes::default(),
            pongs,
            heard: Vec::new(),
            fresh: false,
            opens,
            opened: None,
        }
    }

    /// What to tell the page at `now`, before the output past `cursor`, of
    /// output that ends at `end`.
    pub(super) fn due(&mut self, now: Instant, cursor: u64, end: u64) -> Vec<Notice> {
        let mut notices: Vec<Notice> = self.heard.drain(..).map(Notice::Pong).collect();
        while let Ok(clock) = self.pongs.try_recv() {
            notices.push(Notice::Pong(clock));
        }
        if mem::take(&mut self.fresh) | self.written.has_changed().unwrap_or(false) {
            let written = *self.written.borrow_and_update();
            notices.push(Notice::InputAck(written.seq));
            self.echoes.wrote(written);
        }
        notices.extend(self.echoes.due(now, cursor, end).map(Notice::EchoAck));
        notices.extend(self.opened.take());
        notices.extend(iter::from_fn(|| self.opens.try_next()));
        notices
    }

    /// Returns once [`Self::due`] may have more to say.
    pub(super) async fn wake(&mut self) {
        let deadline = self.echoes.deadline();
        tokio::select! {
            changed = self.written.changed() => match changed {
                Ok(()) => self.fresh = true,
                Err(_) => future::pending().await,
            },
            Some(clock) = self.pongs.recv() => self.heard.push(clock),
            opened = self.opens.next(), if self.opened.is_none() => self.opened = Some(opened),
            () = async {
                match deadline {
                    Some(deadline) => time::sleep_until(deadline.into()).await,
                    None => future::pending().await,
                }
            } => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use test_case::test_case;

    use super::*;
    use crate::terminal::open::Opens;

    const CLIENT: &str = "page-1";
    const OUTPUT_THEN: u64 = 100;
    const CLOCK: f64 = 12.5;

    fn written(seq: u64, at: Instant) -> Written {
        Written { seq, at }
    }

    #[test]
    fn an_input_counts_once_however_often_it_is_resent() {
        let source = InputSources::default().source(CLIENT);

        let admitted: Vec<bool> = [1, 2, 1, 2, 3].map(|seq| source.admit(seq)).into();

        assert_eq!(admitted, [true, true, false, false, true]);
    }

    #[cfg(unix)]
    #[test]
    fn a_page_a_holder_took_inputs_of_admits_only_later_ones() {
        let sources = InputSources::default();
        sources.seed(CLIENT, 3, 2);
        let source = sources.source(CLIENT);

        let admitted: Vec<bool> = [2, 3, 4].map(|seq| source.admit(seq)).into();

        assert_eq!(admitted, [false, false, true]);
        assert_eq!(source.written.borrow().seq, 2);
    }

    #[test]
    fn a_page_keeps_its_inputs_until_more_pages_than_kept_typed_since() {
        let sources = InputSources::default();
        sources.source(CLIENT).admit(1);
        let kept = !sources.source(CLIENT).admit(1);
        for other in 0..MAX_SOURCES {
            sources.source(&other.to_string());
        }

        assert!(kept);
        assert!(sources.source(CLIENT).admit(1));
    }

    #[test]
    fn an_echo_is_judged_once_its_delay_passed_and_the_output_then_went_out() {
        let start = Instant::now();
        let mut echoes = Echoes::default();
        echoes.wrote(written(1, start));

        let early = echoes.due(start, OUTPUT_THEN, OUTPUT_THEN);
        let unsent = echoes.due(start + ECHO_DELAY, OUTPUT_THEN - 1, OUTPUT_THEN);
        let later_output = echoes.due(start + ECHO_DELAY, OUTPUT_THEN - 1, OUTPUT_THEN + 1);
        let sent = echoes.due(start + ECHO_DELAY, OUTPUT_THEN, OUTPUT_THEN + 1);
        let again = echoes.due(start + ECHO_DELAY, OUTPUT_THEN, OUTPUT_THEN + 1);

        assert_eq!(
            [early, unsent, later_output, sent, again],
            [None, None, None, Some(1), None]
        );
    }

    #[test]
    fn echoes_whose_delay_passed_together_are_judged_as_the_newest() {
        let start = Instant::now();
        let mut echoes = Echoes::default();
        echoes.wrote(written(1, start));
        echoes.wrote(written(2, start + ECHO_DELAY / 2));
        echoes.wrote(written(3, start + ECHO_DELAY * 2));

        let due = echoes.due(start + ECHO_DELAY * 3 / 2, 0, 0);

        assert_eq!(
            (due, echoes.deadline()),
            (Some(2), Some(start + ECHO_DELAY * 3))
        );
    }

    #[test]
    fn a_link_acks_the_last_written_input_once_and_answers_pings() {
        let source = InputSource::new(CLIENT);
        let (pongs, heard) = mpsc::channel(QUEUED_PONGS);
        let mut link = PageLink::new(&source, heard, Arc::new(Opens::new()).attach(CLIENT));
        source.wrote(1);
        source.wrote(2);
        pongs.try_send(CLOCK).unwrap();
        let now = Instant::now();

        let first = link.due(now, 0, 0);
        let second = link.due(now, 0, 0);

        assert_eq!(first, [Notice::Pong(CLOCK), Notice::InputAck(2)]);
        assert_eq!(second, []);
    }

    #[test_case(json!({"hello": {"client": CLIENT, "seq": 4, "cursor": -1, "mode": "raw"}}), Some(PageControl::Hello(Hello { client: CLIENT.to_owned(), seq: 4, cursor: Some(-1), mode: Mode::Raw })) ; "hello")]
    #[test_case(json!({"hello": {"client": CLIENT, "seq": 1, "mode": "sync"}}), Some(PageControl::Hello(Hello { client: CLIENT.to_owned(), seq: 1, cursor: None, mode: Mode::Sync })) ; "sync_hello_without_cursor")]
    #[test_case(json!({"hello": {"client": CLIENT, "seq": 1, "cursor": 0}}), None ; "hello_without_mode")]
    #[test_case(json!({"hello": {"client": CLIENT, "seq": 1, "cursor": 0, "mode": "fast"}}), None ; "hello_with_unknown_mode")]
    #[test_case(json!({"ping": CLOCK}), Some(PageControl::Ping(CLOCK)) ; "ping")]
    #[test_case(json!({"ack": 3}), Some(PageControl::Ack(3)) ; "ack")]
    #[test_case(json!({"resize": [80, 24]}), None ; "unknown")]
    fn page_control_reads(control: serde_json::Value, read: Option<PageControl>) {
        assert_eq!(serde_json::from_value(control).ok(), read);
    }

    #[test]
    fn notices_read_as_the_page_expects() {
        let notices = [Notice::InputAck(3), Notice::EchoAck(2), Notice::Pong(CLOCK)]
            .map(|notice| serde_json::to_value(notice).unwrap());

        assert_eq!(
            notices,
            [
                json!({"inputAck": 3}),
                json!({"echoAck": 2}),
                json!({"pong": CLOCK})
            ]
        );
    }
}
