//! The sheet engine as the `caudra` binary runs it, with the allocator a release ships, where the
//! engine's own tests run it in their test binary.
#![cfg(debug_assertions)]

#[cfg(all(test, caudra_dev_dylib))]
extern crate dev_dylib;

use std::path::PathBuf;

use caudra_agent::code::sheet::engine::testing::{SHORT, created, set, slow};
#[cfg(any(target_os = "linux", target_os = "macos", windows))]
use caudra_agent::code::sheet::engine::testing::{SMALL, SMALL_MEBIBYTES, doubling};
use caudra_agent::code::sheet::engine::{Engine, LIMITS, Limits, Outcome};
use caudra_agent::code::sheet::{Book, SheetError};
use serde_json::json;
use test_case::test_case;

const BINARY: &str = env!("CARGO_BIN_EXE_caudra");
const PRODUCT: &str = "42";

fn engine(limits: Limits) -> Engine {
    Engine::Binary(PathBuf::from(BINARY), limits)
}

/// The binary's engine with its memory capped as macOS caps it, in mimalloc's arena with no data
/// limit, so that cap is proved where these tests run.
#[cfg(target_os = "linux")]
fn arena(limits: Limits) -> Engine {
    Engine::Arena(PathBuf::from(BINARY), limits)
}

#[test_case(engine(LIMITS) ; "as_this_system_caps_it")]
#[cfg_attr(target_os = "linux", test_case(arena(LIMITS) ; "as_macos_caps_it"))]
fn a_workbook_round_trips_through_the_binarys_engine(engine: Engine) {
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
    let opened = engine.open(&saved.unwrap(), false).unwrap();
    let xlsx = engine.save(&opened.encoded).unwrap();
    assert_eq!(Book::load(&xlsx).unwrap().shown(0, 2, 1), PRODUCT);
}

#[test]
fn a_workbook_computing_past_the_time_limit_is_refused() {
    assert_eq!(
        engine(SHORT).open(&slow(&created()), false).err(),
        Some(SheetError::TimeLimit(SHORT.time.as_secs()))
    );
}

#[cfg(any(target_os = "linux", target_os = "macos", windows))]
#[test_case(engine(SMALL) ; "as_this_system_caps_it")]
#[cfg_attr(target_os = "linux", test_case(arena(SMALL) ; "as_macos_caps_it"))]
fn a_workbook_computing_past_the_memory_cap_is_refused(engine: Engine) {
    assert_eq!(
        engine
            .call(set(doubling()), &created(), None, &|| false)
            .unwrap_err(),
        SheetError::MemoryLimit(SMALL_MEBIBYTES)
    );
}
