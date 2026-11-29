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
    /// Only a parse of included ranges.
    Ranged,
    Every,
}

/// Makes every later parse `fault` names, of any source holding `marker`, trap its instance.
pub fn inject(marker: &'static str, fault: Fault) {
    FAULTS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push((marker.as_bytes(), fault));
}

pub(crate) fn check(source: &[u8], incremental: bool, ranged: bool) -> Result<(), SyntaxError> {
    let faults = FAULTS.lock().unwrap_or_else(PoisonError::into_inner);
    let injected = faults.iter().any(|(marker, fault)| {
        let applies = match fault {
            Fault::Incremental => incremental,
            Fault::Ranged => ranged,
            Fault::Every => true,
        };
        applies && holds(source, marker)
    });
    if injected {
        return Err(SyntaxError::Trapped {
            kind: TrapKind::Other,
        });
    }
    Ok(())
}

/// Whether `marker` occurs in `source`, as an empty marker does in every source.
fn holds(source: &[u8], marker: &[u8]) -> bool {
    marker.is_empty() || source.windows(marker.len()).any(|window| window == marker)
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::holds;

    #[test_case(b"let marker = 1;", b"marker", true; "inside")]
    #[test_case(b"let x = 1;", b"marker", false; "absent")]
    #[test_case(b"let x = 1;", b"", true; "empty_marker")]
    #[test_case(b"", b"", true; "empty_marker_in_empty_source")]
    fn markers_are_found_without_panicking(source: &[u8], marker: &[u8], expected: bool) {
        assert_eq!(holds(source, marker), expected);
    }
}
