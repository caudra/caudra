//! Word, PowerPoint and Excel files, read with [`caudra_office`] in a short-lived engine process.

pub mod engine;
pub mod output;
mod to_typst;

pub use output::{DocsAction, DocsFormat, DocsOutput, DocsTarget};
