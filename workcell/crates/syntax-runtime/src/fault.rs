//! Traps that tests of other crates inject, so they can check how a caller recovers from a guest
//! instance that died. Debug builds only.

use std::sync::{Mutex, PoisonError};

use crate::error::{SyntaxError, TrapKind};

static FAULTS: Mutex<Vec<(&'static [u8], Fault)>> = Mutex::new(Vec::new());

/// Which parses of a source holding the marker trap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fault {
    /// Only a reparse against a kept tree.
    Incremental,
    Every,
}

/// Makes every later parse `fault` names, of any source holding `marker`, trap its instance.
pub fn inject(marker: &'static str, fault: Fault) {
    FAULTS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push((marker.as_bytes(), fault));
}

pub(crate) fn check(source: &[u8], incremental: bool) -> Result<(), SyntaxError> {
    let faults = FAULTS.lock().unwrap_or_else(PoisonError::into_inner);
    let injected = faults.iter().any(|(marker, fault)| {
        (incremental || *fault == Fault::Every)
            && source.windows(marker.len()).any(|window| window == *marker)
    });
    if injected {
        return Err(SyntaxError::Trapped {
            kind: TrapKind::Other,
        });
    }
    Ok(())
}
