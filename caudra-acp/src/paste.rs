use std::collections::BTreeMap;
use std::ops::Range;

use agent_client_protocol_schema::v1::{Meta, TextContent};
use serde_json::{Value, json};

use crate::translate::META_NAMESPACE;

pub(crate) const PASTE_RANGES: &str = "pasteRanges";

/// Appends the block's folds in the byte coordinates of the joined prompt.
pub(crate) fn append_ranges(block: &TextContent, base: usize, ranges: &mut Vec<Range<usize>>) {
    let Some(entries) = block
        .meta
        .as_ref()
        .and_then(|meta| meta.get(META_NAMESPACE)?.get(PASTE_RANGES)?.as_array())
    else {
        return;
    };
    let candidates = entries
        .iter()
        .filter_map(wire_range)
        .filter(|range| range.start < range.end && range.end <= block.text.len());
    // Resolve only requested boundaries, so one out-of-order or invalid endpoint can't
    // force another scan of a large paste or hide valid ranges that follow it.
    let mut bytes: BTreeMap<_, _> = candidates
        .clone()
        .flat_map(|r| [(r.start, None), (r.end, None)])
        .collect();
    let mut chars = block.text.char_indices();
    let mut units = 0;
    for (&offset, byte) in &mut bytes {
        while units < offset
            && let Some((_, ch)) = chars.next()
        {
            units += ch.len_utf16();
        }
        *byte = (units == offset).then(|| chars.offset());
    }
    let mut end = 0;
    for range in candidates {
        if range.start >= end
            && let (Some(a), Some(b)) = (bytes[&range.start], bytes[&range.end])
        {
            ranges.push(base + a..base + b);
            end = range.end;
        }
    }
}

fn wire_range(entry: &Value) -> Option<Range<usize>> {
    let offset = |key: &str| Some(u32::try_from(entry.get(key)?.as_u64()?).ok()? as usize);
    Some(offset("start")?..offset("end")?)
}

/// Encodes the folds in this text block, whose first byte is `base` in the prompt.
pub(crate) fn text_block(text: &str, base: usize, ranges: &[Range<usize>]) -> TextContent {
    let mut block = TextContent::new(text);
    let mut encoded = Vec::new();
    let (mut byte, mut units) = (0, 0);
    for range in ranges {
        let (Some(start), Some(end)) = (range.start.checked_sub(base), range.end.checked_sub(base))
        else {
            continue;
        };
        if start >= end {
            continue;
        }
        let (Some(gap), Some(paste)) = (text.get(byte..start), text.get(start..end)) else {
            continue;
        };
        let start_units = units + gap.encode_utf16().count();
        units = start_units + paste.encode_utf16().count();
        if units > u32::MAX as usize {
            break;
        }
        encoded.push(start_units..units);
        byte = end;
    }
    if !encoded.is_empty() {
        block.meta = Some(Meta::from_iter([(
            META_NAMESPACE.into(),
            json!({ PASTE_RANGES: encoded }),
        )]));
    }
    block
}

#[cfg(test)]
mod tests {
    use std::ops::Range;

    use agent_client_protocol_schema::v1::{Meta, TextContent};
    use serde_json::{Value, json};
    use test_case::test_case;

    use super::{PASTE_RANGES, append_ranges, text_block};
    use crate::translate::META_NAMESPACE;

    const ASCII: &str = "plain";
    const UNICODE: &str = "é漢😀z";

    #[test_case(ASCII, json!([0..2, 2..5]), &[0..2, 2..5] ; "adjacent_ascii")]
    #[test_case(UNICODE, json!([0..1, 1..2, 2..4]), &[0..2, 2..5, 5..9] ; "accent_cjk_and_surrogate_pair")]
    #[test_case(UNICODE, json!([2..3, 3..4, 2..4, 4..5]), &[5..9, 9..10] ; "split_surrogate_does_not_hide_next_range")]
    #[test_case(UNICODE, json!([0..2, 1..4, 2..2, 4..8, 1..2, 4..5]), &[0..5, 9..10] ; "overlap_empty_out_of_order_and_out_of_bounds")]
    #[test_case(ASCII, json!([null, -1..2, 0..4294967296_u64, 3..3, 0..2, 2..4]), &[0..2, 2..4] ; "malformed_and_non_u32_offsets")]
    fn paste_ranges_decode_individually(text: &str, entries: Value, expected: &[Range<usize>]) {
        let block = TextContent::new(text).meta(Meta::from_iter([(
            META_NAMESPACE.into(),
            json!({PASTE_RANGES: entries}),
        )]));
        let mut ranges = Vec::new();
        append_ranges(&block, 0, &mut ranges);
        assert_eq!(ranges, expected);
    }

    #[test_case(&[1..2, 6..8, 9..11] ; "misaligned_or_out_of_bounds")]
    #[test_case(&[] ; "empty")]
    fn paste_ranges_omit_empty_metadata(ranges: &[Range<usize>]) {
        assert!(text_block(UNICODE, 0, ranges).meta.is_none());
    }
}
