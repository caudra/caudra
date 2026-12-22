use std::collections::{BTreeSet, HashMap};

use super::{Content, Item, Snapshot};
use crate::id::ItemId;

impl Snapshot {
    /// What a reader scrolls: the messages that lead to the head, with the ones a compaction
    /// replaced before its summary, then each subagent's. Messages left behind by a rewind and
    /// messages without text stay out.
    pub fn transcript(self) -> Vec<Item> {
        let streams: BTreeSet<_> = self.items.iter().map(|item| &item.subagent).collect();
        let mut shown = Vec::new();
        for stream in streams {
            let head = stream.is_none().then_some(self.head).flatten();
            shown.extend(path(&self.items, stream.as_ref(), head));
        }
        let mut items: Vec<_> = self.items.into_iter().map(Some).collect();
        shown
            .into_iter()
            .filter_map(|position| items[position].take())
            .filter(|item| {
                item.missing_media
                    || !matches!(&item.content, Content::User { text } | Content::Reasoning { text } if text.trim().is_empty())
            })
            .collect()
    }
}

/// The positions of one stream's messages up to `head`, or to its last one. A message only names
/// earlier ones, so the walk ends.
fn path(items: &[Item], stream: Option<&String>, head: Option<ItemId>) -> Vec<usize> {
    let index: HashMap<_, _> = items
        .iter()
        .enumerate()
        .filter(|(_, item)| item.subagent.as_ref() == stream)
        .map(|(position, item)| (item.id, position))
        .collect();
    let mut next = head
        .and_then(|id| index.get(&id))
        .or_else(|| index.values().max())
        .copied();
    let mut path = Vec::new();
    while let Some(position) = next {
        path.push(position);
        let item = &items[position];
        next = item
            .parent_id
            .or(item.supersedes)
            .and_then(|id| index.get(&id))
            .copied();
    }
    path.reverse();
    path
}
