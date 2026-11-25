//! Fractional `index` keys, which order a scene's elements: a port of the `fractional-indexing`
//! package (CC0, after David Greenspan's "Implementing Fractional Indexing") that Excalidraw
//! vendors, and of its `syncInvalidIndices`, which keys every element whose key is missing or out
//! of order so that opening the file does not reindex it.

use serde_json::Value;

use super::DrawingError;
use super::element::Element;

const DIGITS: &[u8] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
const ZERO: u8 = b'0';
const LAST_DIGIT: u8 = b'z';
/// `A` and 26 zeros: below every key.
const SMALLEST_INTEGER: &str = "A00000000000000000000000000";
const FIRST_KEY: &str = "a0";

type Keyed<T> = Result<T, String>;

/// Gives every element whose `index` is missing, malformed or out of order a key between its
/// neighbors', leaving the others as they are.
pub fn sync_invalid_indices(elements: &mut [Element]) -> Result<(), DrawingError> {
    let keys: Vec<Option<String>> = elements
        .iter()
        .map(|element| {
            element
                .str("index")
                .filter(|key| !key.is_empty())
                .map(str::to_owned)
        })
        .collect();
    let at = |position: isize| -> Option<&str> {
        usize::try_from(position)
            .ok()
            .and_then(|position| keys.get(position))
            .and_then(Option::as_deref)
    };
    let mut updates = Vec::new();
    for group in invalid_groups(&keys) {
        let (lower, members, upper) =
            (group[0], &group[1..group.len() - 1], group[group.len() - 1]);
        let generated = n_keys_between(at(lower), at(upper), members.len()).map_err(|error| {
            DrawingError::Invalid(format!("the elements cannot be ordered: {error}"))
        })?;
        updates.extend(members.iter().copied().zip(generated));
    }
    for (member, key) in updates {
        elements[member.unsigned_abs()].set("index", Value::String(key));
    }
    Ok(())
}

/// `getInvalidIndicesGroups`: runs of elements with invalid keys, each led by the position of the
/// key below them and closed by the position of the key above them.
fn invalid_groups(keys: &[Option<String>]) -> Vec<Vec<isize>> {
    let length = keys.len() as isize;
    let at = |position: isize| -> Option<&str> {
        usize::try_from(position)
            .ok()
            .and_then(|position| keys.get(position))
            .and_then(Option::as_deref)
    };
    let lower_bound = |position: isize, lower: isize| -> isize {
        match (at(lower), at(position - 1)) {
            (None, Some(_)) => position - 1,
            (Some(bound), Some(candidate)) if candidate > bound => position - 1,
            _ => lower,
        }
    };
    let upper_bound = |position: isize, upper: isize| -> isize {
        let bound = at(upper);
        if bound.is_some() && position < upper {
            return upper;
        }
        let mut next = upper + 1;
        while next < length {
            match (bound, at(next)) {
                (None, Some(_)) => return next,
                (Some(bound), Some(candidate)) if candidate > bound => return next,
                _ => next += 1,
            }
        }
        next
    };
    let mut groups = Vec::new();
    let (mut lower, mut upper) = (-1, 0);
    let mut position = 0;
    while position < length {
        lower = lower_bound(position, lower);
        upper = upper_bound(position, upper);
        if is_valid(at(position), at(lower), at(upper)) {
            position += 1;
            continue;
        }
        let mut group = vec![lower, position];
        position += 1;
        while position < length {
            let next_lower = lower_bound(position, lower);
            let next_upper = upper_bound(position, upper);
            if is_valid(at(position), at(next_lower), at(next_upper)) {
                break;
            }
            (lower, upper) = (next_lower, next_upper);
            group.push(position);
            position += 1;
        }
        group.push(upper);
        groups.push(group);
    }
    groups
}

/// `isValidFractionalIndex`.
fn is_valid(key: Option<&str>, predecessor: Option<&str>, successor: Option<&str>) -> bool {
    let Some(key) = key else {
        return false;
    };
    if validate_key(key).is_err() {
        return false;
    }
    predecessor.is_none_or(|predecessor| predecessor < key)
        && successor.is_none_or(|successor| key < successor)
}

fn digit(character: u8) -> Option<usize> {
    DIGITS.iter().position(|&digit| digit == character)
}

/// `validateOrderKey`.
fn validate_key(key: &str) -> Keyed<()> {
    if key == SMALLEST_INTEGER || !key.bytes().all(|character| digit(character).is_some()) {
        return Err(format!("invalid order key: {key}"));
    }
    let integer = integer_part(key)?;
    match key[integer.len()..].ends_with(char::from(ZERO)) {
        true => Err(format!("invalid order key: {key}")),
        false => Ok(()),
    }
}

/// `getIntegerLength`.
fn integer_length(head: Option<u8>) -> Keyed<usize> {
    match head {
        Some(head @ b'a'..=b'z') => Ok(usize::from(head - b'a') + 2),
        Some(head @ b'A'..=b'Z') => Ok(usize::from(b'Z' - head) + 2),
        _ => Err("invalid order key head".to_owned()),
    }
}

fn integer_part(key: &str) -> Keyed<&str> {
    let length = integer_length(key.bytes().next())?;
    key.get(..length)
        .ok_or_else(|| format!("invalid order key: {key}"))
}

fn validate_integer(integer: &str) -> Keyed<()> {
    match integer_length(integer.bytes().next())? == integer.len() {
        true => Ok(()),
        false => Err(format!("invalid integer part of order key: {integer}")),
    }
}

/// `midpoint`: a fraction strictly between `a` and `b` (or above `a`), without trailing zeros.
fn midpoint(a: &str, b: Option<&str>) -> Keyed<String> {
    if let Some(b) = b
        && a >= b
    {
        return Err(format!("{a} >= {b}"));
    }
    if a.ends_with(char::from(ZERO)) || b.is_some_and(|b| b.ends_with(char::from(ZERO))) {
        return Err("trailing zero".to_owned());
    }
    let upper = b.unwrap_or_default();
    let (a_bytes, b_bytes) = (a.as_bytes(), upper.as_bytes());
    if !upper.is_empty() {
        let common = (0..)
            .take_while(|&at| b_bytes.get(at) == Some(a_bytes.get(at).unwrap_or(&ZERO)))
            .count();
        if common > 0 {
            let rest = midpoint(a.get(common..).unwrap_or_default(), Some(&upper[common..]))?;
            return Ok(format!("{}{rest}", &upper[..common]));
        }
    }
    let digit_a = a_bytes.first().and_then(|&head| digit(head)).unwrap_or(0) as isize;
    let digit_b = match b {
        Some(_) => b_bytes
            .first()
            .and_then(|&head| digit(head))
            .map_or(-1, |digit| digit as isize),
        None => DIGITS.len() as isize,
    };
    if digit_b - digit_a > 1 {
        let middle = (digit_a + digit_b + 1) / 2;
        return Ok(char::from(DIGITS[middle.unsigned_abs()]).to_string());
    }
    if b_bytes.len() > 1 {
        return Ok(upper[..1].to_owned());
    }
    let rest = midpoint(a.get(1..).unwrap_or_default(), None)?;
    Ok(format!(
        "{}{rest}",
        char::from(DIGITS[digit_a.unsigned_abs()])
    ))
}

/// `incrementInteger`: `None` past the largest integer.
fn increment_integer(integer: &str) -> Keyed<Option<String>> {
    validate_integer(integer)?;
    let (head, mut digits) = (integer.as_bytes()[0], integer.as_bytes()[1..].to_vec());
    let mut carry = true;
    for digit_at in digits.iter_mut().rev() {
        let next = digit(*digit_at).unwrap_or_default() + 1;
        if next == DIGITS.len() {
            *digit_at = ZERO;
        } else {
            *digit_at = DIGITS[next];
            carry = false;
            break;
        }
    }
    if !carry {
        return Ok(Some(join(head, &digits)));
    }
    match head {
        b'Z' => Ok(Some(format!("a{}", char::from(ZERO)))),
        b'z' => Ok(None),
        _ => {
            let next_head = head + 1;
            match next_head > b'a' {
                true => digits.push(ZERO),
                false => {
                    digits.pop();
                }
            }
            Ok(Some(join(next_head, &digits)))
        }
    }
}

/// `decrementInteger`: `None` below the smallest integer.
fn decrement_integer(integer: &str) -> Keyed<Option<String>> {
    validate_integer(integer)?;
    let (head, mut digits) = (integer.as_bytes()[0], integer.as_bytes()[1..].to_vec());
    let mut borrow = true;
    for digit_at in digits.iter_mut().rev() {
        match digit(*digit_at).unwrap_or_default().checked_sub(1) {
            None => *digit_at = LAST_DIGIT,
            Some(previous) => {
                *digit_at = DIGITS[previous];
                borrow = false;
                break;
            }
        }
    }
    if !borrow {
        return Ok(Some(join(head, &digits)));
    }
    match head {
        b'a' => Ok(Some(format!("Z{}", char::from(LAST_DIGIT)))),
        b'A' => Ok(None),
        _ => {
            let previous_head = head - 1;
            match previous_head < b'Z' {
                true => digits.push(LAST_DIGIT),
                false => {
                    digits.pop();
                }
            }
            Ok(Some(join(previous_head, &digits)))
        }
    }
}

fn join(head: u8, digits: &[u8]) -> String {
    std::iter::once(head)
        .chain(digits.iter().copied())
        .map(char::from)
        .collect()
}

/// `generateKeyBetween`: a key above `a` (or the start) and below `b` (or the end).
fn key_between(a: Option<&str>, b: Option<&str>) -> Keyed<String> {
    a.map(validate_key).transpose()?;
    b.map(validate_key).transpose()?;
    match (a, b) {
        (Some(a), Some(b)) if a >= b => Err(format!("{a} >= {b}")),
        (None, None) => Ok(FIRST_KEY.to_owned()),
        (None, Some(b)) => {
            let integer = integer_part(b)?;
            let fraction = &b[integer.len()..];
            if integer == SMALLEST_INTEGER {
                return Ok(format!("{integer}{}", midpoint("", Some(fraction))?));
            }
            if integer < b {
                return Ok(integer.to_owned());
            }
            decrement_integer(integer)?.ok_or_else(|| "cannot decrement any more".to_owned())
        }
        (Some(a), None) => {
            let integer = integer_part(a)?;
            match increment_integer(integer)? {
                Some(next) => Ok(next),
                None => Ok(format!("{integer}{}", midpoint(&a[integer.len()..], None)?)),
            }
        }
        (Some(a), Some(b)) => {
            let (integer_a, integer_b) = (integer_part(a)?, integer_part(b)?);
            let (fraction_a, fraction_b) = (&a[integer_a.len()..], &b[integer_b.len()..]);
            if integer_a == integer_b {
                return Ok(format!(
                    "{integer_a}{}",
                    midpoint(fraction_a, Some(fraction_b))?
                ));
            }
            let next = increment_integer(integer_a)?
                .ok_or_else(|| "cannot increment any more".to_owned())?;
            match next.as_str() < b {
                true => Ok(next),
                false => Ok(format!("{integer_a}{}", midpoint(fraction_a, None)?)),
            }
        }
    }
}

/// `generateNKeysBetween`: `count` ascending keys between `a` and `b`.
fn n_keys_between(a: Option<&str>, b: Option<&str>, count: usize) -> Keyed<Vec<String>> {
    match count {
        0 => return Ok(Vec::new()),
        1 => return Ok(vec![key_between(a, b)?]),
        _ => {}
    }
    match (a, b) {
        (_, None) => {
            let mut keys = vec![key_between(a, None)?];
            for _ in 1..count {
                let next = key_between(keys.last().map(String::as_str), None)?;
                keys.push(next);
            }
            Ok(keys)
        }
        (None, Some(_)) => {
            let mut keys = vec![key_between(None, b)?];
            for _ in 1..count {
                let next = key_between(None, keys.last().map(String::as_str))?;
                keys.push(next);
            }
            keys.reverse();
            Ok(keys)
        }
        (Some(_), Some(_)) => {
            let half = count / 2;
            let middle = key_between(a, b)?;
            let mut keys = n_keys_between(a, Some(&middle), half)?;
            let above = n_keys_between(Some(&middle), b, count - half - 1)?;
            keys.push(middle);
            keys.extend(above);
            Ok(keys)
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use test_case::test_case;

    use super::*;

    #[test_case(None, None => "a0"; "first")]
    #[test_case(Some("a0"), None => "a1"; "after")]
    #[test_case(None, Some("a0") => "Zz"; "before")]
    #[test_case(Some("a0"), Some("a1") => "a0V"; "between")]
    #[test_case(Some("az"), None => "b00"; "carries_into_a_longer_integer")]
    #[test_case(Some("a0V"), Some("a1") => "a0l"; "between_fractions")]
    fn keys_fall_between_their_neighbors(a: Option<&str>, b: Option<&str>) -> String {
        key_between(a, b).unwrap()
    }

    #[test_case(Some("a1"), Some("a0"); "inverted")]
    #[test_case(Some("a00"), None; "trailing_zero")]
    #[test_case(Some("!"), None; "not_a_digit")]
    fn bad_neighbors_are_refused(a: Option<&str>, b: Option<&str>) {
        assert!(key_between(a, b).is_err());
    }

    fn keys(elements: &[Element]) -> Vec<&str> {
        elements
            .iter()
            .map(|element| element.str("index").unwrap())
            .collect()
    }

    fn element(index: Value) -> Element {
        Element::from_map(json!({ "index": index }).as_object().cloned().unwrap())
    }

    #[test]
    fn new_elements_get_keys_after_the_last() {
        let mut elements = vec![
            element(json!("a0")),
            element(json!("a1")),
            element(Value::Null),
            element(Value::Null),
        ];
        sync_invalid_indices(&mut elements).unwrap();
        assert_eq!(keys(&elements), ["a0", "a1", "a2", "a3"]);
    }

    #[test]
    fn an_element_inserted_between_two_keeps_their_keys() {
        let mut elements = vec![
            element(json!("a0")),
            element(Value::Null),
            element(json!("a1")),
        ];
        sync_invalid_indices(&mut elements).unwrap();
        assert_eq!(keys(&elements), ["a0", "a0V", "a1"]);
    }

    #[test]
    fn keys_below_an_earlier_key_are_replaced() {
        let mut elements = vec![
            element(json!("a0")),
            element(json!("a5")),
            element(json!("a2")),
            element(json!("a3")),
        ];
        sync_invalid_indices(&mut elements).unwrap();
        assert_eq!(keys(&elements), ["a0", "a5", "a6", "a7"]);
    }
}
