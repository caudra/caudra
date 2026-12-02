//! What a settings key holds and how a new value for it is checked: its kind, the value that
//! text or a typed value spells, and what the key holds while it is unset.

use std::fmt::{self, Debug, Formatter};

use serde::{Deserialize, Serialize};
use thiserror::Error;
use toml_edit::{Array, DocumentMut, Item, Value};

use crate::{ConfigField, ConfigValue};

const BOOL_TYPES: [&str; 2] = ["bool", "boolean"];
const INTEGER_TYPES: [&str; 4] = ["integer", "u32", "u64", "usize"];
const FLOAT_TYPES: [&str; 2] = ["float", "f64"];
const TEXT_TYPES: [&str; 2] = ["string", "String"];
const LIST_TYPES: [&str; 1] = ["string[]"];
const TABLE_TYPES: [&str; 2] = ["table", "table[]"];
/// The key a list default is read back under, as the TOML it is documented in.
const DEFAULT_LIST_KEY: &str = "default";
pub const LIST_ITEM_SEPARATOR: &str = ", ";
pub const TABLE_SEPARATOR: &str = ".";
/// What a debug print shows in place of text that may be a credential.
pub(crate) const REDACTED: &str = "<redacted>";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FieldKind {
    Bool,
    Integer,
    Float,
    Text,
    /// A string from [`ConfigField::choices`].
    Choice,
    /// A list of strings, each from [`ConfigField::choices`] when it lists any.
    List,
}

/// Why a value does not fit its key. No message repeats the value.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ValueError {
    #[error("Enter a whole number, or nothing to reset it.")]
    NotANumber,
    #[error("Enter a number such as 2.5, or nothing to reset it.")]
    NotADecimal,
    #[error("Enter a number no lower than {0}.")]
    BelowMin(u64),
    #[error("Enter a number no higher than {0}.")]
    AboveMax(u64),
    #[error("This key takes {}.", .0.described())]
    WrongKind(FieldKind),
    #[error("The value is not one of the key's choices.")]
    NotAChoice,
    #[error("The list already holds that.")]
    DuplicateItem,
}

/// A value as a client sends it and as [`super::Stored`] shows it. A debug print shows no text,
/// which may be a credential.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum SettingValue {
    Bool(bool),
    Integer(i64),
    Float(f64),
    Text(String),
    List(Vec<String>),
}

impl FieldKind {
    pub fn of(field: &ConfigField) -> Option<Self> {
        if LIST_TYPES.contains(&field.ty) {
            Some(Self::List)
        } else if !field.choices.is_empty() {
            Some(Self::Choice)
        } else if BOOL_TYPES.contains(&field.ty) {
            Some(Self::Bool)
        } else if INTEGER_TYPES.contains(&field.ty) {
            Some(Self::Integer)
        } else if FLOAT_TYPES.contains(&field.ty) {
            Some(Self::Float)
        } else if TEXT_TYPES.contains(&field.ty) {
            Some(Self::Text)
        } else {
            None
        }
    }

    /// Whether `field` holds a table, which no kind takes.
    pub(crate) fn is_table(field: &ConfigField) -> bool {
        TABLE_TYPES.contains(&field.ty)
    }

    const fn described(self) -> &'static str {
        match self {
            Self::Bool => "true or false",
            Self::Integer => "a whole number",
            Self::Float => "a number",
            Self::Text => "text",
            Self::Choice => "one of its choices",
            Self::List => "a list of text",
        }
    }

    /// The value `text` spells for `field`, `None` for empty text, which resets the key.
    pub fn parse(self, field: &ConfigField, text: &str) -> Result<Option<Value>, ValueError> {
        if text.is_empty() {
            return Ok(None);
        }
        match self {
            Self::Integer => {
                let number = text.parse::<i64>().map_err(|_| ValueError::NotANumber)?;
                bounded(field, number as f64).map(|()| Some(Value::from(number)))
            }
            Self::Float => {
                let number = finite(text.parse::<f64>().ok())?;
                bounded(field, number).map(|()| Some(Value::from(number)))
            }
            Self::Bool | Self::Text | Self::Choice | Self::List => Ok(Some(Value::from(text))),
        }
    }

    /// Whether `value` has a shape this kind takes for `field`, bounds aside.
    pub(crate) fn holds(self, field: &ConfigField, value: &SettingValue) -> bool {
        match (self, value) {
            (Self::Bool, SettingValue::Bool(_))
            | (Self::Integer | Self::Float, SettingValue::Integer(_))
            | (Self::Float, SettingValue::Float(_))
            | (Self::Text, SettingValue::Text(_)) => true,
            (Self::Choice, SettingValue::Text(text)) => field.choices.contains(&text.as_str()),
            (Self::List, SettingValue::List(items)) => {
                field.choices.is_empty()
                    || items
                        .iter()
                        .all(|item| field.choices.contains(&item.as_str()))
            }
            _ => false,
        }
    }

    /// `value` as `field` stores it, once it fits the key.
    pub fn check(self, field: &ConfigField, value: SettingValue) -> Result<Value, ValueError> {
        match (self, value) {
            (Self::Bool, SettingValue::Bool(value)) => Ok(Value::from(value)),
            (Self::Integer, SettingValue::Integer(number)) => {
                bounded(field, number as f64).map(|()| Value::from(number))
            }
            (Self::Float, SettingValue::Integer(number)) => {
                self.check(field, SettingValue::Float(number as f64))
            }
            (Self::Float, SettingValue::Float(number)) => {
                let number = finite(Some(number))?;
                bounded(field, number).map(|()| Value::from(number))
            }
            (Self::Text, SettingValue::Text(text)) => Ok(Value::from(text)),
            (Self::Choice, SettingValue::Text(text)) => match field.choices.contains(&&*text) {
                true => Ok(Value::from(text)),
                false => Err(ValueError::NotAChoice),
            },
            (Self::List, SettingValue::List(items)) => {
                checked_list(field, &items).map(|()| list_value(&items))
            }
            (kind, _) => Err(ValueError::WrongKind(kind)),
        }
    }
}

impl Debug for SettingValue {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Bool(value) => formatter.debug_tuple("Bool").field(value).finish(),
            Self::Integer(value) => formatter.debug_tuple("Integer").field(value).finish(),
            Self::Float(value) => formatter.debug_tuple("Float").field(value).finish(),
            Self::Text(_) => formatter
                .debug_tuple("Text")
                .field(&format_args!("{REDACTED}"))
                .finish(),
            Self::List(items) => formatter
                .debug_tuple("List")
                .field(&format_args!("{} {REDACTED}", items.len()))
                .finish(),
        }
    }
}

impl SettingValue {
    /// A written value, `None` when no kind holds its shape, such as an inline table. Only
    /// [`super::Stored::of`] may show one, since it knows whether the key is secret.
    pub(crate) fn of(item: &Item) -> Option<Self> {
        match item.as_value()? {
            Value::Boolean(value) => Some(Self::Bool(*value.value())),
            Value::Integer(value) => Some(Self::Integer(*value.value())),
            Value::Float(value) => Some(Self::Float(*value.value())),
            Value::String(value) => Some(Self::Text(value.value().clone())),
            Value::Array(_) => written_list(Some(item)).map(Self::List),
            Value::Datetime(_) | Value::InlineTable(_) => None,
        }
    }

    /// The default a key states as a value, `None` when only prose states it or it has none.
    pub fn default_of(field: &ConfigField) -> Option<Self> {
        match field.default {
            ConfigValue::Bool(value) => Some(Self::Bool(value)),
            ConfigValue::U64(value) => i64::try_from(value).ok().map(Self::Integer),
            ConfigValue::F64(value) => Some(Self::Float(value)),
            ConfigValue::Str(text) => Some(Self::Text(text.to_owned())),
            ConfigValue::Toml(text) => format!("{DEFAULT_LIST_KEY} = {text}")
                .parse::<DocumentMut>()
                .ok()
                .and_then(|document| document.get(DEFAULT_LIST_KEY).and_then(Self::of)),
            ConfigValue::Unset | ConfigValue::Varies(_) | ConfigValue::Required(_) => None,
        }
    }
}

fn finite(number: Option<f64>) -> Result<f64, ValueError> {
    number
        .filter(|number| number.is_finite())
        .ok_or(ValueError::NotADecimal)
}

fn bounded(field: &ConfigField, number: f64) -> Result<(), ValueError> {
    if let Some(min) = field.min.filter(|min| number < *min as f64) {
        return Err(ValueError::BelowMin(min));
    }
    match field.max.filter(|max| number > *max as f64) {
        Some(max) => Err(ValueError::AboveMax(max)),
        None => Ok(()),
    }
}

/// Whether `items` may be `field`'s list: no item twice, and each a choice when it names any.
pub fn checked_list(field: &ConfigField, items: &[String]) -> Result<(), ValueError> {
    for (index, item) in items.iter().enumerate() {
        if !field.choices.is_empty() && !field.choices.contains(&item.as_str()) {
            return Err(ValueError::NotAChoice);
        }
        if items[..index].contains(item) {
            return Err(ValueError::DuplicateItem);
        }
    }
    Ok(())
}

/// The keys of `fields` a settings page can change in place.
pub fn editable_fields(
    fields: &'static [ConfigField],
) -> impl Iterator<Item = &'static ConfigField> {
    fields.iter().filter(|field| FieldKind::of(field).is_some())
}

/// A written value as text, a string without its quotes and a list as its items.
pub fn written_text(item: &Item) -> String {
    match item.as_value() {
        Some(Value::String(text)) => text.value().clone(),
        Some(Value::Array(array)) => array
            .iter()
            .map(|value| match value {
                Value::String(text) => text.value().clone(),
                value => value.to_string().trim().to_owned(),
            })
            .collect::<Vec<_>>()
            .join(LIST_ITEM_SEPARATOR),
        Some(value) => value.to_string().trim().to_owned(),
        None => item.to_string().trim().to_owned(),
    }
}

pub fn current_bool(field: &ConfigField, written: Option<&Item>) -> bool {
    written
        .and_then(Item::as_bool)
        .unwrap_or(matches!(field.default, ConfigValue::Bool(true)))
}

/// The choice in force: the written one, else the default.
pub fn current_choice(field: &ConfigField, written: Option<&Item>) -> Option<&'static str> {
    let wanted = match (written, field.default) {
        (Some(written), _) => written.as_str(),
        (None, ConfigValue::Str(default)) => Some(default),
        (None, _) => None,
    }?;
    field
        .choices
        .iter()
        .copied()
        .find(|choice| *choice == wanted)
}

/// The choice after the current one, round to the first.
pub fn next_choice(field: &ConfigField, written: Option<&Item>) -> &'static str {
    let next = current_choice(field, written)
        .and_then(|current| field.choices.iter().position(|choice| *choice == current))
        .map_or(0, |index| (index + 1) % field.choices.len());
    field.choices[next]
}

/// The items of a written list, `None` while the key is unset or not a list of strings.
fn written_list(written: Option<&Item>) -> Option<Vec<String>> {
    written?
        .as_array()?
        .iter()
        .map(|value| value.as_str().map(str::to_owned))
        .collect()
}

/// The items a list key holds now: the written ones, else its default.
pub fn current_list(field: &ConfigField, written: Option<&Item>) -> Vec<String> {
    written_list(written).unwrap_or_else(|| match SettingValue::default_of(field) {
        Some(SettingValue::List(items)) => items,
        _ => Vec::new(),
    })
}

pub fn list_value(items: &[String]) -> Value {
    Value::Array(items.iter().map(String::as_str).collect::<Array>())
}

/// `table.key`, or the key alone at the top level.
pub fn key_path(table: &[&str], field: &ConfigField) -> String {
    table
        .iter()
        .copied()
        .chain([field.name])
        .collect::<Vec<_>>()
        .join(TABLE_SEPARATOR)
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;
    use crate::{AgentConfig, TOP_LEVEL_FIELDS, UiConfig};

    const ALWAYS_THINKING: &str = "always_thinking";
    const TOOL_OUTPUT_LINES: &str = "tool_output_lines";
    const CACHE_WARMING: &str = "cache_warming";
    /// The choice after `cache_warming`'s default, `running`.
    const AFTER_DEFAULT_WARMING: &str = "idle";
    const LEARNING_TARGETS: &str = "learning_targets";
    const LOWEST: u64 = 2;
    const HIGHEST: u64 = 20;
    const BOUNDED: ConfigField = ConfigField {
        name: "bounded",
        ty: "integer",
        min: Some(LOWEST),
        max: Some(HIGHEST),
        ..ConfigField::SHARED
    };
    const DECIMAL: ConfigField = ConfigField {
        ty: "f64",
        ..BOUNDED
    };
    const PICKED: &str = "project";
    const CHOICES: &[&str] = &[PICKED, "local", "memory"];
    const LISTED: ConfigField = ConfigField {
        name: "listed",
        ty: "string[]",
        choices: CHOICES,
        ..ConfigField::SHARED
    };

    #[test_case(TOP_LEVEL_FIELDS, ALWAYS_THINKING; "a_key_of_two_types")]
    #[test_case(UiConfig::FIELDS, TOOL_OUTPUT_LINES; "a_table")]
    fn keys_a_page_cannot_edit_are_left_out(fields: &'static [ConfigField], skipped: &str) {
        let listed: Vec<_> = editable_fields(fields).collect();
        assert!(!listed.is_empty());
        assert!(listed.iter().all(|field| field.name != skipped));
    }

    fn agent_field(name: &str) -> &'static ConfigField {
        AgentConfig::FIELDS
            .iter()
            .find(|field| field.name == name)
            .expect("an agent key")
    }

    #[test_case(CACHE_WARMING, FieldKind::Choice; "a_choice")]
    #[test_case(LEARNING_TARGETS, FieldKind::List; "a_list_of_choices")]
    fn kinds_follow_the_metadata(name: &str, expected: FieldKind) {
        assert_eq!(FieldKind::of(agent_field(name)), Some(expected));
    }

    #[test]
    fn the_next_choice_wraps_round() {
        let field = agent_field(CACHE_WARMING);
        let last = field.choices.last().copied().expect("choices");
        let written = Item::Value(Value::from(last));
        assert_eq!(next_choice(field, Some(&written)), field.choices[0]);
        assert_eq!(next_choice(field, None), AFTER_DEFAULT_WARMING);
    }

    #[test]
    fn an_unset_list_holds_its_default() {
        let field = agent_field(LEARNING_TARGETS);
        assert_eq!(current_list(field, None), field.choices);
    }

    #[test_case(FieldKind::Integer, "12", Some("12"); "integer")]
    #[test_case(FieldKind::Integer, "2", Some("2"); "the_lowest_allowed")]
    #[test_case(FieldKind::Integer, "20", Some("20"); "the_highest_allowed")]
    #[test_case(FieldKind::Float, "2.5", Some("2.5"); "decimal")]
    #[test_case(FieldKind::Text, "dark", Some("\"dark\""); "text")]
    #[test_case(FieldKind::Text, "", None; "empty_resets")]
    fn text_parses_by_kind(kind: FieldKind, text: &str, expected: Option<&str>) {
        let parsed = kind.parse(&BOUNDED, text).unwrap();
        assert_eq!(
            parsed.map(|value| value.to_string().trim().to_owned()),
            expected.map(str::to_owned)
        );
    }

    #[test_case(FieldKind::Integer, "ten", ValueError::NotANumber; "a_word")]
    #[test_case(FieldKind::Integer, "1", ValueError::BelowMin(LOWEST); "below_the_minimum")]
    #[test_case(FieldKind::Integer, "-1", ValueError::BelowMin(LOWEST); "negative")]
    #[test_case(FieldKind::Integer, "21", ValueError::AboveMax(HIGHEST); "above_the_maximum")]
    #[test_case(FieldKind::Float, "inf", ValueError::NotADecimal; "infinite")]
    #[test_case(FieldKind::Float, "1.5", ValueError::BelowMin(LOWEST); "a_decimal_below_the_minimum")]
    fn a_number_out_of_bounds_is_refused(kind: FieldKind, text: &str, expected: ValueError) {
        assert_eq!(kind.parse(&BOUNDED, text).unwrap_err(), expected);
    }

    fn list(items: &[&str]) -> SettingValue {
        SettingValue::List(items.iter().map(|item| (*item).to_owned()).collect())
    }

    #[test_case(&BOUNDED, SettingValue::Integer(12), "12"; "an_integer")]
    #[test_case(&DECIMAL, SettingValue::Integer(3), "3.0"; "a_whole_number_for_a_decimal")]
    #[test_case(&LISTED, list(&[PICKED]), "[\"project\"]"; "a_list_of_choices")]
    fn a_typed_value_that_fits_is_stored(field: &ConfigField, value: SettingValue, expected: &str) {
        let kind = FieldKind::of(field).unwrap();
        let stored = kind.check(field, value).unwrap();
        assert_eq!(stored.to_string().trim(), expected);
    }

    #[test_case(&BOUNDED, SettingValue::Text("12".into()), ValueError::WrongKind(FieldKind::Integer); "text_for_a_number")]
    #[test_case(&BOUNDED, SettingValue::Integer(30), ValueError::AboveMax(HIGHEST); "above_the_maximum")]
    #[test_case(&DECIMAL, SettingValue::Float(f64::NAN), ValueError::NotADecimal; "not_a_number")]
    #[test_case(&LISTED, list(&["elsewhere"]), ValueError::NotAChoice; "an_item_that_is_no_choice")]
    #[test_case(&LISTED, list(&[PICKED, PICKED]), ValueError::DuplicateItem; "an_item_twice")]
    fn a_typed_value_that_does_not_fit_is_refused(
        field: &ConfigField,
        value: SettingValue,
        expected: ValueError,
    ) {
        let kind = FieldKind::of(field).unwrap();
        assert_eq!(kind.check(field, value).unwrap_err(), expected);
    }

    #[test_case(r#"key = ["a", "b"]"#, Some(list(&["a", "b"])); "a_list")]
    #[test_case("key = []", Some(list(&[])); "an_empty_list")]
    #[test_case("key = 2.5", Some(SettingValue::Float(2.5)); "a_float")]
    #[test_case("key = { a = 1 }", None; "an_inline_table")]
    #[test_case("key = [1, 2]", None; "a_list_of_numbers")]
    fn a_written_value_reads_by_its_shape(text: &str, expected: Option<SettingValue>) {
        let document: DocumentMut = text.parse().unwrap();
        assert_eq!(SettingValue::of(&document["key"]), expected);
    }
}
