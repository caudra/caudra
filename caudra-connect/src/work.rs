//! Proof of work for registering a new device key: find a counter for which
//! `SHA-256(nonce ‖ public key ‖ counter)` starts with `bits` zero bits. The nonce is the
//! challenge's text as sent, the public key its 32 raw bytes, and the counter 8 bytes big-endian.

use std::sync::atomic::{AtomicBool, Ordering};

use ring::digest::{Context, SHA256};

use crate::key::PublicKey;

/// More bits than this would take a laptop longer than anyone waits, so a device refuses them.
pub const MAX_WORK_BITS: u8 = 32;
/// The longest challenge nonce either side accepts.
pub const MAX_NONCE_CHARS: usize = 256;
/// Counters tried between checks for cancellation.
const BATCH: u64 = 1 << 16;

/// Whether `counter` carries `bits` of work for `nonce` and `public_key`.
pub fn verify(nonce: &str, public_key: &PublicKey, counter: u64, bits: u8) -> bool {
    zero_bits(&prefix(nonce, public_key), counter) >= u32::from(bits)
}

/// The first counter carrying `bits` of work, or `None` once `cancel` is set or the counters run
/// out. Blocks the thread; run it off the async runtime.
pub fn solve(nonce: &str, public_key: &PublicKey, bits: u8, cancel: &AtomicBool) -> Option<u64> {
    let prefix = prefix(nonce, public_key);
    let mut start = 0_u64;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        let end = start.checked_add(BATCH)?;
        if let Some(counter) =
            (start..end).find(|&counter| zero_bits(&prefix, counter) >= u32::from(bits))
        {
            return Some(counter);
        }
        start = end;
    }
}

fn prefix(nonce: &str, public_key: &PublicKey) -> Context {
    let mut context = Context::new(&SHA256);
    context.update(nonce.as_bytes());
    context.update(public_key.as_bytes());
    context
}

fn zero_bits(prefix: &Context, counter: u64) -> u32 {
    let mut context = prefix.clone();
    context.update(&counter.to_be_bytes());
    let digest = context.finish();
    let mut bits = 0;
    for byte in digest.as_ref() {
        bits += byte.leading_zeros();
        if *byte != 0 {
            break;
        }
    }
    bits
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicBool;

    use test_case::test_case;

    use super::{solve, verify};
    use crate::key::{PublicKey, tests::golden_key};

    const NONCE: &str = "bm9uY2U";
    const OTHER_NONCE: &str = "b3RoZXI";
    const OTHER_PUBLIC_KEY: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
    const BITS: u8 = 12;

    #[test]
    fn solved_counter_verifies_for_its_nonce_and_key_only() {
        let key = golden_key().public_key();
        let other = PublicKey::parse(OTHER_PUBLIC_KEY).unwrap();
        let counter = solve(NONCE, &key, BITS, &AtomicBool::new(false)).unwrap();
        assert!(verify(NONCE, &key, counter, BITS));
        assert!(!verify(OTHER_NONCE, &key, counter, BITS));
        assert!(!verify(NONCE, &other, counter, BITS));
    }

    #[test_case(0 ; "no_work")]
    #[test_case(BITS ; "some_work")]
    fn first_solution_is_the_smallest_counter(bits: u8) {
        let key = golden_key().public_key();
        let counter = solve(NONCE, &key, bits, &AtomicBool::new(false)).unwrap();
        assert!((0..counter).all(|smaller| !verify(NONCE, &key, smaller, bits)));
    }

    #[test]
    fn cancelled_solve_gives_up() {
        let key = golden_key().public_key();
        assert_eq!(solve(NONCE, &key, u8::MAX, &AtomicBool::new(true)), None);
    }
}
