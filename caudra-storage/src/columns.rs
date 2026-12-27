//! Text columns that decode to a closed set of enum variants. `text_enum!`
//! expects its caller to import `fmt`, `FromStr`, `Serialize`, `Deserialize`
//! and `UnknownVariant`.

use std::str::FromStr;

use rusqlite::Row;

use crate::sessions::SessionError;

/// A stored text that names no variant of the enum it should decode to.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("unknown {kind} {value:?}")]
pub struct UnknownVariant {
    pub kind: &'static str,
    pub value: String,
}

macro_rules! text_enum {
    ($name:ident as $kind:literal { $($variant:ident = $text:literal),+ $(,)? }) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
        #[serde(rename_all = "snake_case")]
        pub enum $name {
            $($variant),+
        }

        impl $name {
            pub const fn as_str(self) -> &'static str {
                match self {
                    $(Self::$variant => $text),+
                }
            }
        }

        impl FromStr for $name {
            type Err = UnknownVariant;

            fn from_str(value: &str) -> Result<Self, Self::Err> {
                match value {
                    $($text => Ok(Self::$variant),)+
                    _ => Err(UnknownVariant {
                        kind: $kind,
                        value: value.to_owned(),
                    }),
                }
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str(self.as_str())
            }
        }
    };
}
pub(crate) use text_enum;

pub(crate) fn parse_column<T>(
    row: &Row<'_>,
    index: usize,
    field: &'static str,
) -> Result<T, SessionError>
where
    T: FromStr<Err = UnknownVariant>,
{
    row.get::<_, String>(index)?
        .parse()
        .map_err(|error: UnknownVariant| SessionError::CorruptDatabaseValue {
            field,
            reason: error.to_string(),
        })
}
