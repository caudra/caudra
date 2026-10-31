//! The value rule every host reply follows: only JSON crosses, and an integer JavaScript cannot
//! hold exactly arrives as a decimal string rather than as a number it would silently round.

use serde_json::{Number, Value};

/// `Number.MAX_SAFE_INTEGER`: 2^53 - 1.
pub const MAX_SAFE_INTEGER: u64 = (1 << 53) - 1;

/// `value` with every integer JavaScript cannot hold exactly written as a decimal string.
pub fn safe_integers(value: Value) -> Value {
    match value {
        Value::Number(number) if !is_safe(&number) => Value::String(number.to_string()),
        Value::Array(items) => Value::Array(items.into_iter().map(safe_integers).collect()),
        Value::Object(members) => Value::Object(
            members
                .into_iter()
                .map(|(key, value)| (key, safe_integers(value)))
                .collect(),
        ),
        value => value,
    }
}

fn is_safe(number: &Number) -> bool {
    match (number.as_u64(), number.as_i64()) {
        (Some(unsigned), _) => unsigned <= MAX_SAFE_INTEGER,
        (None, Some(signed)) => signed.unsigned_abs() <= MAX_SAFE_INTEGER,
        (None, None) => true,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use test_case::test_case;

    use super::*;

    #[test_case(json!(MAX_SAFE_INTEGER), json!(MAX_SAFE_INTEGER) ; "the_largest_safe_integer_stays_a_number")]
    #[test_case(json!(MAX_SAFE_INTEGER + 1), json!("9007199254740992") ; "past_it_becomes_a_string")]
    #[test_case(json!(-(MAX_SAFE_INTEGER as i64) - 1), json!("-9007199254740992") ; "a_negative_one_too")]
    #[test_case(json!({"ids": [u64::MAX, 1.5]}), json!({"ids": ["18446744073709551615", 1.5]}) ; "nested_and_beside_floats")]
    fn a_reply_keeps_every_integer_exact(reply: Value, expected: Value) {
        assert_eq!(safe_integers(reply), expected);
    }
}
