//! A session starts, reloads and forks on a start stack smaller than the
//! real one, so a start whose stack grows fails here, under its own name,
//! before it overflows a real start and takes every session test with it.

use serde_json::json;

use super::{Client, Reply, isolated_advising, methods, params};
use crate::lifecycle::START_STACK_BYTES;
use crate::test_support::SELECTED_SPEC;

/// The real start stack less an eighth, 1.75 MiB. A debug build peaks at
/// about 1.39 MiB here, so a start may grow by about 370 KiB before this
/// fails, and it fails while a real start still has 256 KiB to spare.
const GUARD_STACK_BYTES: usize = START_STACK_BYTES - START_STACK_BYTES / 8;
const OUTGREW: &str = "a session start, load or fork outgrew the guard stack. \
    Find the large future it now awaits inline and await it boxed, \
    `Box::pin(future).await`, as lifecycle.rs awaits `restore`. \
    Do not raise START_STACK_BYTES";
const PROJECT: &str = "stack";
const PROMPT: &str = "rename foo to bar";
const REPLY: &str = "Renamed.";
const END_TURN: &str = "end_turn";

#[test]
fn a_session_starts_reloads_and_forks_within_the_guard_stack() {
    isolated_advising(OUTGREW, || {
        let mut client = Client::serving(|models| {
            let mut params = params(SELECTED_SPEC, models);
            params.start_stack = Some(GUARD_STACK_BYTES);
            params
        });
        client.initialize();
        let (cwd, script) = client.project(PROJECT);
        let (sid, _) = client.open(&cwd);
        script.reply(Reply::Text(REPLY));
        let id = client.prompt(&sid, PROMPT);
        assert_eq!(client.response(id)["result"]["stopReason"], END_TURN);
        let close = client.request(methods::SESSION_CLOSE, json!({"sessionId": sid}));
        assert!(client.response(close)["result"].is_object());

        let loaded = client.load(&sid, &cwd).pop().unwrap();
        assert!(loaded["result"].is_object(), "{loaded}");
        let fork = client.request(
            methods::SESSION_FORK,
            json!({"sessionId": sid, "cwd": cwd, "mcpServers": []}),
        );
        let forked = client.response(fork);
        assert!(forked["result"]["sessionId"].is_string(), "{forked}");
    });
}
