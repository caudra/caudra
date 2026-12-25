//! Schema 73: link nodes and hubs go by `node_` ids, made from the first half
//! of the key digest their legacy ids spelled whole. Every column and hub
//! selection that held a legacy id, alone or within a longer value, names
//! the same node by its new one. A value that is no legacy id, such as
//! `self` or a label, stays as it is.

use rusqlite::{OptionalExtension, Transaction, params};
use serde_json::Value;

use super::{STATE_SCOPE_GLOBAL, SessionError};
use crate::active_endpoint::{HUB_SELECTION_PREFIX, HUB_SELECTION_SEPARATOR};
use crate::chains::TURN_KEY_NODE_SEPARATOR;
use crate::decisions::ACTIVE_DECISION_ENDPOINT;
use crate::embeddings::ACTIVE_EMBEDDING_ENDPOINT;
use crate::id::{Node, canonical_id};
use crate::messages::{PRINCIPAL_NODE_SEPARATOR, SCRIPT_PRINCIPAL, SESSION_PRINCIPAL};
use crate::provider_accounts::ACTIVE_PROVIDER_ACCOUNT_SELECTIONS;

pub(super) const VERSION: i64 = 73;
const TURN_KEY: Spelling = Spelling::Within {
    prefixes: &[""],
    separator: TURN_KEY_NODE_SEPARATOR,
};
const PRINCIPAL: Spelling = Spelling::Within {
    prefixes: &[SESSION_PRINCIPAL, SCRIPT_PRINCIPAL],
    separator: PRINCIPAL_NODE_SEPARATOR,
};
const HUB_SELECTION: Spelling = Spelling::Within {
    prefixes: &[HUB_SELECTION_PREFIX],
    separator: HUB_SELECTION_SEPARATOR,
};
/// Each column that names a node or a hub, and how.
const NODE_COLUMNS: [(&str, &str, Spelling); 14] = [
    ("agents", "node", Spelling::Whole),
    ("agents", "origin_hub", Spelling::Whole),
    ("messages", "sender_node", Spelling::Whole),
    ("messages", "sender_principal", PRINCIPAL),
    ("commissions", "live_node", Spelling::Whole),
    ("spend_owed", "node", Spelling::Whole),
    ("spend_reports", "turn_key", TURN_KEY),
    ("mail_requests", "principal", PRINCIPAL),
    ("memory_sync_members", "node", Spelling::Whole),
    ("memory_sync_applied", "node", Spelling::Whole),
    ("memory_sync_floors", "node", Spelling::Whole),
    ("memory_sync_accepted", "hub", Spelling::Whole),
    ("memory_sync_offers", "hub", Spelling::Whole),
    ("memory_sync_forgotten", "peer", Spelling::Whole),
];
/// The global state rows that hold hub selections: one selection, or a map
/// of providers to theirs.
const SELECTION_ROWS: [&str; 3] = [
    ACTIVE_PROVIDER_ACCOUNT_SELECTIONS.name,
    ACTIVE_DECISION_ENDPOINT.row(),
    ACTIVE_EMBEDDING_ENDPOINT.row(),
];

/// How a stored value names a node: as the whole value, or after one of
/// `prefixes` and up to `separator`, with whatever follows kept.
#[derive(Clone, Copy)]
enum Spelling {
    Whole,
    Within {
        prefixes: &'static [&'static str],
        separator: char,
    },
}

impl Spelling {
    /// `stored` naming its node by its new id, when it named one by a
    /// legacy id.
    fn renamed(self, stored: &str) -> Option<String> {
        match self {
            Self::Whole => renamed_node(stored),
            Self::Within {
                prefixes,
                separator,
            } => prefixes.iter().find_map(|prefix| {
                let (node, rest) = stored.strip_prefix(prefix)?.split_once(separator)?;
                renamed_node(node).map(|node| format!("{prefix}{node}{separator}{rest}"))
            }),
        }
    }
}

pub(super) fn rename_stored(transaction: &Transaction<'_>) -> Result<(), SessionError> {
    let mut rows = 0;
    for (table, column, spelling) in NODE_COLUMNS {
        let stored = transaction
            .prepare(&format!(
                "SELECT DISTINCT {column} FROM {table} WHERE {column} IS NOT NULL"
            ))?
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        let mut update = transaction.prepare(&format!(
            "UPDATE {table} SET {column} = ?2 WHERE {column} = ?1"
        ))?;
        for legacy in stored {
            if let Some(renamed) = spelling.renamed(&legacy) {
                rows += update.execute(params![legacy, renamed])?;
            }
        }
    }
    let selections = rename_hub_selections(transaction)?;
    tracing::info!(rows, selections, "named link nodes by their node ids");
    Ok(())
}

/// Renames the hub of every hub selection the selection rows hold, and
/// answers how many rows changed.
fn rename_hub_selections(transaction: &Transaction<'_>) -> Result<usize, SessionError> {
    let mut renamed = 0;
    for key in SELECTION_ROWS {
        let Some(value) = transaction
            .query_row(
                "SELECT value FROM state WHERE scope = ?1 AND key = ?2",
                params![STATE_SCOPE_GLOBAL, key],
                |row| row.get::<_, String>(0),
            )
            .optional()?
        else {
            continue;
        };
        let Ok(mut value) = serde_json::from_str::<Value>(&value) else {
            continue;
        };
        let changed = match &mut value {
            Value::Object(selections) => {
                selections.values_mut().fold(false, |changed, selection| {
                    rename_selection(selection) | changed
                })
            }
            selection => rename_selection(selection),
        };
        if changed {
            renamed += transaction.execute(
                "UPDATE state SET value = ?3 WHERE scope = ?1 AND key = ?2",
                params![STATE_SCOPE_GLOBAL, key, value.to_string()],
            )?;
        }
    }
    Ok(renamed)
}

/// Renames the hub of `selection` when it is a hub selection, and answers
/// whether it changed.
fn rename_selection(selection: &mut Value) -> bool {
    let Value::String(text) = selection else {
        return false;
    };
    HUB_SELECTION.renamed(text).is_some_and(|renamed| {
        *text = renamed;
        true
    })
}

fn renamed_node(node: &str) -> Option<String> {
    let renamed = canonical_id::<Node>(node);
    (renamed != node).then_some(renamed)
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::super::SessionDatabase;
    use super::*;
    use crate::StateDir;
    use crate::active_endpoint::EndpointSelection;
    use crate::chains::{Chains, Charge, Spend, SpendReport};
    use crate::input_history::InputHistory;
    use crate::memory_collections::{GLOBAL_DIR, SCOPE_SEPARATOR};
    use crate::memory_journal::{Forgot, MemoryJournal};
    use crate::messages::{
        Attempt, MessageAudience, MessageLog, MessageSender, NewMessage, RequestKey,
        RequestNamespace, Reserved, Retention,
    };
    use crate::provider_accounts::{
        ProviderAccountName, SavedSelection, persist_saved_selection, read_saved_selection,
    };

    const PREVIOUS_VERSION: i64 = VERSION - 1;
    const LEGACY_NODE: &str = "aLRxlCJBsQD_nG7nv3s6O5meCw9QWEyLt6OaKRAMFo0";
    const NODE_ID: &str = "node_38phrs88j1p40fz73ewyzqpehv";
    const NOW_MS: u64 = 1_000;
    const SESSION: &str = "ses_sender";
    const HOOK_SUFFIX: &str = "/hook:triage";
    const SCRIPT_LABEL: &str = "nightly";
    const AGENT_PRINCIPAL: &str = "agent:agt_linked";
    const RETRY_KEY: &str = "retry-1";
    const RESULT: &str = "{\"settled\":true}";
    const DIGEST: [u8; 32] = [7; 32];
    const TURN: &str = "ses_sender/turn-1";
    const ROUTE: &str = "host:ses_sender:generation";
    const ROOT_MESSAGE: &str = "root-1";
    const TOPIC: &str = "ci.failures";
    const PROVIDER: &str = "anthropic";
    const PROVIDER_ACCOUNT: &str = "work";
    const ENDPOINT: &str = "tunnel";
    const HISTORY_ENTRIES: usize = 10;
    const SHARED_COLLECTION: &str = "shared";
    const ACCEPTED_COLLECTION: &str = "accepted";
    const NODE_NOTE: &str = "from-node.md";
    const HUB_NOTE: &str = "from-hub.md";
    const NODE_SOURCE: &str = "node";
    const HUB_SOURCE: &str = "hub";
    const AUTHORITY: i64 = 1;
    const REPLAYED: &str = "a retry under the key the sender used before the upgrade must replay";
    const CHARGED_ONCE: &str = "a turn reported before the upgrade must not be charged again";
    const RESUMED: &str =
        "a Forget cut short before the upgrade must still run under its authority";

    fn state() -> (TempDir, StateDir) {
        let temp = TempDir::new().unwrap();
        let state = StateDir::from_path(temp.path().to_path_buf());
        (temp, state)
    }

    /// Takes the database at `state` back to the schema before this one and
    /// opens it again, which renames what it stored.
    fn upgrade(state: &StateDir) {
        let database = SessionDatabase::open_state(state).unwrap();
        database
            .connection
            .execute_batch(concat!(
                memory_collections_downgrade!(),
                speed_samples_downgrade!(),
                project_registry_downgrade!(),
                app_session_uses_downgrade!()
            ))
            .unwrap();
        database
            .connection
            .pragma_update(None, "user_version", PREVIOUS_VERSION)
            .unwrap();
        drop(database);
        SessionDatabase::open_state(state).unwrap();
    }

    fn retention() -> Retention {
        Retention {
            days: 30,
            max_messages: 1_000,
        }
    }

    fn session_principal(node: &str) -> String {
        format!("{SESSION_PRINCIPAL}{node}{PRINCIPAL_NODE_SEPARATOR}{SESSION}")
    }

    fn request_key(principal: String) -> RequestKey {
        RequestKey {
            principal,
            namespace: RequestNamespace::Caller,
            key: RETRY_KEY.to_owned(),
        }
    }

    fn turn(node: &str) -> SpendReport {
        SpendReport {
            turn_key: format!("{node}{TURN_KEY_NODE_SEPARATOR}{TURN}"),
            agent: None,
            chain_id: None,
            spend: Spend {
                micros: 1,
                turns: 1,
            },
        }
    }

    fn root_message() -> NewMessage {
        NewMessage {
            message_id: ROOT_MESSAGE.to_owned(),
            audience: MessageAudience::Topic(TOPIC.to_owned()),
            sender: MessageSender {
                route: ROUTE.to_owned(),
                session: SESSION.to_owned(),
                name: SESSION.to_owned(),
                handle: None,
                cwd: None,
                mode: String::new(),
                permission: String::new(),
                external: false,
                hook: None,
                node: Some(LEGACY_NODE.to_owned()),
                token: None,
                node_label: None,
                hold: false,
                space: None,
            },
            text: TOPIC.to_owned(),
            reply_to: None,
            created_ms: NOW_MS,
            thread: None,
        }
    }

    fn collection_scope(collection: &str) -> String {
        format!("{GLOBAL_DIR}{SCOPE_SEPARATOR}{collection}")
    }

    #[test]
    fn a_keyed_retry_from_before_the_upgrade_replays() {
        let (_temp, state) = state();
        let attempt = Attempt {
            run: RETRY_KEY,
            now_ms: NOW_MS,
        };
        let mut log = MessageLog::open(&state, &retention(), NOW_MS).unwrap();
        let legacy = request_key(session_principal(LEGACY_NODE));
        let mut requests = log.requests();
        assert_eq!(
            requests.reserve(&legacy, &DIGEST, &attempt).unwrap(),
            Reserved::Fresh
        );
        assert!(requests.settle(&legacy, RESULT).unwrap());
        drop(log);

        upgrade(&state);

        let mut log = MessageLog::open(&state, &retention(), NOW_MS).unwrap();
        let reserved = log
            .requests()
            .reserve(&request_key(session_principal(NODE_ID)), &DIGEST, &attempt)
            .unwrap();
        assert_eq!(
            reserved,
            Reserved::Replay {
                result: RESULT.to_owned(),
                envelope: None,
            },
            "{REPLAYED}"
        );
    }

    #[test]
    fn a_thread_root_names_its_author_by_node_id_after_the_upgrade() {
        let (_temp, state) = state();
        let mut log = MessageLog::open(&state, &retention(), NOW_MS).unwrap();
        log.record_fan_out(
            &root_message(),
            Some(&session_principal(LEGACY_NODE)),
            &[],
            usize::MAX,
            0,
            None,
        )
        .unwrap();
        drop(log);

        upgrade(&state);

        let log = MessageLog::open(&state, &retention(), NOW_MS).unwrap();
        let thread = log.thread_of(ROUTE, ROOT_MESSAGE).unwrap().unwrap();
        assert_eq!(thread.root_principal, Some(session_principal(NODE_ID)));
        assert_eq!(thread.root.message.sender.node.as_deref(), Some(NODE_ID));
    }

    #[test]
    fn a_turn_reported_before_the_upgrade_is_a_duplicate_after_it() {
        let (_temp, state) = state();
        let mut chains = Chains::open(&state).unwrap();
        assert_eq!(
            chains.report(&turn(LEGACY_NODE), NOW_MS).unwrap(),
            Charge::Charged
        );
        drop(chains);

        upgrade(&state);

        let mut chains = Chains::open(&state).unwrap();
        assert_eq!(
            chains.report(&turn(NODE_ID), NOW_MS).unwrap(),
            Charge::Duplicate,
            "{CHARGED_ONCE}"
        );
    }

    #[test]
    fn forgets_cut_short_before_the_upgrade_run_after_it() {
        let (_temp, state) = state();
        let database = SessionDatabase::open_state(&state).unwrap();
        database
            .connection
            .execute_batch(&format!(
                "INSERT INTO memory_sync_members (epoch, collection, node) \
                     VALUES ({AUTHORITY}, '{SHARED_COLLECTION}', '{LEGACY_NODE}');
                 INSERT INTO memory_sync_accepted (collection, hub, accepted_ms, generation) \
                     VALUES ('{ACCEPTED_COLLECTION}', '{LEGACY_NODE}', 0, {AUTHORITY});
                 INSERT INTO memory_sync_forgotten \
                     (scope, name, source, peer, op, digest, version, authority) VALUES \
                     ('{}', '{NODE_NOTE}', '{NODE_SOURCE}', '{LEGACY_NODE}', 1, zeroblob(32), 0, \
                         {AUTHORITY}), \
                     ('{}', '{HUB_NOTE}', '{HUB_SOURCE}', '{LEGACY_NODE}', NULL, NULL, 1, \
                         {AUTHORITY});",
                collection_scope(SHARED_COLLECTION),
                collection_scope(ACCEPTED_COLLECTION),
            ))
            .unwrap();
        drop(database);

        upgrade(&state);

        let journal = MemoryJournal::open(&state).unwrap();
        for collection in [SHARED_COLLECTION, ACCEPTED_COLLECTION] {
            let scope = collection_scope(collection);
            let intents = journal.forget_intents(&scope).unwrap();
            assert_eq!(intents.len(), 1);
            let forgot = journal
                .finish_forget(&scope, &intents[0], || Ok(()))
                .unwrap();
            assert!(
                !matches!(forgot, Forgot::Refused),
                "{RESUMED}: {collection}"
            );
        }
    }

    #[test]
    fn principals_keep_their_suffix_and_other_principals_stay() {
        let legacy_hook = format!("{}{HOOK_SUFFIX}", session_principal(LEGACY_NODE));
        let legacy_script =
            format!("{SCRIPT_PRINCIPAL}{LEGACY_NODE}{PRINCIPAL_NODE_SEPARATOR}{SCRIPT_LABEL}");
        assert_eq!(
            PRINCIPAL.renamed(&legacy_hook),
            Some(format!("{}{HOOK_SUFFIX}", session_principal(NODE_ID)))
        );
        assert_eq!(
            PRINCIPAL.renamed(&legacy_script),
            Some(format!(
                "{SCRIPT_PRINCIPAL}{NODE_ID}{PRINCIPAL_NODE_SEPARATOR}{SCRIPT_LABEL}"
            ))
        );
        assert_eq!(PRINCIPAL.renamed(AGENT_PRINCIPAL), None);
        assert_eq!(PRINCIPAL.renamed(&session_principal(NODE_ID)), None);
    }

    /// Only the rows that hold hub selections change: the same text typed
    /// into the prompt stays as the user typed it.
    #[test]
    fn hub_selections_are_renamed_and_nothing_else() {
        let (_temp, state) = state();
        let provider_account = ProviderAccountName::new(PROVIDER_ACCOUNT).unwrap();
        persist_saved_selection(
            &state,
            PROVIDER,
            &SavedSelection::Hub {
                hub: LEGACY_NODE.to_owned(),
                provider_account: provider_account.clone(),
            },
        )
        .unwrap();
        let endpoint = EndpointSelection::Hub {
            hub: LEGACY_NODE.to_owned(),
            name: ENDPOINT.to_owned(),
        };
        ACTIVE_DECISION_ENDPOINT
            .persist_selection(&state, Some(&endpoint))
            .unwrap();
        let typed = endpoint.to_string();
        let mut history = InputHistory::load(&state, HISTORY_ENTRIES);
        history.push(typed.clone());
        history.save(&state).unwrap();

        upgrade(&state);

        assert_eq!(
            read_saved_selection(&state, PROVIDER),
            SavedSelection::Hub {
                hub: NODE_ID.to_owned(),
                provider_account,
            }
        );
        assert_eq!(
            ACTIVE_DECISION_ENDPOINT.selection(&state),
            Some(EndpointSelection::Hub {
                hub: NODE_ID.to_owned(),
                name: ENDPOINT.to_owned(),
            })
        );
        assert_eq!(ACTIVE_EMBEDDING_ENDPOINT.selection(&state), None);
        assert_eq!(
            InputHistory::load(&state, HISTORY_ENTRIES).get(0),
            Some(typed.as_str())
        );
    }
}
