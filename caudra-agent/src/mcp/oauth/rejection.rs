use std::fmt;

use caudra_proxy::detail::safe_detail;
use serde_json::Value;

const ERROR_FIELD: &str = "error";
const DESCRIPTION_FIELD: &str = "error_description";
/// The error codes of RFC 6749 and RFC 7591, the only ones a message repeats.
const KNOWN_CODES: [&str; 14] = [
    "invalid_request",
    "invalid_client",
    "invalid_grant",
    "unauthorized_client",
    "unsupported_grant_type",
    "invalid_scope",
    "access_denied",
    "unsupported_response_type",
    "server_error",
    "temporarily_unavailable",
    "invalid_redirect_uri",
    "invalid_client_metadata",
    "invalid_software_statement",
    "unapproved_software_statement",
];

/// What an authorization server said went wrong, as much as may be shown:
/// a known error code, and its description with every value Caudra sent
/// redacted. Nothing else of the answer is kept.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Rejection {
    code: Option<&'static str>,
    description: Option<String>,
}

impl Rejection {
    pub(super) fn new(code: Option<&str>, description: Option<&str>, submitted: &[&str]) -> Self {
        Self {
            code: code.and_then(|code| KNOWN_CODES.into_iter().find(|known| *known == code)),
            description: description.and_then(|text| safe_detail(text, submitted)),
        }
    }

    /// The known error code the server answered with.
    pub(super) fn code(&self) -> Option<&'static str> {
        self.code
    }

    /// The RFC 6749 error a JSON `body` carries, if any.
    pub(super) fn from_body(body: &str, submitted: &[&str]) -> Self {
        let Ok(value) = serde_json::from_str::<Value>(body) else {
            return Self::default();
        };
        let field = |name| value.get(name).and_then(Value::as_str);
        Self::new(field(ERROR_FIELD), field(DESCRIPTION_FIELD), submitted)
    }
}

/// Empty when nothing may be shown, else `: code (description)`, so it
/// ends the sentence it follows.
impl fmt::Display for Rejection {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match (self.code, &self.description) {
            (Some(code), Some(description)) => write!(formatter, ": {code} ({description})"),
            (Some(code), None) => write!(formatter, ": {code}"),
            (None, Some(description)) => write!(formatter, ": {description}"),
            (None, None) => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::Rejection;

    const SUBMITTED: &str = "submitted-canary-31f7";

    #[test_case(r#"{"error":"invalid_grant","error_description":"code expired"}"#, ": invalid_grant (code expired)" ; "known_code_and_description")]
    #[test_case(r#"{"error":"invalid_grant"}"#, ": invalid_grant" ; "known_code")]
    #[test_case(r#"{"error":"made_up","error_description":"no"}"#, ": no" ; "unknown_code_dropped")]
    #[test_case(r#"{"error":"invalid_grant","error_description":"bad code submitted-canary-31f7"}"#, ": invalid_grant (bad code [redacted])" ; "submitted_value_redacted")]
    #[test_case(r#"{"error":"invalid_grant","error_description":"line\nbreak\u0007"}"#, ": invalid_grant (line break)" ; "control_characters_dropped")]
    #[test_case(r#"{"message":"body-canary"}"#, "" ; "other_fields_dropped")]
    #[test_case("<html>body-canary</html>", "" ; "not_json")]
    fn shows_only_the_code_and_a_redacted_description(body: &str, expected: &str) {
        assert_eq!(
            Rejection::from_body(body, &[SUBMITTED]).to_string(),
            expected
        );
    }
}
