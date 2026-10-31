//! Automations: TypeScript scripts whose triggers react to session events and whose actions go
//! through a small host ABI, run on the deterministic JavaScript runtime. No I/O beyond reading
//! the system time-zone database; the caller supplies the clock and performs every action.

#![forbid(unsafe_code)]

pub mod args;
pub mod catalog;
pub mod engine;
pub mod event;
pub mod host;
pub mod limits;
pub mod matcher;
pub mod meta;
pub mod replay;
pub mod request;
pub mod schedule;
pub mod snapshot;
pub mod state;
pub mod untrusted;
pub mod validate;

/// The authoring guide the `skill` tool offers as `caudra-automation-dev`, with
/// its frontmatter. It lives beside the engine so its examples are tested
/// against the ABI they describe.
pub const AUTOMATION_SKILL: &str = include_str!("../skill/SKILL.md");
