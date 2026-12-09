//! Edits to TOML files a user also writes by hand. Each change lands in the
//! parsed document, so comments, quoting and order outside it survive.

use std::collections::HashSet;

use serde::Serialize;
use serde::ser::Error as _;
use toml_edit::{
    ArrayOfTables, DocumentMut, InlineTable, Item, Table, TableLike, TomlError, Value,
};

/// The key that names an entry of an array of tables, such as a model.
const ID_KEY: &str = "id";

/// `value` rendered by serde as a table that belongs to no document yet.
#[expect(
    clippy::disallowed_methods,
    reason = "renders new values only; they are merged into the edited document"
)]
pub(crate) fn to_table(value: &impl Serialize) -> Result<Table, toml::ser::Error> {
    let document: DocumentMut = toml::to_string(value)?
        .parse()
        .map_err(|error: TomlError| toml::ser::Error::custom(error.to_string()))?;
    let mut table = document.into_table();
    table.set_implicit(false);
    Ok(table)
}

/// Brings `current` from `previous` to `desired`, touching only what changed.
/// A key whose rendering did not change keeps its formatting, a replaced value
/// keeps its comments, and an inline table stays inline. A key neither
/// rendering holds, such as one written with its default value or one no
/// field reads, stays as written.
pub(crate) fn merge_table(
    current: &mut dyn TableLike,
    previous: &dyn TableLike,
    desired: &dyn TableLike,
) {
    let dropped: Vec<String> = current
        .iter()
        .map(|(key, _)| key)
        .filter(|key| previous.contains_key(key) && !desired.contains_key(key))
        .map(str::to_owned)
        .collect();
    for key in dropped {
        current.remove(&key);
    }
    for (key, wanted) in desired.iter() {
        merge_item(current, key, previous.get(key), wanted);
    }
}

/// Brings `parent[key]` from `previous` to `desired` the way [`merge_table`]
/// does, inserting it when the file lacks it.
pub(crate) fn merge_item(
    parent: &mut dyn TableLike,
    key: &str,
    previous: Option<&Item>,
    desired: &Item,
) {
    if previous.is_some_and(|previous| same_item(previous, desired)) {
        return;
    }
    match (parent.get_mut(key), desired) {
        (Some(Item::Value(existing)), Item::Value(desired)) if !existing.is_inline_table() => {
            replace_value(existing, desired.clone());
        }
        (Some(Item::ArrayOfTables(existing)), Item::ArrayOfTables(desired)) => {
            merge_array(
                existing,
                previous.and_then(Item::as_array_of_tables),
                desired,
            );
        }
        (Some(existing), desired) if existing.is_table_like() && desired.is_table_like() => {
            let empty = Table::new();
            let previous = previous.and_then(Item::as_table_like).unwrap_or(&empty);
            if let Some(desired) = desired.as_table_like() {
                match existing.as_inline_table_mut() {
                    Some(inline) => merge_inline_table(inline, previous, desired),
                    None => {
                        if let Some(existing) = existing.as_table_like_mut() {
                            merge_table(existing, previous, desired);
                        }
                    }
                }
            }
        }
        _ => {
            let mut item = desired.clone();
            detach(&mut item);
            parent.insert(key, item);
        }
    }
}

/// Brings an array of tables from `previous` to `desired`. Entries that each
/// name an [`ID_KEY`] pair by it, so an entry keeps its comments wherever
/// it moves and whatever comes or goes around it. Others pair by place
/// while the length holds, else the array is replaced, its first entry
/// keeping the comments above the first one written.
fn merge_array(
    existing: &mut ArrayOfTables,
    previous: Option<&ArrayOfTables>,
    desired: &ArrayOfTables,
) {
    if let Some(merged) = merged_by_id(existing, previous, desired) {
        *existing = merged;
        return;
    }
    if let Some(previous) = previous
        && previous.len() == existing.len()
        && existing.len() == desired.len()
    {
        for ((current, previous), wanted) in
            existing.iter_mut().zip(previous.iter()).zip(desired.iter())
        {
            merge_table(current, previous, wanted);
        }
        return;
    }
    let position = existing.iter().filter_map(Table::position).min();
    let mut replaced = desired.clone();
    for table in replaced.iter_mut() {
        detach_table(table);
        reposition(table, position);
    }
    if let (Some(first), Some(written)) = (replaced.iter_mut().next(), existing.iter().next()) {
        *first.decor_mut() = written.decor().clone();
    }
    *existing = replaced;
}

/// `desired` with each entry `existing` holds under the same id merged into
/// the one written, in `desired`'s order, `None` unless every entry of both
/// names a distinct id. Kept entries take the places the kept ones stood in,
/// in their new order, and a new entry the place of the entry before it.
fn merged_by_id(
    existing: &ArrayOfTables,
    previous: Option<&ArrayOfTables>,
    desired: &ArrayOfTables,
) -> Option<ArrayOfTables> {
    let existing_ids = ids(existing)?;
    let desired_ids = ids(desired)?;
    let previous = previous.and_then(|previous| Some((previous, ids(previous)?)));
    let mut places: Vec<isize> = existing
        .iter()
        .zip(&existing_ids)
        .filter(|(_, id)| desired_ids.contains(id))
        .filter_map(|(table, _)| table.position())
        .collect();
    places.sort_unstable();
    let mut at = places.first().copied();
    let mut places = places.into_iter();
    let empty = Table::new();
    let mut merged = ArrayOfTables::new();
    for (wanted, id) in desired.iter().zip(&desired_ids) {
        let table = match existing_ids.iter().position(|kept| kept == id) {
            Some(index) => {
                let mut kept = existing.get(index)?.clone();
                let before = previous
                    .as_ref()
                    .and_then(|(tables, ids)| tables.get(ids.iter().position(|old| old == id)?))
                    .unwrap_or(&empty);
                merge_table(&mut kept, before, wanted);
                if kept.position().is_some()
                    && let Some(place) = places.next()
                {
                    at = Some(place);
                    if kept.position() != at {
                        reposition(&mut kept, at);
                    }
                }
                kept
            }
            None => {
                let mut added = wanted.clone();
                detach_table(&mut added);
                reposition(&mut added, at);
                added
            }
        };
        merged.push(table);
    }
    Some(merged)
}

/// The [`ID_KEY`] of each table, `None` unless each names a distinct one.
fn ids(tables: &ArrayOfTables) -> Option<Vec<&str>> {
    let ids: Vec<&str> = tables
        .iter()
        .map(|table| table.get(ID_KEY).and_then(Item::as_str))
        .collect::<Option<_>>()?;
    let distinct: HashSet<&&str> = ids.iter().collect();
    (distinct.len() == ids.len()).then_some(ids)
}

/// Puts `table` and every table below it at `position`, so they render
/// together, after the tables before it.
pub(crate) fn reposition(table: &mut Table, position: Option<isize>) {
    table.set_position(position);
    for (_, child) in table.iter_mut() {
        match child {
            Item::Table(child) => reposition(child, position),
            Item::ArrayOfTables(children) => children
                .iter_mut()
                .for_each(|child| reposition(child, position)),
            Item::None | Item::Value(_) => {}
        }
    }
}

/// The space before an inline table's closing brace belongs to its last value,
/// so it moves to whichever value is last after the merge.
fn merge_inline_table(table: &mut InlineTable, previous: &dyn TableLike, desired: &dyn TableLike) {
    keeping_closing_space(table, |table| merge_table(table, previous, desired));
}

pub(crate) fn keeping_closing_space(table: &mut InlineTable, edit: impl FnOnce(&mut InlineTable)) {
    let closing = last_value(table).and_then(|value| {
        let closing = value.decor().suffix().cloned();
        value.decor_mut().set_suffix("");
        closing
    });
    edit(table);
    if let (Some(closing), Some(value)) = (closing, last_value(table)) {
        value.decor_mut().set_suffix(closing);
    }
}

/// [`set_value`] in a table or an inline table, `false` when `item` is neither. An inline
/// table keeps the space before its closing brace after its last value.
pub(crate) fn set_item_value(item: &mut Item, key: &str, value: Value) -> bool {
    if let Some(inline) = item.as_inline_table_mut() {
        keeping_closing_space(inline, |inline| set_value(inline, key, value));
        return true;
    }
    item.as_table_like_mut()
        .map(|table| set_value(table, key, value))
        .is_some()
}

fn last_value(table: &mut InlineTable) -> Option<&mut Value> {
    table.iter_mut().last().map(|(_, value)| value)
}

/// Sets `key` to `value`, keeping the comments around a value it replaces.
pub fn set_value(table: &mut dyn TableLike, key: &str, value: Value) {
    match table.get_mut(key) {
        Some(Item::Value(existing)) => replace_value(existing, value),
        _ => {
            table.insert(key, Item::Value(value));
        }
    }
}

fn replace_value(existing: &mut Value, value: Value) {
    let decor = existing.decor().clone();
    *existing = value;
    *existing.decor_mut() = decor;
}

fn same_item(left: &Item, right: &Item) -> bool {
    if let (Some(left), Some(right)) = (left.as_array_of_tables(), right.as_array_of_tables()) {
        return left.len() == right.len()
            && left
                .iter()
                .zip(right.iter())
                .all(|(left, right)| same_table(left, right));
    }
    match (left.as_table_like(), right.as_table_like()) {
        (Some(left), Some(right)) => same_table(left, right),
        (None, None) => match (left.as_value(), right.as_value()) {
            (Some(left), Some(right)) => left.to_string() == right.to_string(),
            _ => false,
        },
        _ => false,
    }
}

fn same_table(left: &dyn TableLike, right: &dyn TableLike) -> bool {
    left.len() == right.len()
        && left
            .iter()
            .all(|(key, value)| right.get(key).is_some_and(|other| same_item(value, other)))
}

/// Positions and spacing come from the scratch document a value was rendered
/// in, so they would interleave its tables with the edited file's. Without
/// them each table follows the one before it, spaced like a new table.
fn detach(item: &mut Item) {
    match item {
        Item::Table(table) => detach_table(table),
        Item::ArrayOfTables(array) => array.iter_mut().for_each(detach_table),
        Item::None | Item::Value(_) => {}
    }
}

pub(crate) fn detach_table(table: &mut Table) {
    table.set_position(None);
    table.decor_mut().clear();
    table.iter_mut().for_each(|(_, child)| detach(child));
}

#[cfg(test)]
mod tests {
    use toml_edit::{DocumentMut, Value};

    use super::{merge_table, set_value};

    const KEPT_COMMENT: &str = "# keep this note";
    const COMMENT_LOST: &str = "a comment in the edited file was dropped";
    const LAYOUT_CHANGED: &str = "the edit changed the file's layout";

    fn document(source: &str) -> DocumentMut {
        source.parse().unwrap()
    }

    fn merged(current: &str, previous: &str, desired: &str) -> String {
        let mut current = document(current);
        merge_table(
            current.as_table_mut(),
            document(previous).as_table(),
            document(desired).as_table(),
        );
        current.to_string()
    }

    #[test]
    fn a_changed_value_keeps_its_comment_and_its_neighbours_formatting() {
        let current = format!("[a]\nkept = 'literal' {KEPT_COMMENT}\nchanged = 1 {KEPT_COMMENT}\n");
        let previous = "[a]\nkept = \"literal\"\nchanged = 1\n";
        let desired = "[a]\nkept = \"literal\"\nchanged = 2\n";

        let rendered = merged(&current, previous, desired);

        assert_eq!(
            rendered,
            format!("[a]\nkept = 'literal' {KEPT_COMMENT}\nchanged = 2 {KEPT_COMMENT}\n"),
            "{COMMENT_LOST}"
        );
    }

    #[test]
    fn an_inline_table_stays_inline() {
        let current = "a = { x = 1, y = 2 }\n";
        let previous = "[a]\nx = 1\ny = 2\n";
        let desired = "[a]\nx = 3\ny = 2\n";

        assert_eq!(merged(current, previous, desired), "a = { x = 3, y = 2 }\n");
    }

    #[test]
    fn a_new_table_follows_the_existing_ones() {
        let current = format!("{KEPT_COMMENT}\n[a]\nx = 1\n\n[b]\nx = 2\n");
        let previous = "[a]\nx = 1\n\n[b]\nx = 2\n";
        let desired = "[new]\nx = 3\n\n[a]\nx = 1\n\n[b]\nx = 2\n";

        assert_eq!(
            merged(&current, previous, desired),
            format!("{KEPT_COMMENT}\n[a]\nx = 1\n\n[b]\nx = 2\n\n[new]\nx = 3\n"),
            "{LAYOUT_CHANGED}"
        );
    }

    #[test]
    fn a_removed_key_goes_and_the_rest_stays() {
        let current = format!("[a]\nx = 1\ny = 2 {KEPT_COMMENT}\n");
        let previous = "[a]\nx = 1\ny = 2\n";
        let desired = "[a]\ny = 2\n";

        assert_eq!(
            merged(&current, previous, desired),
            format!("[a]\ny = 2 {KEPT_COMMENT}\n"),
            "{COMMENT_LOST}"
        );
    }

    #[test]
    fn an_array_of_tables_of_the_same_length_merges_entry_by_entry() {
        let current = format!("[[a]]\nx = 1\n\n{KEPT_COMMENT}\n[[a]]\nx = 2 {KEPT_COMMENT}\n");
        let previous = "[[a]]\nx = 1\n\n[[a]]\nx = 2\n";
        let desired = "[[a]]\nx = 1\n\n[[a]]\nx = 3\n";

        assert_eq!(
            merged(&current, previous, desired),
            format!("[[a]]\nx = 1\n\n{KEPT_COMMENT}\n[[a]]\nx = 3 {KEPT_COMMENT}\n"),
            "{COMMENT_LOST}"
        );
    }

    #[test]
    fn entries_with_ids_keep_their_comments_as_entries_come_and_go() {
        let current = format!(
            "[[m]]\nid = \"a\"\nx = 1 {KEPT_COMMENT}\n\n# about b\n[[m]]\nid = \"b\"\nx = 2\n"
        );
        let previous = "[[m]]\nid = \"a\"\nx = 1\n\n[[m]]\nid = \"b\"\nx = 2\n";
        let desired = "[[m]]\nid = \"b\"\nx = 2\n\n[[m]]\nid = \"c\"\nx = 3\n";

        assert_eq!(
            merged(&current, previous, desired),
            "\n# about b\n[[m]]\nid = \"b\"\nx = 2\n\n[[m]]\nid = \"c\"\nx = 3\n",
            "{COMMENT_LOST}"
        );
    }

    #[test]
    fn a_new_entry_keeps_the_comments_of_the_others() {
        let current = format!("{KEPT_COMMENT}\n[[m]]\nid = \"a\"\nx = 1 {KEPT_COMMENT}\n");
        let previous = "[[m]]\nid = \"a\"\nx = 1\n";
        let desired = "[[m]]\nid = \"a\"\nx = 1\n\n[[m]]\nid = \"b\"\nx = 2\n";

        assert_eq!(
            merged(&current, previous, desired),
            format!(
                "{KEPT_COMMENT}\n[[m]]\nid = \"a\"\nx = 1 {KEPT_COMMENT}\n\n[[m]]\nid = \"b\"\nx = 2\n"
            ),
            "{COMMENT_LOST}"
        );
    }

    #[test]
    fn reordered_entries_take_their_comments_with_them() {
        let current =
            "# about a\n[[m]]\nid = \"a\"\nx = 1\n\n# about b\n[[m]]\nid = \"b\"\nx = 2\n";
        let previous = "[[m]]\nid = \"a\"\nx = 1\n\n[[m]]\nid = \"b\"\nx = 2\n";
        let desired = "[[m]]\nid = \"b\"\nx = 2\n\n[[m]]\nid = \"a\"\nx = 1\n";

        let rendered = merged(current, previous, desired);

        assert_eq!(
            rendered,
            "\n# about b\n[[m]]\nid = \"b\"\nx = 2\n# about a\n[[m]]\nid = \"a\"\nx = 1\n",
            "{COMMENT_LOST}"
        );
        assert_eq!(document(&rendered)["m"][0]["id"].as_str(), Some("b"));
    }

    #[test]
    fn a_longer_array_without_ids_keeps_the_comment_above_it() {
        let current = format!("{KEPT_COMMENT}\n[[a]]\nx = 1\n");
        let previous = "[[a]]\nx = 1\n";
        let desired = "[[a]]\nx = 1\n\n[[a]]\nx = 2\n";

        assert_eq!(
            merged(&current, previous, desired),
            format!("{KEPT_COMMENT}\n[[a]]\nx = 1\n\n[[a]]\nx = 2\n"),
            "{COMMENT_LOST}"
        );
    }

    #[test]
    fn a_key_neither_rendering_holds_stays() {
        let current = format!("[a]\nx = 1\nunread = 2 {KEPT_COMMENT}\n");
        let previous = "[a]\nx = 1\n";
        let desired = "[a]\nx = 3\n";

        assert_eq!(
            merged(&current, previous, desired),
            format!("[a]\nx = 3\nunread = 2 {KEPT_COMMENT}\n"),
            "{COMMENT_LOST}"
        );
    }

    #[test]
    fn set_value_keeps_the_trailing_comment() {
        let mut edited = document(&format!("[a]\nenabled = true {KEPT_COMMENT}\n"));
        let table = edited["a"].as_table_like_mut().unwrap();

        set_value(table, "enabled", Value::from(false));
        set_value(table, "added", Value::from(1));

        assert_eq!(
            edited.to_string(),
            format!("[a]\nenabled = false {KEPT_COMMENT}\nadded = 1\n"),
            "{COMMENT_LOST}"
        );
    }
}
