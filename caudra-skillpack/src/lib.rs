//! A vendored skill pack served as the pages of one builtin skill: every file by its path, a skill
//! by its name, and a word search. `upstream/` is the copy `make sync-<pack>` writes, and
//! `translated/` replaces each file that names another harness's vocabulary with its Caudra
//! translation (`.caudra/skills/skillpack-translate`).

#![forbid(unsafe_code)]

#[cfg(debug_assertions)]
pub mod checks;

use std::borrow::Cow;
use std::collections::{BTreeMap, HashSet};
use std::sync::OnceLock;

use caudra_docs::{SearchIndex, SearchReport};
use include_dir::{Dir, File};
use serde::Deserialize;

pub const MANIFEST: &str = "upstream.json";
pub const TRANSLATIONS: &str = "translations.json";
pub const SKILLS_DIR: &str = "skills";
pub const SKILL_FILE: &str = "SKILL.md";
pub const MARKDOWN: &str = ".md";
const README_FILE: &str = "README.md";
const SEARCH_SEPARATOR: char = '?';
const PATH_SEPARATOR: char = '/';
const PARENT: &str = "..";
const CURRENT: &str = ".";
pub const SEARCH_LIMIT: usize = 8;
const SEARCH_UNIT: &str = "page";
/// The heading the search index puts above each page: its path.
const PATH_HEADING: usize = 0;
const SUGGESTION_LIMIT: usize = 5;
const SHORT_COMMIT: usize = 9;
/// What stands for the group separator in a command name, which reads as one word.
const COMMAND_SEPARATOR: &str = "-";
/// What a translation of an Apache-2.0 pack says at its top, as the license asks of a modified
/// file. `make sync-<pack> ARGS='--mark <path>'` adds it from the pack's `pack.json`.
pub const CHANGE_NOTICE: &str =
    "Modified by Caudra to adapt it to Caudra's tools, paths, and features.";
/// A Markdown page carries the notice as the first line of its body, in an HTML comment.
const COMMENT_OPEN: &str = "<!-- ";
const COMMENT_CLOSE: &str = " -->";

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Upstream {
    pub repository: String,
    pub commit: String,
    #[serde(default)]
    pub version: String,
}

impl Upstream {
    /// The manifest `make sync-<pack>` writes beside the vendored files.
    pub fn read(tree: &Dir<'_>) -> Self {
        tree.get_file(MANIFEST)
            .and_then(File::contents_utf8)
            .and_then(|manifest| serde_json::from_str(manifest).ok())
            .unwrap_or_default()
    }

    pub fn short_commit(&self) -> String {
        self.commit.chars().take(SHORT_COMMIT).collect()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Skill {
    pub name: String,
    pub description: String,
    pub argument_hint: Option<String>,
    /// Upstream's `disable-model-invocation`: run only when the user asks for it by name.
    pub user_only: bool,
    /// Upstream's `user-invocable: false`: the model loads it, and the user gets no command.
    pub model_only: bool,
}

impl Skill {
    pub fn summary(&self) -> &str {
        first_sentence(&self.description)
    }

    /// What the user types after `/<pack>:`, `<group>-<name>` for a grouped skill.
    pub fn command(&self) -> String {
        self.name.replace(PATH_SEPARATOR, COMMAND_SEPARATOR)
    }

    /// The name without its group, as upstream's own pages call the skill.
    pub fn leaf(&self) -> &str {
        self.name
            .rsplit(PATH_SEPARATOR)
            .next()
            .unwrap_or(&self.name)
    }
}

#[derive(Debug, Deserialize)]
pub struct Frontmatter {
    pub name: Option<String>,
    pub description: Option<String>,
    #[serde(rename = "argument-hint")]
    pub argument_hint: Option<String>,
    #[serde(rename = "disable-model-invocation", default)]
    pub disable_model_invocation: bool,
    #[serde(rename = "user-invocable", default = "user_invocable_by_default")]
    pub user_invocable: bool,
}

impl Default for Frontmatter {
    fn default() -> Self {
        Self {
            name: None,
            description: None,
            argument_hint: None,
            disable_model_invocation: false,
            user_invocable: user_invocable_by_default(),
        }
    }
}

fn user_invocable_by_default() -> bool {
    true
}

/// Where a `SKILL.md` sits: `skills/<directory>/SKILL.md`, or
/// `<group>/skills/<directory>/SKILL.md` in a pack that groups its skills.
#[derive(Debug)]
pub struct SkillPath<'a> {
    pub group: Option<&'a str>,
    pub directory: &'a str,
}

impl SkillPath<'_> {
    /// The skill's name from its own: `<group>/<name>` in a group, so two groups may each have a
    /// skill of the same name.
    pub fn qualify(&self, name: &str) -> String {
        match self.group {
            Some(group) => format!("{group}{PATH_SEPARATOR}{name}"),
            None => name.to_owned(),
        }
    }
}

/// What an address loaded, and the raw text when it named a page rather than a listing or a
/// search, so a pack can append what that page points at.
#[derive(Debug)]
pub struct Loaded {
    pub text: String,
    pub page: Option<&'static str>,
}

pub struct Library {
    name: &'static str,
    pages: BTreeMap<String, &'static str>,
    upstream: Upstream,
    skills: Vec<Skill>,
    search: OnceLock<SearchIndex>,
}

impl Library {
    /// `name` is the skill's name and the prefix of every address; `pages` maps each served path
    /// to its text, a skill at `skills/<name>/SKILL.md` or `<group>/skills/<name>/SKILL.md`.
    pub fn new(
        name: &'static str,
        pages: BTreeMap<String, &'static str>,
        upstream: Upstream,
    ) -> Self {
        let skills = pages
            .iter()
            .filter_map(|(path, text)| {
                let place = skill_of(path)?;
                let front = frontmatter(text);
                Some(Skill {
                    name: place.qualify(front.name.as_deref().unwrap_or(place.directory)),
                    description: front.description.unwrap_or_default().trim().to_owned(),
                    argument_hint: front.argument_hint,
                    user_only: front.disable_model_invocation,
                    model_only: !front.user_invocable,
                })
            })
            .collect();
        Self {
            name,
            pages,
            upstream,
            skills,
            search: OnceLock::new(),
        }
    }

    pub fn name(&self) -> &'static str {
        self.name
    }

    pub fn pages(&self) -> &BTreeMap<String, &'static str> {
        &self.pages
    }

    pub fn upstream(&self) -> &Upstream {
        &self.upstream
    }

    pub fn skills(&self) -> &[Skill] {
        &self.skills
    }

    pub fn skill(&self, name: &str) -> Option<&Skill> {
        self.skills.iter().find(|skill| skill.name == name)
    }

    /// The skill an address after the pack's name belongs to: the skill itself or any page in its
    /// directory. A listing above a skill, a page outside every skill, and a search belong to none.
    pub fn skill_at(&self, address: &str) -> Option<&Skill> {
        let path = normalize(address)?;
        let bases = bases(&path);
        self.skills.iter().find(|skill| {
            let directory = skill_directory(&skill.name);
            bases.iter().any(|base| {
                base.strip_prefix(&directory)
                    .is_some_and(|rest| rest.is_empty() || rest.starts_with(PATH_SEPARATOR))
            })
        })
    }

    /// The index line of one skill.
    pub fn entry(&self, skill: &Skill) -> String {
        format!("- `{}/{}`: {}\n", self.name, skill.name, skill.summary())
    }

    /// One page by the address that follows the pack's name: `/path`, or `?words` to search.
    pub fn load(&self, address: &str) -> Result<Loaded, String> {
        let name = self.name;
        if let Some(words) = address.strip_prefix(SEARCH_SEPARATOR) {
            return Ok(Loaded {
                text: self.search(words),
                page: None,
            });
        }
        let requested = address.trim_start_matches(PATH_SEPARATOR);
        let path = normalize(requested).ok_or_else(|| {
            format!("`{name}/{requested}` leaves {name}; addresses stay inside the plugin")
        })?;
        if let Some((found, text)) = self.page(&path) {
            return Ok(Loaded {
                text: self.headed(&found, text),
                page: Some(text),
            });
        }
        if let Some(listing) = self.listing(&path) {
            return Ok(Loaded {
                text: listing,
                page: None,
            });
        }
        Err(self.not_found(&path))
    }

    /// The page an address names: the exact file, a directory's `SKILL.md` or `README.md`, or the
    /// same under `skills/` or, for `<group>/<rest>`, under the group's `skills/`.
    pub fn page(&self, path: &str) -> Option<(String, &'static str)> {
        bases(path)
            .into_iter()
            .flat_map(|base| {
                [
                    format!("{base}/{SKILL_FILE}"),
                    format!("{base}/{README_FILE}"),
                    base,
                ]
            })
            .find_map(|candidate| {
                let text = self.pages.get(&candidate)?;
                Some((candidate, *text))
            })
    }

    pub fn listing(&self, path: &str) -> Option<String> {
        let prefixes = match path.is_empty() {
            true => vec![String::new()],
            false => bases(path)
                .into_iter()
                .map(|base| format!("{base}/"))
                .collect(),
        };
        prefixes.into_iter().find_map(|prefix| {
            let entries: Vec<String> = self
                .pages
                .keys()
                .filter(|key| key.starts_with(&prefix))
                .map(|key| format!("- `{}/{key}`", self.name))
                .collect();
            (!entries.is_empty())
                .then(|| format!("`{}/{prefix}` holds:\n\n{}", self.name, entries.join("\n")))
        })
    }

    /// The pages that contain every word, ranked as `caudra-docs?<words>` ranks sections, each by
    /// its best section.
    fn search(&self, words: &str) -> String {
        let name = self.name;
        let query = words.trim();
        if query.is_empty() {
            return format!("Search with `{name}?<words>`, such as `{name}?flaky test`.");
        }
        let mut search = self.search_index().search(query, usize::MAX);
        let mut pages = HashSet::new();
        search.hits.retain(|hit| pages.insert(hit.page));
        search.matched = search.hits.len();
        search.hits.truncate(SEARCH_LIMIT);
        let no_match = format!("No {name} page contains every word of `{query}`.");
        let mut report = SearchReport::new(&search, query, name, SEARCH_UNIT, &no_match);
        for hit in &search.hits {
            let Some((path, text)) = self.pages.iter().nth(hit.page) else {
                continue;
            };
            let place = (hit.heading != PATH_HEADING).then_some(hit.title.as_str());
            report.entry(&format!("{name}/{path}"), place, text.len(), &hit.snippet);
        }
        report.finish()
    }

    /// Every page in path order under a heading naming its path, so a page without headings of
    /// its own, such as a script, is searched too.
    fn search_index(&self) -> &SearchIndex {
        self.search.get_or_init(|| {
            let bodies: Vec<String> = self
                .pages
                .iter()
                .map(|(path, text)| {
                    let body = body(text);
                    format!("# {path}\n\n{}", after_notice(body).unwrap_or(body))
                })
                .collect();
            SearchIndex::from_markdown(bodies.iter().map(String::as_str))
        })
    }

    fn not_found(&self, path: &str) -> String {
        let name = self.name;
        let last = path.rsplit(PATH_SEPARATOR).next().unwrap_or(path);
        let mut near: Vec<&String> = self
            .pages
            .keys()
            .filter(|key| !last.is_empty() && key.contains(last))
            .take(SUGGESTION_LIMIT)
            .collect();
        if near.is_empty() {
            let mut ranked: Vec<(usize, &String)> = self
                .pages
                .keys()
                .map(|key| (distance(last, key_stem(key)), key))
                .collect();
            ranked.sort();
            near = ranked
                .into_iter()
                .take(SUGGESTION_LIMIT)
                .map(|(_, key)| key)
                .collect();
        }
        let near: Vec<String> = near.iter().map(|key| format!("`{name}/{key}`")).collect();
        format!(
            "{name} has no page `{name}/{path}`. Closest: {}. Load `{name}` for the index.",
            near.join(", ")
        )
    }

    fn headed(&self, path: &str, text: &str) -> String {
        let name = self.name;
        let dir = path.rsplit_once(PATH_SEPARATOR).map_or("", |(dir, _)| dir);
        format!(
            "Page `{name}/{path}`. A relative path in it resolves against `{name}/{dir}/`.\n\n{}",
            served(text)
        )
    }
}

/// Every file under `dir`, at any depth.
pub fn files(dir: &'static Dir<'static>) -> Vec<&'static File<'static>> {
    let mut found: Vec<&'static File<'static>> = dir.files().collect();
    for child in dir.dirs() {
        found.extend(files(child));
    }
    found
}

/// A file's path in its tree and its text, `None` for a binary file.
pub fn text_file(file: &'static File<'static>) -> Option<(&'static str, &'static str)> {
    Some((file.path().to_str()?, file.contents_utf8()?))
}

/// Where a path's skill sits, `None` for any page other than a `SKILL.md`.
pub fn skill_of(path: &str) -> Option<SkillPath<'_>> {
    let parts: Vec<&str> = path.split(PATH_SEPARATOR).collect();
    match parts.as_slice() {
        [SKILLS_DIR, directory, SKILL_FILE] => Some(SkillPath {
            group: None,
            directory,
        }),
        [group, SKILLS_DIR, directory, SKILL_FILE] => Some(SkillPath {
            group: Some(group),
            directory,
        }),
        _ => None,
    }
}

/// The paths an address may stand for: itself, the same under `skills/`, and for
/// `<group>/<rest>` the same under the group's `skills/`.
fn bases(path: &str) -> Vec<String> {
    let mut bases = vec![path.to_owned(), format!("{SKILLS_DIR}/{path}")];
    if let Some((group, rest)) = path.split_once(PATH_SEPARATOR) {
        bases.push(format!("{group}/{SKILLS_DIR}/{rest}"));
    }
    bases
}

/// The directory a skill's `SKILL.md` sits in: `skills/<name>`, or `<group>/skills/<name>`.
fn skill_directory(name: &str) -> String {
    match name.split_once(PATH_SEPARATOR) {
        Some((group, leaf)) => format!("{group}/{SKILLS_DIR}/{leaf}"),
        None => format!("{SKILLS_DIR}/{name}"),
    }
}

fn split_frontmatter(text: &str) -> (Option<&str>, &str) {
    let Some(rest) = text.strip_prefix("---\n") else {
        return (None, text);
    };
    match rest.find("\n---") {
        Some(end) => {
            let after = &rest[end + 4..];
            (Some(&rest[..end]), after.trim_start_matches('\n'))
        }
        None => (None, text),
    }
}

pub fn frontmatter(text: &str) -> Frontmatter {
    split_frontmatter(text)
        .0
        .and_then(|yaml| serde_yaml::from_str(yaml).ok())
        .unwrap_or_default()
}

pub fn body(text: &str) -> &str {
    split_frontmatter(text).1
}

/// A Markdown body after the change notice on its first line, `None` when it carries none.
fn after_notice(body: &str) -> Option<&str> {
    let (line, rest) = body.split_once('\n')?;
    let notice = line
        .strip_prefix(COMMENT_OPEN)?
        .strip_suffix(COMMENT_CLOSE)?;
    (notice == CHANGE_NOTICE).then(|| rest.trim_start_matches('\n'))
}

/// A page as the agent reads it, without the change notice, which is for whoever receives the
/// file rather than for the agent.
fn served(text: &str) -> Cow<'_, str> {
    let body = body(text);
    match after_notice(body) {
        Some(rest) => Cow::Owned(format!("{}{rest}", &text[..text.len() - body.len()])),
        None => Cow::Borrowed(text),
    }
}

/// Resolves `.` and `..` and drops empty segments; `None` when the path climbs out of the pack.
pub fn normalize(path: &str) -> Option<String> {
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split(PATH_SEPARATOR) {
        match part {
            "" | CURRENT => {}
            PARENT => {
                parts.pop()?;
            }
            part => parts.push(part),
        }
    }
    Some(parts.join("/"))
}

pub fn first_sentence(text: &str) -> &str {
    text.find(". ").map_or(text, |end| &text[..=end])
}

fn key_stem(key: &str) -> &str {
    let key = key
        .strip_suffix(SKILL_FILE)
        .unwrap_or(key)
        .trim_end_matches(PATH_SEPARATOR);
    key.rsplit(PATH_SEPARATOR).next().unwrap_or(key)
}

fn distance(left: &str, right: &str) -> usize {
    let right: Vec<char> = right.chars().collect();
    let mut row: Vec<usize> = (0..=right.len()).collect();
    for (i, a) in left.chars().enumerate() {
        let mut previous = row[0];
        row[0] = i + 1;
        for (j, b) in right.iter().enumerate() {
            let current = row[j + 1];
            row[j + 1] = (previous + usize::from(a != *b))
                .min(row[j] + 1)
                .min(current + 1);
            previous = current;
        }
    }
    row[right.len()]
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    const PACK: &str = "pack";
    const TDD: &str = "skills/tdd/SKILL.md";
    const TDD_TEXT: &str = "---\nname: tdd\ndescription: Test first. Then the rest.\nargument-hint: \"What to build\"\n---\n\nRed, green.\n";
    const SPEC: &str = "skills/to-spec/SKILL.md";
    const SPEC_TEXT: &str = "---\nname: to-spec\ndescription: Write a spec.\ndisable-model-invocation: true\n---\n\nSpec.\n";
    const NOTE: &str = "skills/tdd/notes/mocking.md";
    const NOTE_TEXT: &str = "# Mocking\n\nMock at the seams.\n";
    const SALES_README: &str = "sales/README.md";
    const CALL_PREP: &str = "sales/skills/call-prep/SKILL.md";
    const CALL_PREP_TEXT: &str = "---\nname: call-prep\ndescription: Brief a call.\n---\n\nPrep.\n";
    const CALL_PREP_GUIDE: &str = "sales/skills/call-prep/references/questions.md";
    const SALES_BRIEF: &str = "sales/skills/competitive-brief/SKILL.md";
    const MARKETING_BRIEF: &str = "marketing/skills/competitive-brief/SKILL.md";
    const BRIEF_TEXT: &str = "---\nname: competitive-brief\ndescription: Brief a rival.\nuser-invocable: false\n---\n\nBrief.\n";
    const NOTICED_TDD_TEXT: &str = "---\nname: tdd\ndescription: Test first. Then the rest.\nargument-hint: \"What to build\"\n---\n\n<!-- Modified by Caudra to adapt it to Caudra's tools, paths, and features. -->\n\nRed, green.\n";
    const NOTICED_NOTE_TEXT: &str = "<!-- Modified by Caudra to adapt it to Caudra's tools, paths, and features. -->\n\n# Mocking\n\nMock at the seams.\n";
    const NOTICED_SCRIPT_TEXT: &str = "#!/usr/bin/env python3\n# Modified by Caudra to adapt it to Caudra's tools, paths, and features.\nprint()\n";

    fn library() -> Library {
        Library::new(
            PACK,
            BTreeMap::from([
                (TDD.to_owned(), TDD_TEXT),
                (SPEC.to_owned(), SPEC_TEXT),
                (NOTE.to_owned(), NOTE_TEXT),
            ]),
            Upstream::default(),
        )
    }

    #[test]
    fn frontmatter_sets_the_hint_and_who_may_run_a_skill() {
        let library = library();
        let tdd = library.skill("tdd").unwrap();
        assert_eq!(tdd.argument_hint.as_deref(), Some("What to build"));
        assert_eq!(tdd.summary(), "Test first.");
        assert!(!tdd.user_only);
        assert!(library.skill("to-spec").unwrap().user_only);
    }

    #[test_case("/tdd", TDD ; "skill_shorthand")]
    #[test_case("/skills/tdd/SKILL.md", TDD ; "full_path")]
    #[test_case("/tdd/notes/mocking.md", NOTE ; "skill_relative_file")]
    #[test_case("/skills/to-spec/../tdd", TDD ; "parent_segment")]
    fn an_address_loads_its_page(address: &str, path: &str) {
        let loaded = library().load(address).unwrap();
        assert!(
            loaded.text.starts_with(&format!("Page `{PACK}/{path}`")),
            "{}",
            loaded.text
        );
        assert!(loaded.page.is_some());
    }

    #[test]
    fn an_address_cannot_climb_out_of_the_pack() {
        assert!(library().load("/../../etc/passwd").is_err());
    }

    #[test]
    fn an_unknown_address_names_the_nearest_pages() {
        let error = library().load("/td").unwrap_err();
        assert!(error.contains("`pack/skills/tdd/SKILL.md`"), "{error}");
    }

    #[test]
    fn a_directory_without_an_index_lists_its_pages() {
        let loaded = library().load("/tdd/notes").unwrap();
        assert!(loaded.text.contains("`pack/skills/tdd/notes/mocking.md`"));
        assert!(loaded.page.is_none());
    }

    fn grouped() -> Library {
        Library::new(
            PACK,
            BTreeMap::from([
                (SALES_README.to_owned(), NOTE_TEXT),
                (CALL_PREP.to_owned(), CALL_PREP_TEXT),
                (CALL_PREP_GUIDE.to_owned(), NOTE_TEXT),
                (SALES_BRIEF.to_owned(), BRIEF_TEXT),
                (MARKETING_BRIEF.to_owned(), BRIEF_TEXT),
            ]),
            Upstream::default(),
        )
    }

    #[test_case("sales/call-prep", "sales-call-prep" ; "grouped")]
    #[test_case("sales/competitive-brief", "sales-competitive-brief" ; "first_of_a_shared_name")]
    #[test_case("marketing/competitive-brief", "marketing-competitive-brief" ; "second_of_a_shared_name")]
    fn a_grouped_skill_is_named_by_its_group(name: &str, command: &str) {
        let library = grouped();
        let skill = library.skill(name).unwrap();
        assert_eq!(skill.command(), command);
        assert_eq!(skill.leaf(), name.rsplit('/').next().unwrap());
    }

    #[test_case("/sales/call-prep", CALL_PREP ; "skill")]
    #[test_case("/sales/call-prep/references/questions.md", CALL_PREP_GUIDE ; "skill_relative_file")]
    #[test_case("/marketing/competitive-brief", MARKETING_BRIEF ; "shared_name")]
    #[test_case("/sales", SALES_README ; "group_readme")]
    fn an_address_loads_its_grouped_page(address: &str, path: &str) {
        let loaded = grouped().load(address).unwrap();
        assert!(
            loaded.text.starts_with(&format!("Page `{PACK}/{path}`")),
            "{}",
            loaded.text
        );
    }

    #[test]
    fn a_grouped_skill_directory_lists_its_pages() {
        let loaded = grouped().load("/sales/call-prep/references").unwrap();
        assert!(loaded.text.contains(&format!("`{PACK}/{CALL_PREP_GUIDE}`")));
    }

    #[test]
    fn user_invocable_false_makes_a_skill_model_only() {
        let library = grouped();
        assert!(
            library
                .skill("marketing/competitive-brief")
                .unwrap()
                .model_only
        );
        assert!(!library.skill("sales/call-prep").unwrap().model_only);
    }

    #[test_case("sales/call-prep", Some("sales/call-prep") ; "grouped_skill")]
    #[test_case("sales/call-prep/references/questions.md", Some("sales/call-prep") ; "grouped_page")]
    #[test_case("sales/skills/call-prep/SKILL.md", Some("sales/call-prep") ; "grouped_full_path")]
    #[test_case("marketing/competitive-brief", Some("marketing/competitive-brief") ; "shared_name")]
    #[test_case("sales", None ; "group")]
    #[test_case("sales/skills", None ; "group_skills")]
    #[test_case("sales/README.md", None ; "group_page")]
    #[test_case("sales/call-prep-extra", None ; "longer_name")]
    fn an_address_belongs_to_its_grouped_skill(address: &str, expected: Option<&str>) {
        let library = grouped();
        let skill = library.skill_at(address).map(|skill| skill.name.as_str());
        assert_eq!(skill, expected);
    }

    #[test_case("tdd", Some("tdd") ; "skill")]
    #[test_case("tdd/notes/mocking.md", Some("tdd") ; "page")]
    #[test_case("skills/to-spec/SKILL.md", Some("to-spec") ; "full_path")]
    #[test_case("skills", None ; "listing")]
    #[test_case("../tdd", None ; "outside")]
    fn an_address_belongs_to_its_skill(address: &str, expected: Option<&str>) {
        let library = library();
        let skill = library.skill_at(address).map(|skill| skill.name.as_str());
        assert_eq!(skill, expected);
    }

    #[test_case(NOTICED_TDD_TEXT, TDD_TEXT ; "after_frontmatter")]
    #[test_case(NOTICED_NOTE_TEXT, NOTE_TEXT ; "without_frontmatter")]
    #[test_case(NOTICED_SCRIPT_TEXT, NOTICED_SCRIPT_TEXT ; "script_keeps_its_comment")]
    #[test_case(TDD_TEXT, TDD_TEXT ; "no_notice")]
    fn a_page_is_served_without_its_markdown_change_notice(text: &str, expected: &str) {
        assert_eq!(served(text), expected);
    }

    #[test]
    fn a_search_finds_the_page_with_every_word() {
        let loaded = library().load("?mock seams").unwrap();
        assert!(
            loaded.text.contains("pack/skills/tdd/notes/mocking.md"),
            "{}",
            loaded.text
        );
    }
}
