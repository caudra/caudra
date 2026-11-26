use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use caudra_agent::permissions::{GuardCall, GuardDenial, TOOL_GUARD_TIMEOUT, ToolGuard};
use caudra_agent::tools::registry::BoxFuture;
use mlua::{Function, Lua, RegistryKey, Table, Value as LuaValue};

use crate::api::util::command::TOOL_GUARD_ERR;
use crate::api::util::convert::json_to_lua;
use crate::runtime::{Request, TaskScope, run_scoped, strip_traceback, until_abandoned};

const TOOL_FIELD: &str = "tool";
const INPUT_FIELD: &str = "input";
const MODEL_FIELD: &str = "model";
const AUDIENCE_FIELD: &str = "audience";
const MODE_FIELD: &str = "mode";
const SESSION_ID_FIELD: &str = "session_id";
const CALLED_AS_FIELD: &str = "called_as";
const DECISION_FIELD: &str = "decision";
const REASON_FIELD: &str = "reason";
const DENY: &str = "deny";
pub const INVALID_VERDICT: &str =
    "the guard returned something other than nil or { decision = \"deny\", reason = \"...\" }";
pub const NO_REASON: &str = "no reason given";
pub const GUARD_FAILED: &str = "the guard failed";
const HOST_GONE: &str = "the plugin host is not running";

/// The tool guards plugins registered, by plugin, and how many there are, which the agent reads
/// to skip the round trip when there are none.
#[derive(Default)]
pub(crate) struct ToolGuards {
    by_plugin: BTreeMap<Arc<str>, Vec<RegistryKey>>,
    count: Arc<AtomicUsize>,
}

impl ToolGuards {
    pub(crate) fn add(&mut self, plugin: Arc<str>, guard: RegistryKey) {
        self.by_plugin.entry(plugin).or_default().push(guard);
        self.publish();
    }

    /// Forgets `plugin`'s guards, handing back their keys to drop.
    pub(crate) fn clear_plugin(&mut self, plugin: &str) -> Vec<RegistryKey> {
        let keys = self.by_plugin.remove(plugin).unwrap_or_default();
        self.publish();
        keys
    }

    /// The agent's side of these guards, which asks the Lua thread behind `tx` to run them.
    pub(crate) fn answered_by(&self, tx: flume::Sender<Request>) -> LuaToolGuard {
        LuaToolGuard {
            tx,
            count: Arc::clone(&self.count),
        }
    }

    fn publish(&self) {
        let count = self.by_plugin.values().map(Vec::len).sum();
        self.count.store(count, Ordering::Release);
    }
}

pub(crate) struct LuaToolGuard {
    tx: flume::Sender<Request>,
    count: Arc<AtomicUsize>,
}

impl ToolGuard for LuaToolGuard {
    fn is_active(&self) -> bool {
        self.count.load(Ordering::Acquire) > 0
    }

    fn check(&self, call: GuardCall) -> BoxFuture<'static, Result<(), GuardDenial>> {
        let (reply, answer) = flume::bounded(1);
        let sent = self.tx.send(Request::RunToolGuards {
            call: Box::new(call),
            reply,
        });
        Box::pin(async move {
            sent.map_err(|_| host_gone())?;
            answer
                .recv_async()
                .await
                .unwrap_or_else(|_| Err(host_gone()))
        })
    }
}

fn host_gone() -> GuardDenial {
    GuardDenial {
        plugin: None,
        reason: HOST_GONE.to_owned(),
    }
}

/// Runs the guards on `call` in turn, each as a task of its own that stops at a deadline they
/// share, until one denies.
pub(crate) async fn run_tool_guards(lua: &Lua, call: &GuardCall) -> Result<(), GuardDenial> {
    let guards: Vec<(Arc<str>, mlua::Result<Function>)> = lua
        .app_data_ref::<ToolGuards>()
        .map(|guards| {
            guards
                .by_plugin
                .iter()
                .flat_map(|(plugin, keys)| {
                    keys.iter()
                        .map(|key| (Arc::clone(plugin), lua.registry_value(key)))
                })
                .collect()
        })
        .unwrap_or_default();
    let deadline = Instant::now() + TOOL_GUARD_TIMEOUT;
    for (plugin, guard) in guards {
        let verdict = match guard {
            Ok(guard) => run_guard(lua, guard, call, deadline).await,
            Err(error) => Err(failed(&error)),
        };
        if let Err(reason) = verdict {
            return Err(GuardDenial {
                plugin: Some(plugin),
                reason,
            });
        }
    }
    Ok(())
}

async fn run_guard(
    lua: &Lua,
    guard: Function,
    call: &GuardCall,
    deadline: Instant,
) -> Result<(), String> {
    let scope = TaskScope::without_ui(lua, deadline, TOOL_GUARD_ERR);
    let handle = Arc::clone(scope.handle());
    let run = async {
        let thread = lua
            .create_thread(guard)?
            .into_async::<LuaValue>(call_table(lua, call)?)?;
        until_abandoned(thread, &handle).await
    };
    match run_scoped(lua, scope, run).await {
        Ok(LuaValue::Nil) => Ok(()),
        Ok(LuaValue::Table(verdict)) => Err(denial_reason(&verdict)),
        Ok(_) => Err(INVALID_VERDICT.to_owned()),
        Err(error) => Err(failed(&error)),
    }
}

/// Why a guard that returned `verdict` denied: its reason, or why the verdict was no denial.
fn denial_reason(verdict: &Table) -> String {
    let field = |name| verdict.get::<Option<String>>(name).ok().flatten();
    match field(DECISION_FIELD) {
        Some(decision) if decision == DENY => field(REASON_FIELD)
            .filter(|reason| !reason.is_empty())
            .unwrap_or_else(|| NO_REASON.to_owned()),
        _ => INVALID_VERDICT.to_owned(),
    }
}

fn failed(error: &mlua::Error) -> String {
    format!("{GUARD_FAILED}: {}", strip_traceback(error))
}

fn call_table(lua: &Lua, call: &GuardCall) -> mlua::Result<Table> {
    let table = lua.create_table()?;
    table.set(TOOL_FIELD, call.tool.as_str())?;
    table.set(INPUT_FIELD, json_to_lua(lua, &call.input)?)?;
    table.set(MODEL_FIELD, call.model.as_str())?;
    table.set(AUDIENCE_FIELD, call.audience)?;
    table.set(MODE_FIELD, call.mode)?;
    table.set(SESSION_ID_FIELD, call.session_id.as_deref())?;
    table.set(CALLED_AS_FIELD, call.called_as.as_deref())?;
    Ok(table)
}
