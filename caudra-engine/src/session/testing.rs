//! A session engine for tests: it keeps a running total, and stalls, panics, or allocates on
//! request. The `caudra` binary runs it as [`COMMAND`] in debug builds only.

use std::hint::black_box;
use std::process::{self, ExitCode};
use std::thread;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use super::{Answered, PARENT_VARIABLE, SessionEngine};
use crate::frame::{Layout, MAGIC_START};
use crate::process::ORPHANED_EXIT;
use crate::{EngineError, Limits, MEBIBYTE, Slots, Spec};

/// The hidden subcommand that runs the engine.
pub const COMMAND: &str = "__session-test-engine";
pub const LIMITS: Limits = Limits {
    time: Duration::from_secs(30),
    memory: 1024 * MEBIBYTE,
};
pub const PANICKED: &str = "the test session engine panicked";
/// The variable that names the process an engine expects for its parent.
pub const PARENT: &str = PARENT_VARIABLE;
/// The exit code of an engine whose parent is not the process that asked.
pub const ORPHANED: i32 = ORPHANED_EXIT;
const STACK_BYTES: usize = 8 * 1024 * 1024;
const MAX_ENGINES: usize = 4;
const MAGIC: [u8; 4] = [MAGIC_START, b'S', b'E', b'S'];
const MAX_HEAD_BYTES: usize = 64 * 1024;
const MAX_FRAME_BYTES: usize = 1024 * 1024;
const MAX_PARTS: u8 = 1;

static SLOTS: Slots = Slots::new(MAX_ENGINES);

/// Loads a starting total and adds to it.
pub struct Counter;

#[derive(Debug, Serialize, Deserialize)]
pub enum Request {
    Add(i64),
    /// The engine's process ID.
    Pid,
    /// Gives back the parts it was sent.
    Echo,
    /// Never answers.
    Stall,
    Panic,
    /// Allocates and fills this many bytes.
    Grow(usize),
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Answer {
    Total(i64),
    Pid(u32),
    Echoed,
    Grown,
}

#[derive(Clone, Debug, Error, PartialEq, Eq, Serialize, Deserialize)]
#[error("{0}")]
pub struct Refused(pub String);

impl From<EngineError> for Refused {
    fn from(error: EngineError) -> Self {
        Self(error.to_string())
    }
}

impl SessionEngine for Counter {
    type Load = i64;
    type Request = Request;
    type Answer = Answer;
    type Error = Refused;
    type State = i64;

    const SPEC: Spec = Spec {
        command: COMMAND,
        name: "the test session engine",
        thread: "session-test-engine",
        limits: LIMITS,
        stack_bytes: STACK_BYTES,
        environment: &[],
        slots: &SLOTS,
        frame: Layout {
            magic: MAGIC,
            max_head_bytes: MAX_HEAD_BYTES,
            max_frame_bytes: MAX_FRAME_BYTES,
            max_parts: MAX_PARTS,
        },
        panicked: PANICKED,
    };

    fn load(start: i64, _: Vec<Vec<u8>>) -> Result<i64, Refused> {
        Ok(start)
    }

    fn handle(
        total: &mut i64,
        request: Request,
        parts: Vec<Vec<u8>>,
        _: Duration,
    ) -> Answered<Self> {
        match request {
            Request::Add(added) => {
                *total += added;
                Ok((Answer::Total(*total), Vec::new()))
            }
            Request::Pid => Ok((Answer::Pid(process::id()), Vec::new())),
            Request::Echo => Ok((Answer::Echoed, parts)),
            Request::Stall => loop {
                thread::park();
            },
            Request::Panic => panic!("{PANICKED}"),
            Request::Grow(bytes) => {
                black_box(vec![1_u8; bytes]);
                Ok((Answer::Grown, Vec::new()))
            }
        }
    }
}

/// Runs the engine to its end when this process was started as one.
pub fn run_if_asked() -> Option<ExitCode> {
    super::run_if_asked::<Counter>()
}
