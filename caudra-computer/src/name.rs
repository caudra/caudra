//! Computer names double as VM and host names, so they follow DNS label rules.

use thiserror::Error;

pub const MAX_NAME_CHARS: usize = 63;
/// Paths of the web API's computer routes that sit where a computer's name would.
pub const RESERVED_NAMES: [&str; 3] = ["images", "runtime", "agent"];

#[derive(Debug, Error, PartialEq, Eq)]
pub enum NameError {
    #[error("a computer needs a name")]
    Empty,
    #[error("`{0}` is reserved; pick another name")]
    Reserved(&'static str),
    #[error("a computer name has at most {MAX_NAME_CHARS} characters")]
    TooLong,
    #[error("a computer name starts with a lowercase letter")]
    Start,
    #[error("a computer name cannot end with a hyphen")]
    TrailingHyphen,
    #[error("a computer name uses only lowercase letters, digits and hyphens, not `{0}`")]
    Character(char),
}

/// 1 to 63 lowercase ASCII letters, digits and hyphens, starting with a letter and not ending
/// with a hyphen.
pub fn validate(name: &str) -> Result<(), NameError> {
    let first = name.chars().next().ok_or(NameError::Empty)?;
    if name.len() > MAX_NAME_CHARS {
        return Err(NameError::TooLong);
    }
    if let Some(bad) = name
        .chars()
        .find(|c| !(c.is_ascii_lowercase() || c.is_ascii_digit() || *c == '-'))
    {
        return Err(NameError::Character(bad));
    }
    if !first.is_ascii_lowercase() {
        return Err(NameError::Start);
    }
    if name.ends_with('-') {
        return Err(NameError::TrailingHyphen);
    }
    if let Some(reserved) = RESERVED_NAMES
        .into_iter()
        .find(|reserved| *reserved == name)
    {
        return Err(NameError::Reserved(reserved));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::{MAX_NAME_CHARS, NameError, RESERVED_NAMES, validate};

    #[test_case("a"; "one_letter")]
    #[test_case("web-test-2"; "letters_digits_hyphens")]
    fn good_names_pass(name: &str) {
        assert_eq!(validate(name), Ok(()));
    }

    #[test]
    fn the_longest_name_passes() {
        assert_eq!(validate(&"a".repeat(MAX_NAME_CHARS)), Ok(()));
    }

    #[test_case("", NameError::Empty; "empty")]
    #[test_case("2web", NameError::Start; "leading_digit")]
    #[test_case("-web", NameError::Start; "leading_hyphen")]
    #[test_case("web-", NameError::TrailingHyphen; "trailing_hyphen")]
    #[test_case("Web", NameError::Character('W'); "uppercase")]
    #[test_case("web_test", NameError::Character('_'); "underscore")]
    #[test_case("wéb", NameError::Character('é'); "non_ascii")]
    #[test_case(RESERVED_NAMES[0], NameError::Reserved(RESERVED_NAMES[0]); "images_route")]
    #[test_case(RESERVED_NAMES[1], NameError::Reserved(RESERVED_NAMES[1]); "runtime_route")]
    #[test_case(RESERVED_NAMES[2], NameError::Reserved(RESERVED_NAMES[2]); "agent_route")]
    fn bad_names_are_refused(name: &str, expected: NameError) {
        assert_eq!(validate(name), Err(expected));
    }

    #[test]
    fn a_name_past_the_limit_is_refused() {
        assert_eq!(
            validate(&"a".repeat(MAX_NAME_CHARS + 1)),
            Err(NameError::TooLong)
        );
    }
}
