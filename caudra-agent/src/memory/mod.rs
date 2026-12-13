//! Memory collections: an append-only journal of notes, a tree of one-line
//! summaries a Fast model builds over it in the background, and the
//! fixed-size view of those trees the system prompt carries.

pub(crate) mod audience;
pub mod baseline;
pub mod collections;
pub mod compactor;
pub mod index;
mod lowercase;
pub mod relevance;
pub mod search;
pub mod snapshot;
pub mod store;
pub mod sync;
pub mod tree;
pub mod visibility;
