//! When a change to a key of the global or project `caudra.toml` takes effect.

use serde::Serialize;

use super::field::TABLE_SEPARATOR;

/// The tables every session screens, fetches or searches with as soon as the file is saved.
const NOW_TABLES: [&str; 3] = ["decisions", "web", "websearch"];
/// Keys that apply as soon as the file is saved, in a table whose other keys wait. A key
/// may be a dotted path into the table.
pub const NOW_KEYS: [(&str, &str); 4] = [
    ("ui", "show_decisions"),
    ("plugins", "skill.pstack"),
    ("plugins", "skill.mattpocock"),
    ("plugins", "skill.emil"),
];
/// The tables whose settings a session adopts at its next turn.
const LIVE_TABLES: [&str; 2] = ["agent", "autopilot"];
/// The table read once, at startup.
const STARTUP_TABLE: &str = "experimental";
const NOW_SUFFIX: &str = "at once";
const LIVE_SUFFIX: &str = "from the next turn";
const RELOAD_SUFFIX: &str = "after /reload";
const RESTART_SUFFIX: &str = "after a restart";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ApplyTiming {
    Now,
    NextTurn,
    Reload,
    Restart,
}

impl ApplyTiming {
    /// In the order a note lists them, which is also their discriminant order.
    pub const ALL: [Self; 4] = [Self::Now, Self::NextTurn, Self::Reload, Self::Restart];

    /// How a sentence ends that says when the change applies, such as `after /reload`.
    pub const fn suffix(self) -> &'static str {
        match self {
            Self::Now => NOW_SUFFIX,
            Self::NextTurn => LIVE_SUFFIX,
            Self::Reload => RELOAD_SUFFIX,
            Self::Restart => RESTART_SUFFIX,
        }
    }
}

/// When `key` of the top-level table `table` applies: `[decisions]`, `[web]`, `[websearch]` and
/// the [`NOW_KEYS`] at once, `[agent]` and `[autopilot]` from the next turn, `[experimental]`
/// after a restart, everything else after `/reload`. A top-level key is its own `table` with an
/// empty `key`, and `key` may be a dotted path into the table.
pub fn apply_timing(table: &str, key: &str) -> ApplyTiming {
    if NOW_TABLES.contains(&table) || NOW_KEYS.contains(&(table, key)) {
        ApplyTiming::Now
    } else if LIVE_TABLES.contains(&table) {
        ApplyTiming::NextTurn
    } else if table == STARTUP_TABLE {
        ApplyTiming::Restart
    } else {
        ApplyTiming::Reload
    }
}

/// When a change to `key` of the table at `table` applies.
pub fn timing_of(table: &[&str], key: &str) -> ApplyTiming {
    match table.split_first() {
        None => apply_timing(key, ""),
        Some((top, rest)) => {
            let path = rest
                .iter()
                .copied()
                .chain([key])
                .collect::<Vec<_>>()
                .join(TABLE_SEPARATOR);
            apply_timing(top, &path)
        }
    }
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    const UI: &[&str] = &["ui"];
    const MESSAGING: &[&str] = &["agent", "messaging"];
    const SKILL: &[&str] = &["plugins", "skill"];

    #[test_case(UI, "show_decisions", ApplyTiming::Now; "a_key_that_applies_at_once")]
    #[test_case(SKILL, "pstack", ApplyTiming::Now; "a_nested_key_that_applies_at_once")]
    #[test_case(UI, "theme", ApplyTiming::Reload; "a_ui_key")]
    #[test_case(MESSAGING, "inbound", ApplyTiming::NextTurn; "a_nested_agent_table")]
    #[test_case(&[], "always_yolo", ApplyTiming::Reload; "a_top_level_key")]
    #[test_case(&["experimental"], "serve", ApplyTiming::Restart; "a_startup_switch")]
    fn timing_follows_the_table(table: &[&str], key: &str, expected: ApplyTiming) {
        assert_eq!(timing_of(table, key), expected);
    }
}
