//! Schema 82: messaging names take a `peer_` prefix. Every column and JSON
//! path that held a bare name the old grammar allowed names the same session
//! or agent by its prefixed spelling. Anything else stays as it is: a value
//! already prefixed, an id, and a bare name the new grammar cannot spell,
//! such as one with a double or trailing hyphen.

use rusqlite::types::Value;
use rusqlite::{Transaction, params};

use super::SessionError;
use crate::id::{MAX_PEER_NAME_BODY, PeerNameId};

pub(super) const VERSION: i64 = 82;
const ADDRESS_PREFIX: &str = "@";
const AGENT_SEPARATOR: char = '#';
const EVERY_ROW: &str = "1";
const SESSION_BINDINGS: &str = "service = 'session'";
/// Each column that holds a messaging name, the rows of it that do, and how.
const NAME_COLUMNS: [(&str, &str, &str, Spelling); 6] = [
    ("agent_aliases", "alias", EVERY_ROW, Spelling::Bare),
    ("messages", "sender_handle", EVERY_ROW, Spelling::Bare),
    ("deliveries", "recipient_handle", EVERY_ROW, Spelling::Bare),
    ("group_work", "owner_handle", EVERY_ROW, Spelling::Bare),
    ("work_attempts", "owner_handle", EVERY_ROW, Spelling::Bare),
    ("app_bindings", "role", SESSION_BINDINGS, Spelling::Address),
];
/// Each JSON column that holds messaging names at a path, a name or a list
/// of them, with the key of its rows, and how it spells them.
const NAME_PATHS: [(&str, &str, &str, &str, Spelling); 3] = [
    (
        "mail_tokens",
        "token_id",
        "scopes",
        "$.aliases",
        Spelling::Typed,
    ),
    (
        "mail_subscriptions",
        "subscription_id",
        "filter",
        "$.agents",
        Spelling::Typed,
    ),
    (
        "sessions",
        "id",
        "metadata",
        "$.peer_controls.handle",
        Spelling::Bare,
    ),
];

#[derive(Clone, Copy)]
enum Spelling {
    /// The name alone.
    Bare,
    /// `@` and the name.
    Address,
    /// The name as a person typed it: with or without its `@`, alone or
    /// with the agent a reclaimed name needs, as `name#agt_...`.
    Typed,
}

impl Spelling {
    /// `stored` naming its session or agent by the prefixed name, when it
    /// named one by a bare name.
    fn prefixed(self, stored: &str) -> Option<String> {
        let (at, rest) = match (self, stored.strip_prefix(ADDRESS_PREFIX)) {
            (Self::Bare, _) => ("", stored),
            (Self::Address | Self::Typed, Some(rest)) => (ADDRESS_PREFIX, rest),
            (Self::Address, None) => return None,
            (Self::Typed, None) => ("", stored),
        };
        let (name, agent) = match self {
            Self::Typed => rest
                .find(AGENT_SEPARATOR)
                .map_or((rest, ""), |separator| rest.split_at(separator)),
            Self::Bare | Self::Address => (rest, ""),
        };
        prefixed_name(name).map(|name| format!("{at}{name}{agent}"))
    }
}

pub(super) fn prefix_stored(transaction: &Transaction<'_>) -> Result<(), SessionError> {
    let mut rows = 0;
    for (table, column, scope, spelling) in NAME_COLUMNS {
        let stored = transaction
            .prepare(&format!(
                "SELECT DISTINCT {column} FROM {table} WHERE {column} IS NOT NULL AND {scope}"
            ))?
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        let mut update = transaction.prepare(&format!(
            "UPDATE OR IGNORE {table} SET {column} = ?2 WHERE {column} = ?1 AND {scope}"
        ))?;
        for bare in stored {
            if let Some(prefixed) = spelling.prefixed(&bare) {
                rows += update.execute(params![bare, prefixed])?;
            }
        }
    }
    let mut entries = 0;
    for (table, key, column, path, spelling) in NAME_PATHS {
        let stored = transaction
            .prepare(&format!(
                "SELECT t.{key}, j.fullkey, j.value FROM {table} t, json_each(t.{column}, '{path}') j
                 WHERE j.type = 'text'"
            ))?
            .query_map([], |row| {
                Ok((
                    row.get::<_, Value>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        let mut update = transaction.prepare(&format!(
            "UPDATE {table} SET {column} = json_set({column}, ?2, ?3) WHERE {key} = ?1"
        ))?;
        for (row, element, bare) in stored {
            if let Some(prefixed) = spelling.prefixed(&bare) {
                entries += update.execute(params![row, element, prefixed])?;
            }
        }
    }
    tracing::info!(
        rows,
        entries,
        "gave stored messaging names their peer_ prefix"
    );
    Ok(())
}

/// `name` with its prefix, when the old grammar allowed it bare: 1 to 32
/// lowercase letters, digits and hyphens, starting with a letter or digit,
/// and the new grammar reads it.
fn prefixed_name(name: &str) -> Option<String> {
    let bare = name.len() <= MAX_PEER_NAME_BODY
        && name
            .bytes()
            .next()
            .is_some_and(|first| first.is_ascii_lowercase() || first.is_ascii_digit())
        && name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-');
    bare.then(|| name.parse::<PeerNameId>().ok())
        .flatten()
        .map(PeerNameId::into_string)
}

#[cfg(test)]
mod tests {
    use rusqlite::Connection;
    use serde_json::{Value as Json, json};
    use tempfile::TempDir;
    use test_case::test_case;

    use super::super::SessionDatabase;
    use super::*;
    use crate::StateDir;
    use crate::agents::{AgentRegistry, NewAgent, Resolution};
    use crate::id::AgentId;

    const PREVIOUS_VERSION: i64 = VERSION - 1;
    const LIVE: &str = "ci-watcher";
    const LIVE_NAME: &str = "peer_ci-watcher";
    const RETIRED: &str = "night-owl";
    const RETIRED_NAME: &str = "peer_night-owl";
    const UNSPELLED: &str = "ci--watch";
    const AGENT: &str = "agt_01kc7m6a2sf6q9t6v4q8y2m1rd";
    const NODE: &str = "node_38phrs88j1p40fz73ewyzqpehv";
    const NOW_MS: u64 = 1_000;
    const STORED_NAMES: [&str; 9] = [
        "SELECT alias FROM agent_aliases ORDER BY alias",
        "SELECT sender_handle FROM messages ORDER BY seq",
        "SELECT recipient_handle FROM deliveries ORDER BY recipient_session",
        "SELECT owner_handle FROM group_work ORDER BY id",
        "SELECT owner_handle FROM work_attempts ORDER BY attempt",
        "SELECT role FROM app_bindings ORDER BY service",
        "SELECT metadata ->> '$.peer_controls.handle' FROM sessions",
        "SELECT scopes FROM mail_tokens",
        "SELECT filter FROM mail_subscriptions",
    ];

    #[test_case(Spelling::Bare, LIVE, Some(LIVE_NAME) ; "a_bare_name")]
    #[test_case(Spelling::Bare, LIVE_NAME, None ; "a_prefixed_name")]
    #[test_case(Spelling::Bare, UNSPELLED, None ; "a_name_the_new_grammar_cannot_spell")]
    #[test_case(Spelling::Bare, "a-name-longer-than-thirty-two-bytes", None ; "a_name_past_the_old_bound")]
    #[test_case(Spelling::Bare, "-ci", None ; "a_leading_hyphen")]
    #[test_case(Spelling::Bare, "@ci-watcher", None ; "an_address_where_a_name_belongs")]
    #[test_case(Spelling::Address, "@ci-watcher", Some("@peer_ci-watcher") ; "an_address")]
    #[test_case(Spelling::Address, LIVE, None ; "a_name_where_an_address_belongs")]
    #[test_case(Spelling::Typed, LIVE, Some(LIVE_NAME) ; "a_typed_name")]
    #[test_case(Spelling::Typed, "@ci-watcher", Some("@peer_ci-watcher") ; "a_typed_address")]
    #[test_case(Spelling::Typed, "@ci-watcher#agt_x", Some("@peer_ci-watcher#agt_x") ; "a_typed_address_naming_its_agent")]
    #[test_case(Spelling::Typed, AGENT, None ; "an_agent_id")]
    fn bare_names_gain_the_prefix_and_nothing_else_changes(
        spelling: Spelling,
        stored: &str,
        expected: Option<&str>,
    ) {
        assert_eq!(spelling.prefixed(stored).as_deref(), expected);
    }

    fn stored_names(connection: &Connection) -> Vec<Vec<Option<String>>> {
        STORED_NAMES
            .iter()
            .map(|query| {
                connection
                    .prepare(query)
                    .unwrap()
                    .query_map([], |row| row.get(0))
                    .unwrap()
                    .collect::<Result<_, _>>()
                    .unwrap()
            })
            .collect()
    }

    fn agent(registry: &mut AgentRegistry, alias: &str) -> AgentId {
        let id = AgentId::generate();
        registry
            .register(&NewAgent {
                id,
                node: NODE.into(),
                origin_hub: NODE.into(),
                generated: false,
                created_ms: NOW_MS,
            })
            .unwrap();
        registry.bind_alias(alias, &id, NOW_MS).unwrap();
        id
    }

    fn seed(connection: &Connection) {
        connection
            .execute_batch(&format!(
                "INSERT INTO messages (sender_route, message_id, kind, sender_session, sender_name, \
                     sender_handle, sender_mode, sender_permission, external, text, created_ms) \
                     VALUES ('route', 'pmsg_one', 'direct', 'ses_one', 'one', '{LIVE}', 'build', \
                     'ask', 0, 'hello', 0);
                 INSERT INTO deliveries (seq, recipient_session, recipient_handle, status, updated_ms) \
                     VALUES (last_insert_rowid(), 'ses_two', '{RETIRED}', 'delivered', 0);
                 INSERT INTO work_groups (name, patterns, concurrency, max_attempts, max_backlog, \
                     paused, created_ms, updated_ms) VALUES ('reviewers', '[]', 1, 1, 1, 0, 0, 0);
                 INSERT INTO group_work (group_id, seq, name, state, attempts, available_ms, \
                     owner_session, owner_handle, created_ms, updated_ms) \
                     SELECT last_insert_rowid(), max(seq), 'work-one', 'completed', 1, 0, \
                     'ses_two', '{LIVE}', 0, 0 FROM messages;
                 INSERT INTO work_attempts (work_id, attempt, owner_session, owner_handle, started_ms) \
                     VALUES (last_insert_rowid(), 1, 'ses_two', '{LIVE}', 0);
                 INSERT INTO app_installations (id, name, created_at, updated_at) \
                     VALUES (x'01', 'triage', 0, 0);
                 INSERT INTO app_bindings (installation, role, service, connection, label, identity, \
                     granted_methods, revision, granted_at) VALUES \
                     (x'01', '@{LIVE}', 'session', 'ses_two', 'two', '', '[]', 'r1', 0), \
                     (x'01', '{LIVE}', 'github', 'work', 'work', '', '[]', 'r1', 0);
                 INSERT INTO sessions (id, format_version, title, cwd, model, created_at, updated_at, \
                     token_usage, metadata) VALUES (randomblob(16), 1, 'one', '/', 'model', 0, 0, '{{}}', \
                     json_object('peer_controls', json_object('handle', '{LIVE}', 'topics', \
                     json_array('ci.*'))));
                 INSERT INTO mail_tokens (token_id, label, secret_hash, scopes, policy, \
                     rate_per_minute, daily_messages, daily_bytes, created_ms) VALUES ('mtk_one', \
                     'ci', randomblob(32), '{}', 'accept', 1, 1, 1, 0);
                 INSERT INTO mail_subscriptions (subscription_id, token_id, filter, acked_seq, \
                     generation, created_ms, last_seen_ms) VALUES ('sub_one', 'mtk_one', '{}', 0, 1, \
                     0, 0);",
                json!({
                    "aliases": [LIVE, format!("@{RETIRED}"), format!("{LIVE}#{AGENT}"), UNSPELLED],
                    "topics": ["ci.*"],
                }),
                json!({"agents": [format!("@{LIVE}"), AGENT], "kinds": ["topic"]}),
            ))
            .unwrap();
    }

    #[test]
    fn bare_names_stored_before_the_upgrade_gain_the_prefix_and_stay_retired() {
        let temp = TempDir::new().unwrap();
        let state = StateDir::from_path(temp.path().to_path_buf());
        let mut registry = AgentRegistry::open(&state).unwrap();
        let live = agent(&mut registry, LIVE);
        let retired = agent(&mut registry, RETIRED);
        let unspelled = agent(&mut registry, UNSPELLED);
        registry.retire_alias(RETIRED, NOW_MS).unwrap();
        drop(registry);
        let database = SessionDatabase::open_state(&state).unwrap();
        seed(&database.connection);
        let seeded = stored_names(&database.connection);
        database
            .connection
            .execute_batch(concat!(
                template_mirrors_downgrade!(),
                hub_firewall_profiles_downgrade!(),
                computer_lifecycles_downgrade!(),
                computers_downgrade!(),
                session_projections_downgrade!(),
                agent_holder_downgrade!(),
                endpoint_usage_downgrade!(),
                reasoning_estimated_downgrade!(),
                provider_account_tables_downgrade!(),
                efficiency_downgrade!(),
                peer_names_downgrade!()
            ))
            .unwrap();
        database
            .connection
            .pragma_update(None, "user_version", PREVIOUS_VERSION)
            .unwrap();
        drop(database);

        let migrated = SessionDatabase::open_state(&state).unwrap();
        let names = stored_names(&migrated.connection);
        let parsed =
            |text: &Option<String>| serde_json::from_str::<Json>(text.as_deref().unwrap()).unwrap();
        assert_eq!(
            names[0],
            [
                Some(UNSPELLED.into()),
                Some(LIVE_NAME.into()),
                Some(RETIRED_NAME.into())
            ]
        );
        assert_eq!(
            names[1..5],
            [
                vec![Some(LIVE_NAME.into())],
                vec![Some(RETIRED_NAME.into())],
                vec![Some(LIVE_NAME.into())],
                vec![Some(LIVE_NAME.into())]
            ]
        );
        assert_eq!(names[5], [Some(LIVE.into()), Some(format!("@{LIVE_NAME}"))]);
        assert_eq!(names[6], [Some(LIVE_NAME.into())]);
        assert_eq!(
            parsed(&names[7][0]),
            json!({
                "aliases": [LIVE_NAME, format!("@{RETIRED_NAME}"), format!("{LIVE_NAME}#{AGENT}"), UNSPELLED],
                "topics": ["ci.*"],
            })
        );
        assert_eq!(
            parsed(&names[8][0]),
            json!({"agents": [format!("@{LIVE_NAME}"), AGENT], "kinds": ["topic"]})
        );
        drop(migrated);

        let registry = AgentRegistry::open(&state).unwrap();
        assert!(matches!(
            registry.resolve(LIVE_NAME, None).unwrap(),
            Resolution::Agent { agent, .. } if agent.id == live
        ));
        assert_eq!(
            registry.resolve(RETIRED_NAME, None).unwrap(),
            Resolution::Retired { agent: retired }
        );
        assert!(matches!(
            registry.resolve(UNSPELLED, None).unwrap(),
            Resolution::Agent { agent, .. } if agent.id == unspelled
        ));
        drop(registry);

        let database = SessionDatabase::open_state(&state).unwrap();
        database
            .connection
            .execute_batch(peer_names_downgrade!())
            .unwrap();
        assert_eq!(stored_names(&database.connection), seeded);
    }
}
