//! What the agent's keyboard calls send the desktop: text as one keysym per character, and key
//! combos like `ctrl+l` from a small grammar.

use std::mem;
use std::ops::RangeInclusive;

use thiserror::Error;

use super::input::Input;

/// The longest text one `type` call sends.
pub const MAX_TYPED_CHARS: usize = 4096;
/// The most combos one `key` call presses, one after another.
pub const MAX_COMBOS: usize = 16;
pub const MAX_COMBO_BYTES: usize = 256;
const UNICODE_KEYSYM: u32 = 0x0100_0000;
const RETURN: u32 = 0xff0d;
const TAB: u32 = 0xff09;
const FIRST_FUNCTION_KEY: u32 = 0xffbe;
const FUNCTION_KEYS: u32 = 24;
const COMBO_SEPARATOR: char = '+';
const CRLF: &str = "\r\n";

const MODIFIERS: &[(&str, u32)] = &[
    ("ctrl", 0xffe3),
    ("control", 0xffe3),
    ("shift", 0xffe1),
    ("alt", 0xffe9),
    ("meta", 0xffe7),
    ("super", 0xffeb),
    ("win", 0xffeb),
    ("cmd", 0xffeb),
];

const NAMED_KEYS: &[(&str, u32)] = &[
    ("enter", RETURN),
    ("return", RETURN),
    ("tab", TAB),
    ("escape", 0xff1b),
    ("esc", 0xff1b),
    ("backspace", 0xff08),
    ("delete", 0xffff),
    ("del", 0xffff),
    ("insert", 0xff63),
    ("home", 0xff50),
    ("end", 0xff57),
    ("pageup", 0xff55),
    ("pagedown", 0xff56),
    ("left", 0xff51),
    ("up", 0xff52),
    ("right", 0xff53),
    ("down", 0xff54),
    ("space", 0x0020),
    ("menu", 0xff67),
    ("plus", 0x002b),
];

/// The names the approval card gives keys before it looks in [`DOM_KEYS`].
const SPELLED_KEYS: &[(&str, u32)] = &[
    ("Ctrl", 0xffe3),
    ("Super", 0xffeb),
    ("Meta", 0xffe7),
    ("Left", 0xff51),
    ("Up", 0xff52),
    ("Right", 0xff53),
    ("Down", 0xff54),
    ("Space", 0x0020),
    ("Plus", 0x002b),
];

/// Code points that print nothing yet change what text means or how it reads: zero-width
/// characters, direction overrides, variation selectors, the byte order mark and tags.
const INVISIBLE: &[RangeInclusive<u32>] = &[
    0x00ad..=0x00ad,
    0x034f..=0x034f,
    0x061c..=0x061c,
    0x180e..=0x180e,
    0x200b..=0x200f,
    0x202a..=0x202e,
    0x2060..=0x2064,
    0x2066..=0x206f,
    0xfe00..=0xfe0f,
    0xfeff..=0xfeff,
    0xe0000..=0xe007f,
];

/// The keys a viewer presses, named as DOM's `KeyboardEvent.key` names them.
const DOM_KEYS: &[(&str, u32)] = &[
    ("Enter", RETURN),
    ("Tab", TAB),
    ("Escape", 0xff1b),
    ("Backspace", 0xff08),
    ("Delete", 0xffff),
    ("Insert", 0xff63),
    ("Home", 0xff50),
    ("End", 0xff57),
    ("PageUp", 0xff55),
    ("PageDown", 0xff56),
    ("ArrowLeft", 0xff51),
    ("ArrowUp", 0xff52),
    ("ArrowRight", 0xff53),
    ("ArrowDown", 0xff54),
    ("ContextMenu", 0xff67),
    ("Control", 0xffe3),
    ("Shift", 0xffe1),
    ("Alt", 0xffe9),
    ("Meta", 0xffeb),
    ("CapsLock", 0xffe5),
];

#[derive(Debug, Error, PartialEq, Eq)]
pub enum KeyError {
    #[error("the text is longer than {MAX_TYPED_CHARS} characters")]
    TextTooLong,
    #[error("the text holds the control character U+{0:04X}, which type cannot send")]
    Control(u32),
    #[error("name at least one key, like `ctrl+l` or `enter`")]
    NoKeys,
    #[error("keys is longer than {MAX_COMBO_BYTES} bytes")]
    KeysTooLong,
    #[error("keys presses more than {MAX_COMBOS} combos")]
    TooManyCombos,
    #[error(
        "`{0}` is not a key; use a character, a name like `enter`, `tab`, `escape`, `pageup` or `f5`, or a modifier like `ctrl`, `shift`, `alt` or `super` before a `+`"
    )]
    Unknown(String),
    #[error("`{0}` names modifiers without a key to press")]
    OnlyModifiers(String),
}

/// `text` as each character pressed and let go, a `\r\n` line ending as one Return.
pub fn typed(text: &str) -> Result<Vec<Input>, KeyError> {
    if text.chars().count() > MAX_TYPED_CHARS {
        return Err(KeyError::TextTooLong);
    }
    let keysyms = text
        .replace(CRLF, "\n")
        .chars()
        .map(character)
        .collect::<Result<Vec<_>, _>>()?;
    Ok(keysyms.into_iter().flat_map(tap).collect())
}

/// The combos in `keys`, separated by spaces, each its modifiers held around one key.
pub fn combos(keys: &str) -> Result<Vec<Input>, KeyError> {
    if keys.len() > MAX_COMBO_BYTES {
        return Err(KeyError::KeysTooLong);
    }
    let combos: Vec<&str> = keys.split_whitespace().collect();
    match combos.len() {
        0 => Err(KeyError::NoKeys),
        count if count > MAX_COMBOS => Err(KeyError::TooManyCombos),
        _ => Ok(combos
            .into_iter()
            .map(combo)
            .collect::<Result<Vec<_>, _>>()?
            .concat()),
    }
}

/// The keysym of `key`, a key a viewer pressed as DOM's `KeyboardEvent.key` names it.
pub fn dom_key(key: &str) -> Option<u32> {
    let mut characters = key.chars();
    if let (Some(single), None) = (characters.next(), characters.next()) {
        return character(single).ok();
    }
    lookup(DOM_KEYS, key).or_else(|| function_key(key))
}

/// `keys` as the approval card shows them, each combo spelled out like `Ctrl+Shift+T`.
pub fn spelled_combos(keys: &str) -> Result<String, KeyError> {
    combos(keys)?;
    let spelled = keys
        .split_whitespace()
        .map(|text| {
            let (held, pressed) = parsed(text)?;
            let mut names: Vec<String> = held.into_iter().map(key_name).collect();
            names.push(key_name(pressed));
            Ok(names.join("+"))
        })
        .collect::<Result<Vec<_>, KeyError>>()?;
    Ok(spelled.join(" "))
}

/// `text` as the approval card shows it: quoted runs of what prints, with line ends and tabs as
/// the keys they press and anything that prints nothing as its code point, refused as `type`
/// refuses it.
pub fn spelled_text(text: &str) -> Result<String, KeyError> {
    typed(text)?;
    let mut parts: Vec<String> = Vec::new();
    let mut run = String::new();
    for character in text.replace(CRLF, "\n").chars() {
        let key = match character {
            '\n' | '\r' => Some(key_name(RETURN)),
            '\t' => Some(key_name(TAB)),
            _ if invisible(character) => Some(format!("U+{:04X}", u32::from(character))),
            '"' | '\\' => {
                run.extend(['\\', character]);
                None
            }
            _ => {
                run.push(character);
                None
            }
        };
        if let Some(key) = key {
            if !run.is_empty() {
                parts.push(format!("\"{}\"", mem::take(&mut run)));
            }
            parts.push(key);
        }
    }
    if !run.is_empty() || parts.is_empty() {
        parts.push(format!("\"{run}\""));
    }
    Ok(parts.join(" "))
}

/// Whether `character` prints nothing a reader would see, or could hide what follows it.
fn invisible(character: char) -> bool {
    let point = u32::from(character);
    character.is_control()
        || (character.is_whitespace() && character != ' ')
        || INVISIBLE.iter().any(|range| range.contains(&point))
}

/// The name the approval card gives `keysym`.
fn key_name(keysym: u32) -> String {
    let named = |table: &[(&'static str, u32)]| {
        table
            .iter()
            .find(|&&(_, known)| known == keysym)
            .map(|&(name, _)| name.to_owned())
    };
    if let Some(name) = named(SPELLED_KEYS).or_else(|| named(DOM_KEYS)) {
        return name;
    }
    if (FIRST_FUNCTION_KEY..FIRST_FUNCTION_KEY + FUNCTION_KEYS).contains(&keysym) {
        return format!("F{}", keysym - FIRST_FUNCTION_KEY + 1);
    }
    let point = keysym.checked_sub(UNICODE_KEYSYM).unwrap_or(keysym);
    char::from_u32(point)
        .filter(|character| !invisible(*character))
        .map(|character| character.to_uppercase().collect())
        .unwrap_or_else(|| format!("U+{point:04X}"))
}

fn combo(text: &str) -> Result<Vec<Input>, KeyError> {
    let (held, pressed) = parsed(text)?;
    let mut inputs: Vec<Input> = held.iter().map(|&keysym| press(keysym, true)).collect();
    inputs.extend(tap(pressed));
    inputs.extend(held.iter().rev().map(|&keysym| press(keysym, false)));
    Ok(inputs)
}

/// The modifiers combo `text` holds and the key it presses.
fn parsed(text: &str) -> Result<(Vec<u32>, u32), KeyError> {
    let (modifiers, key) = match text.strip_suffix("++") {
        Some(modifiers) => (modifiers, "+"),
        None if text == "+" => ("", "+"),
        None => match text.rsplit_once(COMBO_SEPARATOR) {
            Some((modifiers, key)) => (modifiers, key),
            None => ("", text),
        },
    };
    if key.is_empty() {
        return Err(KeyError::Unknown(text.to_owned()));
    }
    let held = match modifiers.is_empty() {
        true => Vec::new(),
        false => modifiers
            .split(COMBO_SEPARATOR)
            .map(|name| modifier(name).ok_or_else(|| KeyError::Unknown(name.to_owned())))
            .collect::<Result<Vec<_>, _>>()?,
    };
    let pressed = match modifier(key) {
        Some(_) => return Err(KeyError::OnlyModifiers(text.to_owned())),
        None => named(key).ok_or_else(|| KeyError::Unknown(key.to_owned()))?,
    };
    Ok((held, pressed))
}

fn modifier(name: &str) -> Option<u32> {
    lookup(MODIFIERS, name)
}

fn named(key: &str) -> Option<u32> {
    let mut characters = key.chars();
    if let (Some(single), None) = (characters.next(), characters.next()) {
        return character(single.to_ascii_lowercase()).ok();
    }
    lookup(NAMED_KEYS, key).or_else(|| function_key(key))
}

fn function_key(key: &str) -> Option<u32> {
    let number: u32 = key.strip_prefix(['f', 'F'])?.parse().ok()?;
    (1..=FUNCTION_KEYS)
        .contains(&number)
        .then(|| FIRST_FUNCTION_KEY + number - 1)
}

fn lookup(table: &[(&str, u32)], name: &str) -> Option<u32> {
    table
        .iter()
        .find(|(known, _)| known.eq_ignore_ascii_case(name))
        .map(|&(_, keysym)| keysym)
}

/// The keysym that types `character`: Latin-1 as itself, the rest of Unicode offset into the
/// keysym range X keeps for it.
fn character(character: char) -> Result<u32, KeyError> {
    let point = u32::from(character);
    match character {
        '\n' | '\r' => Ok(RETURN),
        '\t' => Ok(TAB),
        _ if character.is_control() => Err(KeyError::Control(point)),
        ' '..='~' | '\u{a0}'..='\u{ff}' => Ok(point),
        _ => Ok(UNICODE_KEYSYM + point),
    }
}

fn press(keysym: u32, down: bool) -> Input {
    Input::Key { keysym, down }
}

fn tap(keysym: u32) -> [Input; 2] {
    [press(keysym, true), press(keysym, false)]
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::{
        KeyError, MAX_COMBOS, MAX_TYPED_CHARS, combos, dom_key, spelled_combos, spelled_text, typed,
    };
    use crate::desktop::input::Input;

    const CTRL: u32 = 0xffe3;
    const SHIFT: u32 = 0xffe1;
    const RETURN: u32 = 0xff0d;

    #[test_case("ctrl+l", "Ctrl+L" ; "a_shortcut")]
    #[test_case("control+shift+t alt+f4", "Ctrl+Shift+T Alt+F4" ; "two_combos")]
    #[test_case("enter pageup super+up", "Enter PageUp Super+Up" ; "named_keys")]
    #[test_case("ctrl++ space", "Ctrl+Plus Space" ; "plus_and_space")]
    fn combos_are_spelled_as_the_keys_they_press(keys: &str, expected: &str) {
        assert_eq!(spelled_combos(keys).as_deref(), Ok(expected));
    }

    #[test_case("hello", r#""hello""# ; "plain_text")]
    #[test_case("ls -la\n", r#""ls -la" Enter"# ; "a_command")]
    #[test_case("a\tb\r\n", r#""a" Tab "b" Enter"# ; "tabs_and_line_ends")]
    #[test_case("say \"hi\"", r#""say \"hi\"""# ; "quotes")]
    #[test_case("pay\u{202e}gnp.exe", r#""pay" U+202E "gnp.exe""# ; "a_direction_override")]
    #[test_case("a\u{200b}b\u{a0}c", r#""a" U+200B "b" U+00A0 "c""# ; "zero_width_and_no_break_spaces")]
    #[test_case("日本🙂", r#""日本🙂""# ; "text_beyond_ascii")]
    #[test_case("", r#""""# ; "nothing")]
    fn typed_text_shows_what_prints_nothing(text: &str, expected: &str) {
        assert_eq!(spelled_text(text).as_deref(), Ok(expected));
    }

    #[test_case(&"a".repeat(MAX_TYPED_CHARS + 1), KeyError::TextTooLong ; "too_long")]
    #[test_case("a\u{7}b", KeyError::Control(7) ; "a_control_character")]
    fn text_type_refuses_is_not_spelled(text: &str, expected: KeyError) {
        assert_eq!(spelled_text(text), Err(expected));
    }

    fn downs(inputs: &[Input]) -> Vec<u32> {
        inputs
            .iter()
            .filter_map(|input| match input {
                Input::Key { keysym, down: true } => Some(*keysym),
                _ => None,
            })
            .collect()
    }

    fn keysyms(inputs: &[Input]) -> Vec<(u32, bool)> {
        inputs
            .iter()
            .map(|input| match input {
                Input::Key { keysym, down } => (*keysym, *down),
                Input::Pointer { .. } => panic!("a key call moved the pointer: {input:?}"),
            })
            .collect()
    }

    #[test_case("a", &[0x61] ; "ascii")]
    #[test_case("é", &[0xe9] ; "latin_1")]
    #[test_case("€", &[0x0100_20ac] ; "the_euro_sign")]
    #[test_case("日本", &[0x0100_65e5, 0x0100_672c] ; "cjk")]
    #[test_case("🙂", &[0x0101_f642] ; "outside_the_basic_plane")]
    #[test_case("a\nb\t", &[0x61, RETURN, 0x62, 0xff09] ; "newlines_and_tabs_press_their_keys")]
    #[test_case("a\r\nb\rc", &[0x61, RETURN, 0x62, RETURN, 0x63] ; "a_crlf_presses_return_once")]
    fn each_character_types_its_keysym(text: &str, expected: &[u32]) {
        assert_eq!(downs(&typed(text).unwrap()), expected);
    }

    #[test]
    fn a_typed_character_is_pressed_and_let_go() {
        assert_eq!(keysyms(&typed("x").unwrap()), [(0x78, true), (0x78, false)]);
    }

    #[test_case("\u{7}", KeyError::Control(7) ; "a_bell")]
    #[test_case("\u{1b}", KeyError::Control(0x1b) ; "an_escape")]
    fn control_characters_are_refused(text: &str, expected: KeyError) {
        assert_eq!(typed(text), Err(expected));
    }

    #[test]
    fn text_past_the_bound_is_refused() {
        assert_eq!(
            typed(&"a".repeat(MAX_TYPED_CHARS + 1)),
            Err(KeyError::TextTooLong)
        );
    }

    #[test_case("ctrl+l", &[(CTRL, true), (0x6c, true), (0x6c, false), (CTRL, false)] ; "a_modifier_holds_around_the_key")]
    #[test_case("Ctrl+Shift+T", &[(CTRL, true), (SHIFT, true), (0x74, true), (0x74, false), (SHIFT, false), (CTRL, false)] ; "modifiers_let_go_in_reverse")]
    #[test_case("enter", &[(RETURN, true), (RETURN, false)] ; "a_named_key")]
    #[test_case("f5", &[(0xffc2, true), (0xffc2, false)] ; "a_function_key")]
    #[test_case("ctrl++", &[(CTRL, true), (0x2b, true), (0x2b, false), (CTRL, false)] ; "a_plus_after_a_modifier")]
    #[test_case("+", &[(0x2b, true), (0x2b, false)] ; "a_lone_plus")]
    fn a_combo_presses_its_keys(keys: &str, expected: &[(u32, bool)]) {
        assert_eq!(keysyms(&combos(keys).unwrap()), expected);
    }

    #[test]
    fn combos_press_one_after_another() {
        assert_eq!(
            downs(&combos("ctrl+a ctrl+c").unwrap()),
            [CTRL, 0x61, CTRL, 0x63]
        );
    }

    #[test_case("", KeyError::NoKeys ; "nothing")]
    #[test_case("ctrl+", KeyError::Unknown("ctrl+".to_owned()) ; "a_missing_key")]
    #[test_case("hyper+l", KeyError::Unknown("hyper".to_owned()) ; "an_unknown_modifier")]
    #[test_case("f25", KeyError::Unknown("f25".to_owned()) ; "past_the_function_keys")]
    #[test_case("ctrl+shift", KeyError::OnlyModifiers("ctrl+shift".to_owned()) ; "only_modifiers")]
    fn a_malformed_combo_is_refused(keys: &str, expected: KeyError) {
        assert_eq!(combos(keys), Err(expected));
    }

    #[test]
    fn more_combos_than_the_bound_are_refused() {
        let keys = vec!["a"; MAX_COMBOS + 1].join(" ");

        assert_eq!(combos(&keys), Err(KeyError::TooManyCombos));
    }

    #[test_case("a", Some(0x61) ; "a_letter")]
    #[test_case("A", Some(0x41) ; "a_shifted_letter")]
    #[test_case("ArrowLeft", Some(0xff51) ; "an_arrow")]
    #[test_case("F5", Some(0xffc2) ; "a_function_key")]
    #[test_case("Dead", None ; "a_key_x_has_no_keysym_for")]
    fn viewer_keys_map_to_keysyms(key: &str, expected: Option<u32>) {
        assert_eq!(dom_key(key), expected);
    }
}
