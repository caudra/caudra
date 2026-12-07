//! Hooks: TypeScript handlers or fixed prompts a session registers to react to its own events,
//! whose actions go through a small host ABI, run on the deterministic JavaScript runtime. No I/O
//! beyond reading the system time-zone database; the caller supplies the clock and performs every
//! action.

#![forbid(unsafe_code)]

pub mod args;
pub mod duration;
pub mod engine;
pub mod event;
pub mod host;
pub mod limits;
pub mod matcher;
pub mod meta;
pub mod request;
pub mod schedule;
pub mod snapshot;
pub mod spec;
pub mod state;
pub mod untrusted;

/// The `caudra-hooks` builtin skill: the authoring guide, named and described by its frontmatter.
pub const HOOKS_SKILL: &str = include_str!("../skill/SKILL.md");
