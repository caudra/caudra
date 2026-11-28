//! The module's exports, named and typed as `abi::export` documents. `no_mangle` is the only
//! `unsafe` here: every body calls safe code in the crate root.

use crate::abi::{self, Edit, Point, QueryRange};
use crate::{QueryKind, allocator, call, with};

#[unsafe(no_mangle)]
pub extern "C" fn abi_version() -> u32 {
    abi::VERSION
}

#[unsafe(no_mangle)]
pub extern "C" fn input_reserve(len: u32) -> u32 {
    with(|guest| guest.reserve_input(len))
}

#[unsafe(no_mangle)]
pub extern "C" fn output_ptr() -> u32 {
    with(|guest| crate::address(guest.output.as_ptr()))
}

#[unsafe(no_mangle)]
pub extern "C" fn output_len() -> u32 {
    with(|guest| crate::wire(guest.output.len()))
}

#[unsafe(no_mangle)]
pub extern "C" fn language_info(grammar: u32) -> u32 {
    call(|guest| guest.language_info(grammar))
}

#[unsafe(no_mangle)]
pub extern "C" fn parse(
    grammar: u32,
    old_tree: u32,
    range_count: u32,
    field_count: u32,
    max_nodes: u32,
    keep: u32,
) -> u32 {
    call(|guest| guest.parse(grammar, old_tree, range_count, field_count, max_nodes, keep))
}

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub extern "C" fn edit(
    tree: u32,
    start_byte: u32,
    old_end_byte: u32,
    new_end_byte: u32,
    start_row: u32,
    start_column: u32,
    old_end_row: u32,
    old_end_column: u32,
    new_end_row: u32,
    new_end_column: u32,
) -> u32 {
    let edit = Edit {
        start_byte,
        old_end_byte,
        new_end_byte,
        start: point(start_row, start_column),
        old_end: point(old_end_row, old_end_column),
        new_end: point(new_end_row, new_end_column),
    };
    call(|guest| guest.edit(tree, &edit))
}

#[unsafe(no_mangle)]
pub extern "C" fn sexp(tree: u32, node: u32) -> u32 {
    call(|guest| guest.sexp(tree, node))
}

#[unsafe(no_mangle)]
pub extern "C" fn query_new(grammar: u32) -> u32 {
    call(|guest| guest.query_new(grammar))
}

#[unsafe(no_mangle)]
pub extern "C" fn query_disable_pattern(query: u32, pattern: u32) -> u32 {
    call(|guest| guest.disable_pattern(query, pattern))
}

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub extern "C" fn matches(
    tree: u32,
    query: u32,
    node: u32,
    start_byte: u32,
    end_byte: u32,
    start_row: u32,
    start_column: u32,
    end_row: u32,
    end_column: u32,
    max_captures: u32,
) -> u32 {
    let range = query_range(
        start_byte,
        end_byte,
        start_row,
        start_column,
        end_row,
        end_column,
    );
    call(|guest| guest.run_query(QueryKind::Matches, tree, query, node, &range, max_captures))
}

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub extern "C" fn captures(
    tree: u32,
    query: u32,
    node: u32,
    start_byte: u32,
    end_byte: u32,
    start_row: u32,
    start_column: u32,
    end_row: u32,
    end_column: u32,
    max_captures: u32,
) -> u32 {
    let range = query_range(
        start_byte,
        end_byte,
        start_row,
        start_column,
        end_row,
        end_column,
    );
    call(|guest| guest.run_query(QueryKind::Captures, tree, query, node, &range, max_captures))
}

#[unsafe(no_mangle)]
pub extern "C" fn drop_tree(tree: u32) -> u32 {
    call(|guest| guest.drop_tree(tree))
}

#[unsafe(no_mangle)]
pub extern "C" fn drop_query(query: u32) -> u32 {
    call(|guest| guest.drop_query(query))
}

#[unsafe(no_mangle)]
pub extern "C" fn heap_bytes() -> u32 {
    u32::try_from(allocator::live_bytes()).unwrap_or(u32::MAX)
}

fn point(row: u32, column: u32) -> Point {
    Point { row, column }
}

fn query_range(
    start_byte: u32,
    end_byte: u32,
    start_row: u32,
    start_column: u32,
    end_row: u32,
    end_column: u32,
) -> QueryRange {
    QueryRange {
        bytes: start_byte..end_byte,
        points: point(start_row, start_column)..point(end_row, end_column),
    }
}
