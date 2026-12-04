//! A host call's parameters and result in a small type model that renders as TypeScript for the
//! runtime's declarations and the help pages, so each member describes itself once.

use serde_json::Value;

const TS_UNKNOWN: &str = "unknown";
const TS_ANY: &str = "any";
const TS_INPUT_RECORD: &str = "Record<string, unknown>";
const TS_OUTPUT_RECORD: &str = "Record<string, any>";
const TS_NULL: &str = "null";
/// What an object's index signature calls its keys.
const TS_FIELD_KEY: &str = "field";
/// Indents a declaration inside a namespace, and a member inside an interface.
pub const TS_INDENT: &str = "  ";
pub const TS_MEMBER_INDENT: &str = "    ";
const COMMENT_END: &str = "*/";
const COMMENT_END_ESCAPED: &str = "*\\/";

/// A value's type, as far as a declaration needs it.
pub enum Type {
    Any,
    Str,
    Int,
    Float,
    Bool,
    List(&'static Type),
    /// An object with string keys and values of any type.
    Dict,
    Object(&'static [Param]),
    /// An object with these fields and any others.
    Open(&'static [Param]),
    /// One of these strings.
    OneOf(&'static [&'static str]),
    /// A value of any one of these types.
    Union(&'static [Type]),
    /// The type, or `null`.
    Nullable(&'static Type),
    /// A type its namespace declares once under a name, which a snippet can name too.
    Named(&'static NamedType),
}

/// A type alias a module's namespace declares, typed for the side its values cross on.
pub struct NamedType {
    pub name: &'static str,
    pub side: Side,
    pub ty: Type,
}

impl NamedType {
    /// `type Name = ...;` as the namespace declares it.
    pub fn declaration(&self) -> String {
        format!("type {} = {};", self.name, self.ty.typescript(self.side))
    }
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
    pub fn typescript(&self, side: Side) -> String {
        match self {
            Self::Any => side.unknown().to_owned(),
            Self::Str => "string".to_owned(),
            Self::Int | Self::Float => "number".to_owned(),
            Self::Bool => "boolean".to_owned(),
            Self::List(item @ (Self::OneOf(_) | Self::Union(_) | Self::Nullable(_))) => {
                format!("({})[]", item.typescript(side))
            }
            Self::List(item) => format!("{}[]", item.typescript(side)),
            Self::Dict => match side {
                Side::Input => TS_INPUT_RECORD.to_owned(),
                Side::Output => TS_OUTPUT_RECORD.to_owned(),
            },
            Self::Object(fields) => object(fields, None, side),
            Self::Open(fields) => object(fields, Some(side.unknown()), side),
            Self::OneOf(values) => quoted(values).join(" | "),
            Self::Union(types) => types
                .iter()
                .map(|ty| ty.typescript(side))
                .collect::<Vec<_>>()
                .join(" | "),
            Self::Nullable(ty) => format!("{} | {TS_NULL}", ty.typescript(side)),
            Self::Named(named) => named.name.to_owned(),
        }
    }

    /// Every named type this one refers to, itself included, each once, in the order first met.
    pub fn named(&self, into: &mut Vec<&'static NamedType>) {
        match self {
            Self::List(item) | Self::Nullable(item) => item.named(into),
            Self::Object(fields) | Self::Open(fields) => {
                fields.iter().for_each(|field| field.ty.named(into));
            }
            Self::Union(types) => types.iter().for_each(|ty| ty.named(into)),
            Self::Named(named) => {
                if !into.iter().any(|known| known.name == named.name) {
                    into.push(*named);
                    named.ty.named(into);
                }
            }
            Self::Any
            | Self::Str
            | Self::Int
            | Self::Float
            | Self::Bool
            | Self::Dict
            | Self::OneOf(_) => {}
        }
    }
}

/// `{ a: T; b?: U }`, with an index signature of `rest` when other fields may appear too.
fn object(fields: &[Param], rest: Option<&str>, side: Side) -> String {
    let fields = fields
        .iter()
        .map(|field| field.typescript_on(side))
        .chain(rest.map(|rest| format!("[{TS_FIELD_KEY}: string]: {rest}")));
    format!("{{ {} }}", fields.collect::<Vec<_>>().join("; "))
}

/// What an optional parameter is when a call leaves it out.
pub enum Fallback {
    Null,
    Str(&'static str),
    Int(usize),
}

impl Fallback {
    /// The value as a literal; `None` for `Null`, which a declaration leaves unsaid.
    fn literal(&self) -> Option<String> {
        match self {
            Self::Null => None,
            Self::Str(text) => Some(json_string(text)),
            Self::Int(number) => Some(number.to_string()),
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
    /// Any number of arguments, `...argv`.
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

    /// Whether TypeScript takes it in the options object rather than positionally.
    pub fn in_options(&self) -> bool {
        matches!(self.arity, Arity::Optional(_))
    }

    /// The parameter as TypeScript takes it positionally, or as an options object's field.
    pub fn typescript(&self) -> String {
        self.typescript_on(Side::Input)
    }

    /// The parameter, or an object's field, as it crosses on `side`.
    fn typescript_on(&self, side: Side) -> String {
        let (name, ty) = (self.name, self.ty.typescript(side));
        match self.arity {
            Arity::Required => format!("{name}: {ty}"),
            Arity::Rest => format!("...{name}: {ty}[]"),
            Arity::Optional(_) | Arity::Positional(_) => format!("{name}?: {ty}"),
        }
    }

    /// What a declaration's comment says about it: its description and, when it has one, the
    /// value a call that leaves it out gets.
    pub fn comment(&self) -> String {
        let fallback = match &self.arity {
            Arity::Optional(fallback) | Arity::Positional(fallback) => fallback.literal(),
            Arity::Required | Arity::Rest => None,
        };
        match fallback {
            Some(literal) => format!("{} Default {literal}.", self.description),
            None => self.description.to_owned(),
        }
    }
}

/// `text` as a double-quoted string literal.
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

    #[test_case(Type::Any, "unknown", "any" ; "any")]
    #[test_case(Type::Float, "number", "number" ; "float")]
    #[test_case(Type::Dict, "Record<string, unknown>", "Record<string, any>" ; "dict")]
    #[test_case(Type::List(&Type::Dict), "Record<string, unknown>[]", "Record<string, any>[]" ; "list_of_dicts")]
    #[test_case(KINDS, r#"("user" | "summary")[]"#, r#"("user" | "summary")[]"# ; "list_of_literals")]
    fn a_type_renders_for_each_side(ty: Type, input: &str, output: &str) {
        assert_eq!(ty.typescript(Side::Input), input);
        assert_eq!(ty.typescript(Side::Output), output);
    }

    #[test_case(Param::required("ref", Type::Str, "The ref."), "ref: string", "The ref." ; "required")]
    #[test_case(Param::optional("since", Type::Str, Fallback::Null, "From."), "since?: string", "From." ; "optional_none")]
    #[test_case(Param::optional("scope", Type::Str, Fallback::Str("project"), "Where."), "scope?: string", r#"Where. Default "project"."# ; "optional_text")]
    #[test_case(Param::optional("limit", Type::Int, Fallback::Int(20), "At most."), "limit?: number", "At most. Default 20." ; "optional_number")]
    #[test_case(Param::rest("argv", Type::Str, "Words."), "...argv: string[]", "Words." ; "rest")]
    fn a_param_renders_with_its_default(param: Param, typescript: &str, comment: &str) {
        assert_eq!(param.typescript(), typescript);
        assert_eq!(param.comment(), comment);
    }

    #[test_case(&["a */ b\n c"], "  /** a *\\/ b c */\n" ; "one_line_cannot_close_early")]
    #[test_case(&["a", " ", "b"], "  /**\n   * a\n   * b\n   */\n" ; "lines_skip_blanks")]
    #[test_case(&[""], "" ; "nothing")]
    fn a_comment_holds_each_line(lines: &[&str], expected: &str) {
        let lines: Vec<String> = lines.iter().map(|line| (*line).to_owned()).collect();
        assert_eq!(doc_comment(&lines, "  "), expected);
    }
}
