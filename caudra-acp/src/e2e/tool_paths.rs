//! A session works in its own directory, whatever directory the process
//! serving it runs from: its writes land there, and every account of a call
//! names the path from there.

use std::env;
use std::fs;
use std::sync::Arc;

use caudra_providers::ContentBlock;
use caudra_workcell::WorkcellHost;
use serde_json::Value;
use tempfile::TempDir;

use super::{Host, Reply, isolated, params, update_kind, updates};
use crate::AcpParams;
use crate::server::CONNECTION_BUDGET_BYTES;
use crate::test_support::SELECTED_SPEC;

const PROJECT: &str = "elsewhere";
const PROMPT: &str = "write the notes";
const REPLY: &str = "written";
const CALL_ID: &str = "write-1";
const WRITTEN: &str = "notes/today.txt";
const CONTENT: &str = "ship it\n";
const WRITE_REPORT: &str = "wrote 1 line to notes/today.txt";
const ALLOW_ONCE: &str = "allow_once";

/// [`params`] whose sessions run Workcell's own tools in their directory, as
/// `caudra acp` builds them.
fn with_workcell_tools(mut params: AcpParams) -> AcpParams {
    let resolve = Arc::clone(&params.runtime_resolver);
    params.runtime_resolver = Arc::new(move |cwd, stored| {
        let runtime = resolve(cwd.clone(), stored)?;
        WorkcellHost::new(&cwd)
            .map_err(|error| error.to_string())?
            .register(&runtime.registry)
            .map_err(|error| error.to_string())?;
        Ok(runtime)
    });
    params
}

/// A `file_write` with a relative path, in a session whose directory is not
/// the one the process runs from, writes under the session's directory. The
/// call's title, its `rawOutput`, and the result the model reads all name
/// the file from there.
#[test]
fn a_relative_write_lands_in_the_sessions_directory_and_is_named_from_there() {
    isolated(|| {
        let launch = TempDir::new().unwrap();
        env::set_current_dir(launch.path()).unwrap();
        let host = Host::start_with(CONNECTION_BUDGET_BYTES, |models| {
            with_workcell_tools(params(SELECTED_SPEC, models))
        });
        let mut client = host.connect();
        let (cwd, script) = client.project(PROJECT);
        let (sid, _) = client.open(&cwd);
        script.reply(Reply::FileWrite {
            id: CALL_ID,
            path: WRITTEN,
            content: CONTENT,
        });
        script.reply(Reply::Text(REPLY));

        let id = client.prompt(&sid, PROMPT);
        let frames = client.turn(id, ALLOW_ONCE);
        let sent = script.last_sent();
        host.shutdown();

        let calls: Vec<&Value> = frames
            .iter()
            .filter(|frame| {
                matches!(
                    update_kind(frame),
                    Some(updates::TOOL_CALL | updates::TOOL_CALL_UPDATE)
                ) && frame["params"]["update"]["toolCallId"] == CALL_ID
            })
            .map(|frame| &frame["params"]["update"])
            .collect();
        let results: Vec<&str> = sent
            .iter()
            .flat_map(|message| &message.content)
            .filter_map(|block| match block {
                ContentBlock::ToolResult {
                    tool_use_id,
                    content,
                    ..
                } if tool_use_id == CALL_ID => Some(content.as_str()),
                _ => None,
            })
            .collect();
        let titles: Vec<&Value> = calls
            .iter()
            .filter_map(|update| update.get("title"))
            .collect();
        let raw_outputs: Vec<&Value> = calls
            .iter()
            .filter_map(|update| update.get("rawOutput"))
            .collect();
        assert_eq!(fs::read_to_string(cwd.join(WRITTEN)).unwrap(), CONTENT);
        assert!(!launch.path().join(WRITTEN).exists());
        assert!(!titles.is_empty(), "{calls:#?}");
        assert!(titles.iter().all(|title| *title == WRITTEN), "{calls:#?}");
        assert_eq!(raw_outputs, [WRITE_REPORT], "{calls:#?}");
        assert_eq!(results, [WRITE_REPORT]);
    });
}
