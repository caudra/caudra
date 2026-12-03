//! The engines' framework, [`caudra_engine`], where this crate's engines name it. This crate's own
//! tests run every engine's jobs in their own process.

pub use caudra_engine::{
    EngineError, EngineProcess, Limits, MEBIBYTE, Response, Slot, Slots, Spec, frame, process,
    run_if_asked, session,
};
#[cfg(debug_assertions)]
pub use caudra_engine::{run_in_process, testing};

/// Whether this process runs every engine's jobs itself: in this crate's own tests, and in a test
/// that said so.
pub fn in_process() -> bool {
    cfg!(all(test, debug_assertions)) || caudra_engine::in_process()
}
