//! The rows of a plain tab or of a filter across every plain tab: the keys of each table in
//! order, with a heading before every table but a tab's first.

use caudra_config::ConfigField;
use caudra_config::settings::{SettingsTable, TABLE_SEPARATOR, editable_fields, key_path};

use crate::components::docs_link::DocsTopic;

#[derive(Clone, Copy)]
pub(super) enum PlainRow {
    Heading(&'static [&'static str]),
    Key {
        table: &'static [&'static str],
        field: &'static ConfigField,
        docs: DocsTopic,
    },
}

impl PlainRow {
    pub(super) fn is_key(&self) -> bool {
        matches!(self, Self::Key { .. })
    }
}

fn keys(table: &'static SettingsTable) -> impl Iterator<Item = PlainRow> {
    editable_fields(table.fields).map(|field| PlainRow::Key {
        table: table.path,
        field,
        docs: DocsTopic::Config(table.docs),
    })
}

/// A tab's rows: its first table's keys, then each later table under its heading.
pub(super) fn tab_rows(tables: &'static [SettingsTable]) -> Vec<PlainRow> {
    tables
        .iter()
        .enumerate()
        .flat_map(|(index, table)| {
            let heading = (index > 0).then_some(PlainRow::Heading(table.path));
            heading.into_iter().chain(keys(table))
        })
        .collect()
}

/// The keys whose `table.key` path holds `query`, ignoring case, each table under its heading.
pub(super) fn filtered_rows(
    tables: impl IntoIterator<Item = &'static SettingsTable>,
    query: &str,
) -> Vec<PlainRow> {
    let query = query.to_lowercase();
    let mut rows = Vec::new();
    for table in tables {
        let matched: Vec<PlainRow> = keys(table)
            .filter(|row| match row {
                PlainRow::Key { table, field, .. } => {
                    key_path(table, field).to_lowercase().contains(&query)
                }
                PlainRow::Heading(_) => false,
            })
            .collect();
        if !matched.is_empty() {
            rows.push(PlainRow::Heading(table.path));
            rows.extend(matched);
        }
    }
    rows
}

/// A heading as a table header, `[agent.messaging]`, or nothing at the top level.
pub(super) fn heading(table: &[&str]) -> String {
    match table.is_empty() {
        true => String::new(),
        false => format!("[{}]", table.join(TABLE_SEPARATOR)),
    }
}

#[cfg(test)]
mod tests {
    use caudra_config::settings::SectionId;

    use super::*;

    const MESSAGING: &[&str] = &["agent", "messaging"];

    fn agent_tables() -> &'static [SettingsTable] {
        SectionId::Agent.section().tables
    }

    #[test]
    fn only_a_later_table_gets_a_heading() {
        let rows = tab_rows(agent_tables());
        assert!(rows[0].is_key());
        let headings: Vec<_> = rows
            .iter()
            .filter_map(|row| match row {
                PlainRow::Heading(table) => Some(*table),
                PlainRow::Key { .. } => None,
            })
            .collect();
        assert_eq!(headings, [MESSAGING]);
    }

    #[test]
    fn a_filter_matches_the_table_path_and_heads_each_table() {
        let rows = filtered_rows(agent_tables(), "MESSAGING.IN");
        assert!(matches!(rows[0], PlainRow::Heading(MESSAGING)));
        assert!(rows.len() > 1);
        assert!(rows[1..].iter().all(|row| matches!(
            row,
            PlainRow::Key { table: MESSAGING, field, .. } if field.name.starts_with("in")
        )));
    }
}
