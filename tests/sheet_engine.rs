//! The sheet engine as the `caudra` binary runs it, with the allocator a release ships, where the
//! engine's own tests run it in their test binary.
#![cfg(debug_assertions)]

use std::path::PathBuf;

use caudra_agent::code::sheet::engine::testing::{SHORT, created, set, slow};
#[cfg(target_os = "linux")]
use caudra_agent::code::sheet::engine::testing::{SMALL, SMALL_MEBIBYTES, doubling};
use caudra_agent::code::sheet::engine::{Engine, LIMITS, Limits, Outcome};
use caudra_agent::code::sheet::{Book, SheetError};
use serde_json::json;

const BINARY: &str = env!("CARGO_BIN_EXE_caudra");
const PRODUCT: &str = "42";

fn engine(limits: Limits) -> Engine {
    Engine::Binary(PathBuf::from(BINARY), limits)
}

#[test]
fn a_workbook_round_trips_through_the_binarys_engine() {
    let engine = engine(LIMITS);
    let (called, saved) = engine
        .call(
            set(json!({"Q1!A1": 2, "Q1!A2": "=A1*21"})),
            &created(),
            None,
            &|| false,
        )
        .unwrap();
    assert!(
        matches!(called.outcome, Outcome::Edited(_)),
        "{:?}",
        called.outcome
    );
    let opened = engine.open(&saved.unwrap()).unwrap();
    let xlsx = engine.save(&opened.encoded).unwrap();
    assert_eq!(Book::load(&xlsx).unwrap().shown(0, 2, 1), PRODUCT);
}

#[test]
fn a_workbook_computing_past_the_time_limit_is_refused() {
    assert_eq!(
        engine(SHORT).open(&slow(&created())).err(),
        Some(SheetError::TimeLimit(SHORT.time.as_secs()))
    );
}

#[cfg(target_os = "linux")]
#[test]
fn a_workbook_computing_past_the_memory_cap_is_refused() {
    assert_eq!(
        engine(SMALL)
            .call(set(doubling()), &created(), None, &|| false)
            .unwrap_err(),
        SheetError::MemoryLimit(SMALL_MEBIBYTES)
    );
}
