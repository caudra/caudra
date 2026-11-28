use std::path::Path;

use crate::fs::confined::Root;
use ignore::WalkBuilder;
use nucleo::pattern::{CaseMatching, Normalization, Pattern};
use nucleo::{Config, Matcher, Utf32Str};

pub const MAX_FILES: usize = 20_000;
pub const MAX_MATCHES: usize = 200;

pub struct PathMatcher {
    matcher: Matcher,
    scratch: Vec<char>,
}

impl Default for PathMatcher {
    fn default() -> Self {
        Self {
            matcher: Matcher::new(Config::DEFAULT.match_paths()),
            scratch: Vec::new(),
        }
    }
}

impl PathMatcher {
    pub fn rank(&mut self, files: &[String], priority: &[String], query: &str) -> Vec<usize> {
        if query.is_empty() {
            let promoted: Vec<usize> = priority
                .iter()
                .filter_map(|wanted| files.iter().position(|file| file == wanted))
                .collect();
            return promoted
                .iter()
                .copied()
                .chain((0..files.len()).filter(|index| !promoted.contains(index)))
                .take(MAX_MATCHES)
                .collect();
        }
        let pattern = Pattern::parse(query, CaseMatching::Smart, Normalization::Smart);
        let mut scored: Vec<(u32, usize)> = Vec::new();
        for (index, path) in files.iter().enumerate() {
            let haystack = Utf32Str::new(path, &mut self.scratch);
            if let Some(score) = pattern.score(haystack, &mut self.matcher) {
                scored.push((score, index));
            }
        }
        scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
        scored
            .into_iter()
            .take(MAX_MATCHES)
            .map(|(_, index)| index)
            .collect()
    }
}

pub fn walk(root: &Path, show_hidden: bool) -> Vec<String> {
    walker(root, show_hidden, true)
        .build()
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_some_and(|kind| kind.is_file()))
        .filter_map(|entry| {
            let path = entry.path().strip_prefix(root).ok()?;
            Some(path.to_string_lossy().into_owned())
        })
        .take(MAX_FILES)
        .collect()
}

pub fn walk_confined(root: &Root, include_ignored: bool) -> Vec<String> {
    walker(root.path(), include_ignored, !include_ignored)
        .hidden(false)
        .require_git(false)
        .build()
        .filter_map(Result::ok)
        .filter_map(|entry| {
            if !entry
                .file_type()
                .is_some_and(|kind| kind.is_file() || kind.is_symlink())
            {
                return None;
            }
            let relative = entry
                .path()
                .strip_prefix(root.path())
                .ok()?
                .to_str()?
                .replace('\\', "/");
            let path = root.resolve(&relative).ok()?;
            path.is_file().then_some(relative)
        })
        .take(MAX_FILES)
        .collect()
}

fn walker(root: &Path, show_hidden: bool, ignore_dotfiles: bool) -> WalkBuilder {
    let mut walk = WalkBuilder::new(root);
    walk.hidden(!show_hidden)
        .ignore(ignore_dotfiles)
        .git_ignore(!show_hidden)
        .git_global(!show_hidden)
        .git_exclude(!show_hidden)
        .parents(!show_hidden)
        .filter_entry(|entry| entry.file_name() != crate::fs::tree::GIT_DIR);
    walk
}
