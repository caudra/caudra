//! A port of the statechart skill's command: it explores a TLA+ spec with tla-checker in place of
//! TLC and draws its state graph as Mermaid charts. [`cli`] is its command line: `SPEC.tla` runs
//! upstream's current command, and `from-spec`, `from-chart`, and `compare` its earlier ones.

pub mod chart;
mod check;
pub mod cli;
pub mod from_chart;
pub mod mapping;
pub mod mermaid;
pub mod model;
mod ordered;
mod passes;
mod publish;
mod regions;
mod render;
pub mod second;
mod spec_chart;
mod story;
#[cfg(test)]
mod testing;
pub mod text;
pub mod uncited;
mod view;
