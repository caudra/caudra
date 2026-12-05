use std::fmt;

use serde::{Deserialize, Serialize};

const MAX_IDENTIFIER_BYTES: usize = 128;

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum IdentifierError {
    #[error("identifier must not be empty")]
    Empty,
    #[error("identifier exceeds {MAX_IDENTIFIER_BYTES} bytes")]
    TooLong,
    #[error("identifier contains a control character")]
    ControlCharacter,
}

fn validate_identifier(value: &str) -> Result<(), IdentifierError> {
    if value.is_empty() {
        return Err(IdentifierError::Empty);
    }
    if value.len() > MAX_IDENTIFIER_BYTES {
        return Err(IdentifierError::TooLong);
    }
    if value.chars().any(char::is_control) {
        return Err(IdentifierError::ControlCharacter);
    }
    Ok(())
}

macro_rules! identifier {
    ($name:ident, $description:literal) => {
        #[doc = $description]
        #[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
        #[serde(try_from = "String", into = "String")]
        pub struct $name(String);

        impl $name {
            pub fn new(value: impl Into<String>) -> Result<Self, IdentifierError> {
                let value = value.into();
                validate_identifier(&value)?;
                Ok(Self(value))
            }

            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl fmt::Debug for $name {
            fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter
                    .debug_tuple(stringify!($name))
                    .field(&"<opaque>")
                    .finish()
            }
        }

        impl TryFrom<String> for $name {
            type Error = IdentifierError;

            fn try_from(value: String) -> Result<Self, Self::Error> {
                Self::new(value)
            }
        }

        impl From<$name> for String {
            fn from(value: $name) -> Self {
                value.0
            }
        }
    };
}

identifier!(
    ProjectKey,
    "Opaque key naming a project's directory beneath the state directory."
);
identifier!(
    OperationId,
    "Opaque identity of a prepared change operation."
);
identifier!(
    RecordTicket,
    "Identity of a change record opened before a call and finished after it."
);
identifier!(
    RecordHolder,
    "Caller-issued identity a change record is kept for; Caudra holds records for a root session."
);
identifier!(
    RevertId,
    "Opaque durable identity of a revert or unrevert of change records."
);

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::{IdentifierError, RecordTicket};

    const SECRET_TICKET: &str = "private-ticket";

    #[test]
    fn debug_output_is_redacted() {
        let ticket = RecordTicket::new(SECRET_TICKET).unwrap();

        assert!(!format!("{ticket:?}").contains(SECRET_TICKET));
    }

    #[test_case("", IdentifierError::Empty ; "empty")]
    #[test_case(&"x".repeat(129), IdentifierError::TooLong ; "too_long")]
    #[test_case("a\nb", IdentifierError::ControlCharacter ; "control")]
    fn invalid_identifiers_are_refused(value: &str, expected: IdentifierError) {
        assert_eq!(RecordTicket::new(value), Err(expected));
        assert!(serde_json::from_value::<RecordTicket>(serde_json::json!(value)).is_err());
    }
}
