//! `wrapText` at the pinned version: a label's text broken into the lines its container shows,
//! at the break opportunities `parseTokens` finds.

use std::sync::LazyLock;

use regex::Regex;
use unicode_normalization::UnicodeNormalization;

use super::measure::{Font, Metrics};

/// `getEmojiRegexUnicode`: flags, and pictographs with their modifiers, joined by ZWJ.
static EMOJI: LazyLock<Regex> = LazyLock::new(|| {
    let joiner = r"(?:\p{Emoji_Modifier}|\x{FE0F}\x{20E3}?|[\x{E0020}-\x{E007E}]+\x{E007F})?";
    Regex::new(&format!(
        r"\p{{RI}}\p{{RI}}|[\p{{Extended_Pictographic}}\p{{Emoji_Presentation}}]{joiner}(?:\x{{200D}}(?:\p{{RI}}\p{{RI}}|\p{{Emoji}}{joiner}))*"
    ))
    .expect("emoji pattern")
});
/// `CJK.CHAR`: the scripts and symbols that break before and after.
static CJK_CHAR: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"[\p{Script=Han}\p{Script=Hiragana}\p{Script=Katakana}\p{Script=Hangul}｀＇＾〃〰〆＃＆＊＋－ー／＼＝｜￤〒￢￣]",
    )
    .expect("CJK characters")
});

const COMMON_OPENING: &str = "<([{";
const COMMON_CLOSING: &str = ">)]}.,:;!?…/";
const HYPHEN: char = '-';
const CJK_OPENING: &str = "（［｛〈《｟｢「『【〖〔〘〚＜〝";
const CJK_CLOSING: &str = "）］｝〉》｠｣」』】〗〕〙〛＞。．，、〟‥？！：；・〜〞";
const CJK_CURRENCY: &str = "￥￦￡￠＄";

/// `wrapText`: the text with each line longer than `max_width` broken into lines that fit.
pub fn wrap_text(metrics: &Metrics, text: &str, font: Font, max_width: f64) -> String {
    if !max_width.is_finite() || max_width < 0.0 {
        return text.to_owned();
    }
    let mut lines = Vec::new();
    for line in text.split('\n') {
        match metrics.line_width(line, font) <= max_width {
            true => lines.push(line.to_owned()),
            false => wrap_line(metrics, line, font, max_width, &mut lines),
        }
    }
    lines.join("\n")
}

fn wrap_line(metrics: &Metrics, line: &str, font: Font, max_width: f64, lines: &mut Vec<String>) {
    let tokens = tokens(line);
    let mut current = String::new();
    let mut current_width = 0.0;
    let mut position = 0;
    while let Some(token) = tokens.get(position) {
        let candidate = format!("{current}{token}");
        let candidate_width = match is_single_unit(token) {
            true => current_width + metrics.line_width(token, font),
            false => metrics.line_width(&candidate, font),
        };
        if token.chars().any(is_space) || candidate_width <= max_width {
            current = candidate;
            current_width = candidate_width;
            position += 1;
            continue;
        }
        if current.is_empty() {
            let mut wrapped = wrap_word(metrics, token, font, max_width);
            let trailing = wrapped.pop().unwrap_or_default();
            lines.extend(wrapped);
            current_width = metrics.line_width(&trailing, font);
            current = trailing;
            position += 1;
        } else {
            lines.push(current.trim_end_matches(is_space).to_owned());
            current.clear();
            current_width = 0.0;
        }
    }
    if !current.is_empty() {
        lines.push(trim_line(metrics, current, font, max_width));
    }
}

/// `wrapWord`: a word too wide for an empty line, broken between characters.
fn wrap_word(metrics: &Metrics, word: &str, font: Font, max_width: f64) -> Vec<String> {
    if EMOJI.is_match(word) {
        return vec![word.to_owned()];
    }
    let mut lines = Vec::new();
    let mut current = String::new();
    let mut current_width = 0.0;
    let mut buffer = [0; 4];
    for character in word.chars() {
        let width = metrics.line_width(character.encode_utf8(&mut buffer), font);
        if current_width + width <= max_width {
            current.push(character);
            current_width += width;
            continue;
        }
        if !current.is_empty() {
            lines.push(std::mem::take(&mut current));
        }
        current.push(character);
        current_width = width;
    }
    if !current.is_empty() {
        lines.push(current);
    }
    lines
}

/// `trimLine`: the last line of a wrapped line, keeping only the trailing whitespace that fits.
fn trim_line(metrics: &Metrics, line: String, font: Font, max_width: f64) -> String {
    if metrics.line_width(&line, font) <= max_width {
        return line;
    }
    let (mut trimmed, whitespace) = split_trailing_space(&line);
    let mut trimmed_width = metrics.line_width(&trimmed, font);
    let mut buffer = [0; 4];
    for space in whitespace.chars() {
        let width = trimmed_width + metrics.line_width(space.encode_utf8(&mut buffer), font);
        if width > max_width {
            break;
        }
        trimmed.push(space);
        trimmed_width = width;
    }
    trimmed
}

/// `line.match(/^(.+?)(\s+)$/)`, else the line without its trailing whitespace and none.
fn split_trailing_space(line: &str) -> (String, &str) {
    let content_end = line.trim_end_matches(is_space).len();
    let first_end = line.chars().next().map_or(0, char::len_utf8);
    let split = content_end.max(first_end);
    match split < line.len() && !line[..split].contains(is_line_terminator) {
        true => (line[..split].to_owned(), &line[split..]),
        false => (line.trim_end_matches(is_space).to_owned(), ""),
    }
}

/// `parseTokens`: the line, in NFC, split at every break opportunity, with each emoji a token.
fn tokens(line: &str) -> Vec<String> {
    let line: String = line.nfc().collect();
    let characters: Vec<(usize, char)> = line.char_indices().collect();
    let mut emoji = EMOJI.find_iter(&line).peekable();
    let mut tokens = Vec::new();
    let mut start = 0;
    let mut position = 0;
    while let Some(&(offset, next)) = characters.get(position) {
        if let Some(found) = emoji.next_if(|found| found.start() == offset) {
            tokens.push(&line[start..offset]);
            tokens.push(found.as_str());
            start = found.end();
            position = characters.partition_point(|&(at, _)| at < start);
            continue;
        }
        if offset != start && breaks(characters[position - 1].1, next) {
            tokens.push(&line[start..offset]);
            start = offset;
        }
        position += 1;
    }
    tokens.push(&line[start..]);
    tokens
        .into_iter()
        .filter(|token| !token.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Whether the advanced `getLineBreakRegex` lets a line break between `before` and `after`.
fn breaks(before: char, after: char) -> bool {
    let opening = |character| COMMON_OPENING.contains(character);
    let closing = |character| COMMON_CLOSING.contains(character);
    let cjk_opening = |character| CJK_OPENING.contains(character);
    let cjk_closing = |character| CJK_CLOSING.contains(character);
    let cjk = |character: char| CJK_CHAR.is_match(character.encode_utf8(&mut [0; 4]));
    is_space(after)
        || is_space(before)
        || before == HYPHEN
        || (!opening(before)
            && !cjk_opening(before)
            && (cjk(after) || CJK_CURRENCY.contains(after)))
        || (cjk(before) && after != HYPHEN && !closing(after) && !cjk_closing(after))
        || (!opening(before) && !cjk_opening(before) && cjk_opening(after))
        || (cjk_closing(before) && !cjk_closing(after) && !closing(after))
        || (closing(before) && !closing(after) && opening(after))
}

/// `isSingleCharacter`: one UTF-16 code unit.
fn is_single_unit(token: &str) -> bool {
    let mut units = token.encode_utf16();
    units.next().is_some() && units.next().is_none()
}

/// JavaScript's `\s`: white space and line terminators.
fn is_space(character: char) -> bool {
    matches!(
        character,
        '\t' | '\n' | '\u{b}' | '\u{c}' | '\r' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200a}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202f}'
                | '\u{205f}'
                | '\u{3000}'
                | '\u{feff}'
    )
}

/// What JavaScript's `.` does not match.
fn is_line_terminator(character: char) -> bool {
    matches!(character, '\n' | '\r' | '\u{2028}' | '\u{2029}')
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::super::measure::metrics;
    use super::*;

    #[test_case("Hello world" => vec!["Hello", " ", "world"]; "space")]
    #[test_case("Hello-world" => vec!["Hello-", "world"]; "hyphen")]
    #[test_case("Hello 「世界。」🌎🗺" => vec!["Hello", " ", "「世", "界。」", "🌎", "🗺"]; "cjk_and_emoji")]
    #[test_case("Hello(한글)" => vec!["Hello(한", "글)"]; "korean_brackets")]
    #[test_case("Price￥100" => vec!["Price", "￥100"]; "currency")]
    #[test_case("👨‍👩‍👧‍👦 family" => vec!["👨‍👩‍👧‍👦", " ", "family"]; "zwj_sequence")]
    #[test_case("a)(b" => vec!["a)", "(b"]; "closing_then_opening")]
    #[test_case("显示，然后继续。" => vec!["显", "示，", "然", "后", "继", "续。"]; "cjk_punctuation")]
    #[test_case("co-op, (x) [y]" => vec!["co-", "op,", " ", "(x)", " ", "[y]"]; "latin_punctuation")]
    #[test_case("e\u{301}t\u{e9}" => vec!["\u{e9}t\u{e9}"]; "composes_to_nfc")]
    #[test_case("🇨🇿🇩🇪x" => vec!["🇨🇿", "🇩🇪", "x"]; "flags")]
    #[test_case("x\u{3000}y" => vec!["x", "\u{3000}", "y"]; "ideographic_space")]
    fn tokens_break_where_excalidraw_breaks(line: &str) -> Vec<String> {
        tokens(line)
    }

    #[test_case("all fits", 1000.0 => "all fits"; "fits")]
    #[test_case("one two three", 60.0 => "one two\nthree"; "words")]
    #[test_case("abcdefghij", 50.0 => "abcdefgh\nij"; "long_word")]
    fn wraps_at_the_width(text: &str, max_width: f64) -> String {
        let font = Font {
            family: 3.0,
            size: 10.0,
        };
        wrap_text(metrics().unwrap(), text, font, max_width)
    }

    #[test_case("abc   " => ("abc".to_owned(), "   "); "trailing")]
    #[test_case("   " => (" ".to_owned(), "  "); "only_spaces")]
    #[test_case("abc" => ("abc".to_owned(), ""); "none")]
    fn trailing_space_splits_as_the_pattern_does(line: &str) -> (String, &str) {
        split_trailing_space(line)
    }
}
