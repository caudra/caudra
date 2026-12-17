//! The TypeScript and JavaScript a `code` call runs, laid out for reading the
//! way Prettier lays it out: one statement to a line, objects and calls broken
//! to fit the width. Display only; what ran is the source as written.

use oxc_allocator::Allocator;
use oxc_formatter::{JsFormatOptions, Source, format};
use oxc_formatter_core::LineWidth;
use oxc_span::SourceType;

/// The longest source this lays out. A snippet is rarely past a few kilobytes,
/// and one that is would cost a reader more to scroll than to read as written.
const MAX_SOURCE: usize = 16_384;
const LINE_WIDTH: u16 = 80;

/// `source` laid out for reading, or `None` when it reads that way already, is
/// longer than this lays out, or does not parse as TypeScript.
pub fn format_snippet(source: &str) -> Option<String> {
    if source.len() > MAX_SOURCE {
        return None;
    }
    let allocator = Allocator::default();
    let options = JsFormatOptions {
        line_width: LineWidth::try_from(LINE_WIDTH).ok()?,
        ..JsFormatOptions::default()
    };
    let formatted = format(
        Source::from_str(source, SourceType::ts(), &allocator),
        options,
    );
    let code = formatted.result.ok()?.print().ok()?.into_code();
    let code = code.trim_end_matches('\n');
    (code != source.trim_end_matches('\n')).then(|| code.to_owned())
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::format_snippet;

    const CRAMMED: &str = "const r = await github.listIssues({ repo: \"caudra/caudra\", state: \"open\", labels: [\"bug\"] }); return r.items.map(i => i.title)";
    const LAID_OUT: &str = "const r = await github.listIssues({\n  repo: \"caudra/caudra\",\n  state: \"open\",\n  labels: [\"bug\"],\n});\nreturn r.items.map((i) => i.title);";

    #[test]
    fn a_crammed_snippet_is_laid_out() {
        assert_eq!(format_snippet(CRAMMED).as_deref(), Some(LAID_OUT));
    }

    #[test]
    fn a_laid_out_snippet_stays_as_it_is() {
        assert_eq!(format_snippet(LAID_OUT), None);
    }

    #[test_case("// count them\nconst n = 1; // one\n\nreturn n", "// count them\nconst n = 1; // one\n\nreturn n;"; "comments_and_blank_lines_stay")]
    #[test_case("const xs: any[] = []; return xs as string[]", "const xs: any[] = [];\nreturn xs as string[];"; "typescript_syntax")]
    fn laid_out(source: &str, expected: &str) {
        assert_eq!(format_snippet(source).as_deref(), Some(expected));
    }

    #[test_case("return {"; "unclosed")]
    #[test_case("const = 1"; "invalid")]
    fn a_snippet_that_does_not_parse_is_left_as_written(source: &str) {
        assert_eq!(format_snippet(source), None);
    }

    #[test]
    fn a_source_past_the_limit_is_left_as_written() {
        assert_eq!(format_snippet(&"x;".repeat(10_000)), None);
    }
}
