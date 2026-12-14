use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use caudra_agent::session::prompt_submit::{
    PROMPT_SUBMIT_TIMEOUT, PluginContext, PromptSubmitHook, SubmittedPrompt,
};
use caudra_agent::tools::registry::BoxFuture;
use futures::future::join_all;
use mlua::{Function, Lua, RegistryKey, Table, Value as LuaValue};
use tracing::warn;

use crate::api::util::command::PROMPT_SUBMIT_ERR;
use crate::runtime::{Request, TaskScope, lock_cell, run_scoped, strip_traceback, until_abandoned};

const TEXT_FIELD: &str = "text";
const QUEUED_FIELD: &str = "queued";
const SESSION_ID_FIELD: &str = "session_id";
const MODEL_FIELD: &str = "model";
const MODE_FIELD: &str = "mode";
const AUDIENCE_FIELD: &str = "audience";
const CONTEXT_FIELD: &str = "context";
const INVALID_RESULT: &str = "the hook returned something other than nil or { context = \"...\" }";
const HOOK_FAILED: &str = "the hook failed";

/// The prompt submit hooks plugins registered, by plugin, and how many there are, which the
/// agent reads to skip the round trip when there are none.
#[derive(Default)]
pub(crate) struct PromptSubmits {
    by_plugin: BTreeMap<Arc<str>, Vec<RegistryKey>>,
    count: Arc<AtomicUsize>,
}

impl PromptSubmits {
    pub(crate) fn add(&mut self, plugin: Arc<str>, hook: RegistryKey) {
        self.by_plugin.entry(plugin).or_default().push(hook);
        self.publish();
    }

    /// Forgets `plugin`'s hooks, handing back their keys to drop.
    pub(crate) fn clear_plugin(&mut self, plugin: &str) -> Vec<RegistryKey> {
        let keys = self.by_plugin.remove(plugin).unwrap_or_default();
        self.publish();
        keys
    }

    /// The agent's side of these hooks, which asks the Lua thread behind `tx` to run them.
    pub(crate) fn answered_by(&self, tx: flume::Sender<Request>) -> LuaPromptSubmit {
        LuaPromptSubmit {
            tx,
            count: Arc::clone(&self.count),
        }
    }

    fn publish(&self) {
        let count = self.by_plugin.values().map(Vec::len).sum();
        self.count.store(count, Ordering::Release);
    }
}

pub(crate) struct LuaPromptSubmit {
    tx: flume::Sender<Request>,
    count: Arc<AtomicUsize>,
}

impl PromptSubmitHook for LuaPromptSubmit {
    fn is_active(&self) -> bool {
        self.count.load(Ordering::Acquire) > 0
    }

    fn run(&self, prompt: SubmittedPrompt) -> BoxFuture<'static, Vec<PluginContext>> {
        let (reply, answer) = flume::bounded(1);
        let sent = self.tx.send(Request::RunPromptSubmits {
            prompt: Box::new(prompt),
            reply,
        });
        Box::pin(async move {
            if sent.is_err() {
                return Vec::new();
            }
            answer.recv_async().await.unwrap_or_default()
        })
    }
}

/// Runs every hook on `prompt` at once, each as a task of its own that stops at a deadline
/// they share, and keeps what each attached. A hook that fails attaches nothing.
pub(crate) async fn run_prompt_submits(lua: &Lua, prompt: &SubmittedPrompt) -> Vec<PluginContext> {
    let hooks: Vec<(Arc<str>, mlua::Result<Function>)> = lua
        .app_data_ref::<PromptSubmits>()
        .map(|hooks| {
            hooks
                .by_plugin
                .iter()
                .flat_map(|(plugin, keys)| {
                    keys.iter()
                        .map(|key| (Arc::clone(plugin), lua.registry_value(key)))
                })
                .collect()
        })
        .unwrap_or_default();
    let deadline = Instant::now() + PROMPT_SUBMIT_TIMEOUT;
    let runs = hooks.into_iter().map(|(plugin, hook)| async move {
        let attached = match hook {
            Ok(hook) => run_hook(lua, hook, prompt, deadline).await,
            Err(error) => Err(failed(&error)),
        };
        match attached {
            Ok(text) => text.map(|text| PluginContext { plugin, text }),
            Err(reason) => {
                warn!(plugin = %plugin, %reason, "prompt submit hook attached nothing");
                None
            }
        }
    });
    join_all(runs).await.into_iter().flatten().collect()
}

async fn run_hook(
    lua: &Lua,
    hook: Function,
    prompt: &SubmittedPrompt,
    deadline: Instant,
) -> Result<Option<String>, String> {
    let scope = TaskScope::without_ui(lua, deadline, PROMPT_SUBMIT_ERR);
    lock_cell(scope.handle())
        .session_dir
        .clone_from(&prompt.dir);
    let handle = Arc::clone(scope.handle());
    let run = async {
        let thread = lua
            .create_thread(hook)?
            .into_async::<LuaValue>((message_table(lua, prompt)?, context_table(lua, prompt)?))?;
        until_abandoned(thread, &handle).await
    };
    match run_scoped(lua, scope, run).await {
        Ok(LuaValue::Nil) => Ok(None),
        Ok(LuaValue::Table(result)) => match result.get::<LuaValue>(CONTEXT_FIELD) {
            Ok(LuaValue::String(text)) => Ok(Some(text.to_string_lossy())),
            Ok(LuaValue::Nil) => Ok(None),
            _ => Err(INVALID_RESULT.to_owned()),
        },
        Ok(_) => Err(INVALID_RESULT.to_owned()),
        Err(error) => Err(failed(&error)),
    }
}

fn failed(error: &mlua::Error) -> String {
    format!("{HOOK_FAILED}: {}", strip_traceback(error))
}

fn message_table(lua: &Lua, prompt: &SubmittedPrompt) -> mlua::Result<Table> {
    let table = lua.create_table()?;
    table.set(TEXT_FIELD, prompt.text.as_str())?;
    table.set(QUEUED_FIELD, prompt.queued)?;
    Ok(table)
}

fn context_table(lua: &Lua, prompt: &SubmittedPrompt) -> mlua::Result<Table> {
    let table = lua.create_table()?;
    table.set(SESSION_ID_FIELD, prompt.session_id.as_deref())?;
    table.set(MODEL_FIELD, prompt.model.as_str())?;
    table.set(MODE_FIELD, prompt.mode)?;
    table.set(AUDIENCE_FIELD, prompt.audience)?;
    Ok(table)
}
