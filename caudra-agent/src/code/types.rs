//! A host call's parameters and result in a small type model that renders as Python for the
//! interpreter's stubs and as TypeScript for the JavaScript runtime's declarations, so each member
//! describes itself once.

use serde_json::Value;

const PYTHON_ANY: &str = "Any";
const PYTHON_NONE: &str = "None";
const PYTHON_DICT: &str = "dict[str, Any]";
const TS_UNKNOWN: &str = "unknown";
const TS_ANY: &str = "any";
const TS_INPUT_RECORD: &str = "Record<string, unknown>";
const TS_OUTPUT_RECORD: &str = "Record<string, any>";
/// Indents a declaration inside a namespace, and a member inside an interface.
pub const TS_INDENT: &str = "  ";
pub const TS_MEMBER_INDENT: &str = "    ";
const COMMENT_END: &str = "*/";
const COMMENT_END_ESCAPED: &str = "*\\/";

/// A value's type, as far as either language needs it.
pub enum Type {
    Any,
    Str,
    Int,
    Float,
    Bool,
    List(&'static Type),
    /// An object with string keys and values of any type.
    Dict,
    /// One of these strings.
    OneOf(&'static [&'static str]),
}

/// Which way a value crosses a call. TypeScript accepts anything a snippet passes as `unknown`,
/// and hands results back as `any`, so a snippet reads them without casts.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Side {
    Input,
    Output,
}

impl Side {
    /// What TypeScript calls a value it knows nothing about on this side.
    pub fn unknown(self) -> &'static str {
        match self {
            Self::Input => TS_UNKNOWN,
            Self::Output => TS_ANY,
        }
    }
}

impl Type {
    pub fn python(&self) -> String {
        match self {
            Self::Any => PYTHON_ANY.to_owned(),
            Self::Str => "str".to_owned(),
            Self::Int => "int".to_owned(),
            Self::Float => "float".to_owned(),
            Self::Bool => "bool".to_owned(),
            Self::List(item) => format!("list[{}]", item.python()),
            Self::Dict => PYTHON_DICT.to_owned(),
            Self::OneOf(values) => format!("Literal[{}]", quoted(values).join(", ")),
        }
    }

    pub fn typescript(&self, side: Side) -> String {
        match self {
            Self::Any => side.unknown().to_owned(),
            Self::Str => "string".to_owned(),
            Self::Int | Self::Float => "number".to_owned(),
            Self::Bool => "boolean".to_owned(),
            Self::List(item @ Self::OneOf(_)) => format!("({})[]", item.typescript(side)),
            Self::List(item) => format!("{}[]", item.typescript(side)),
            Self::Dict => match side {
                Side::Input => TS_INPUT_RECORD.to_owned(),
                Side::Output => TS_OUTPUT_RECORD.to_owned(),
            },
            Self::OneOf(values) => quoted(values).join(" | "),
        }
    }
}

/// What an optional parameter is when a call leaves it out.
pub enum Fallback {
    Null,
    Str(&'static str),
    Int(usize),
}

impl Fallback {
    fn literal(&self) -> String {
        match self {
            Self::Null => PYTHON_NONE.to_owned(),
            Self::Str(text) => json_string(text),
            Self::Int(number) => number.to_string(),
        }
    }
}

/// How a parameter is passed. In TypeScript, required parameters are positional and optional
/// ones go in one trailing options object.
pub enum Arity {
    Required,
    Optional(Fallback),
    /// Optional, and positional in TypeScript too, as `help(topic?)`.
    Positional(Fallback),
    /// Any number of arguments, `*argv` in Python and `...argv` in TypeScript.
    Rest,
}

pub struct Param {
    pub name: &'static str,
    pub ty: Type,
    pub arity: Arity,
    pub description: &'static str,
}

impl Param {
    pub const fn required(name: &'static str, ty: Type, description: &'static str) -> Self {
        Self {
            name,
            ty,
            arity: Arity::Required,
            description,
        }
    }

    pub const fn optional(
        name: &'static str,
        ty: Type,
        fallback: Fallback,
        description: &'static str,
    ) -> Self {
        Self {
            name,
            ty,
            arity: Arity::Optional(fallback),
            description,
        }
    }

    pub const fn positional(
        name: &'static str,
        ty: Type,
        fallback: Fallback,
        description: &'static str,
    ) -> Self {
        Self {
            name,
            ty,
            arity: Arity::Positional(fallback),
            description,
        }
    }

    pub const fn rest(name: &'static str, ty: Type, description: &'static str) -> Self {
        Self {
            name,
            ty,
            arity: Arity::Rest,
            description,
        }
    }

    /// `name: type = default`, as a Python parameter list holds it.
    pub fn python(&self) -> String {
        let (name, ty) = (self.name, self.ty.python());
        match &self.arity {
            Arity::Required => format!("{name}: {ty}"),
            Arity::Rest => format!("*{name}: {ty}"),
            Arity::Optional(Fallback::Null) | Arity::Positional(Fallback::Null) => {
                format!("{name}: {ty} | {PYTHON_NONE} = {PYTHON_NONE}")
            }
            Arity::Optional(fallback) | Arity::Positional(fallback) => {
                format!("{name}: {ty} = {}", fallback.literal())
            }
        }
    }

    /// Whether TypeScript takes it in the options object rather than positionally.
    pub fn in_options(&self) -> bool {
        matches!(self.arity, Arity::Optional(_))
    }

    /// The parameter as TypeScript takes it positionally, or as an options object's field.
    pub fn typescript(&self) -> String {
        let (name, ty) = (self.name, self.ty.typescript(Side::Input));
        match self.arity {
            Arity::Required => format!("{name}: {ty}"),
            Arity::Rest => format!("...{name}: {ty}[]"),
            Arity::Optional(_) | Arity::Positional(_) => format!("{name}?: {ty}"),
        }
    }

    /// What a declaration's comment says about it: its description and, when it has one, the
    /// value a call that leaves it out gets.
    pub fn comment(&self) -> String {
        match &self.arity {
            Arity::Optional(fallback @ (Fallback::Str(_) | Fallback::Int(_)))
            | Arity::Positional(fallback @ (Fallback::Str(_) | Fallback::Int(_))) => {
                format!("{} Default {}.", self.description, fallback.literal())
            }
            _ => self.description.to_owned(),
        }
    }
}

/// `text` as a double-quoted string literal both languages read the same way.
pub fn json_string(text: &str) -> String {
    Value::from(text).to_string()
}

/// A `/** ... */` comment at `indent` holding each of `lines` on one line of its own, or nothing
/// when every line is empty.
pub fn doc_comment(lines: &[String], indent: &str) -> String {
    let lines: Vec<String> = lines
        .iter()
        .map(|line| {
            line.split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .replace(COMMENT_END, COMMENT_END_ESCAPED)
        })
        .filter(|line| !line.is_empty())
        .collect();
    match lines.as_slice() {
        [] => String::new(),
        [line] => format!("{indent}/** {line} */\n"),
        lines => {
            let body: String = lines
                .iter()
                .map(|line| format!("{indent} * {line}\n"))
                .collect();
            format!("{indent}/**\n{body}{indent} */\n")
        }
    }
}

fn quoted(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| json_string(value)).collect()
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::{Fallback, Param, Side, Type, doc_comment};

    const KINDS: Type = Type::List(&Type::OneOf(&["user", "summary"]));

    #[test_case(Type::Any, "Any", "unknown", "any" ; "any")]
    #[test_case(Type::Float, "float", "number", "number" ; "float")]
    #[test_case(Type::Dict, "dict[str, Any]", "Record<string, unknown>", "Record<string, any>" ; "dict")]
    #[test_case(Type::List(&Type::Dict), "list[dict[str, Any]]", "Record<string, unknown>[]", "Record<string, any>[]" ; "list_of_dicts")]
    #[test_case(KINDS, r#"list[Literal["user", "summary"]]"#, r#"("user" | "summary")[]"#, r#"("user" | "summary")[]"# ; "list_of_literals")]
    fn a_type_renders_in_both_languages(ty: Type, python: &str, input: &str, output: &str) {
        assert_eq!(ty.python(), python);
        assert_eq!(ty.typescript(Side::Input), input);
        assert_eq!(ty.typescript(Side::Output), output);
    }

    #[test_case(Param::required("ref", Type::Str, ""), "ref: str", "ref: string" ; "required")]
    #[test_case(Param::optional("since", Type::Str, Fallback::Null, ""), "since: str | None = None", "since?: string" ; "optional_none")]
    #[test_case(Param::optional("scope", Type::Str, Fallback::Str("project"), ""), r#"scope: str = "project""#, "scope?: string" ; "optional_text")]
    #[test_case(Param::optional("limit", Type::Int, Fallback::Int(20), ""), "limit: int = 20", "limit?: number" ; "optional_number")]
    #[test_case(Param::rest("argv", Type::Str, ""), "*argv: str", "...argv: string[]" ; "rest")]
    fn a_param_renders_in_both_languages(param: Param, python: &str, typescript: &str) {
        assert_eq!(param.python(), python);
        assert_eq!(param.typescript(), typescript);
    }

    #[test_case(&["a */ b\n c"], "  /** a *\\/ b c */\n" ; "one_line_cannot_close_early")]
    #[test_case(&["a", " ", "b"], "  /**\n   * a\n   * b\n   */\n" ; "lines_skip_blanks")]
    #[test_case(&[""], "" ; "nothing")]
    fn a_comment_holds_each_line(lines: &[&str], expected: &str) {
        let lines: Vec<String> = lines.iter().map(|line| (*line).to_owned()).collect();
        assert_eq!(doc_comment(&lines, "  "), expected);
    }
}
