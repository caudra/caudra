//! Hooks around the `caudra-hooks` crate: the specs a session registers inline, persisting one
//! session's bindings, firings and actions, and the session runtime. [`manager::HookRuntime`] arms
//! specs, routes session signals to them, runs each firing on its own thread through the [`host`]
//! bridge, replies through the session's [`messaging::Messaging`], and journals everything it
//! does; [`handle::HookHandle`] is its cloneable face, found by session id through
//! [`handle::HookHandle::lookup`], and claims [`outbox`] deliveries without waiting on the runtime.
//! [`busy`] derives a busy period's idle report for the frontend, and [`frontend`] holds what every
//! frontend tells its runtime. The runtime refuses to start while `experimental.hooks` is off.

pub mod authorization;
pub mod busy;
pub mod clock;
pub mod entry;
pub mod frontend;
mod git;
pub mod handle;
pub mod host;
pub mod manager;
pub mod messaging;
pub mod outbox;
mod registry;
mod reminder;
pub mod restore;
pub mod skill;
pub mod store;
#[cfg(debug_assertions)]
pub mod testing;
mod work_finished;
