//! Follows what a file's imports and re-exports bind back to the definition.
//!
//! A call spells the name its file gives a function, which a rename or a barrel can separate from
//! the function's own name and file: `helper()` after `from pkg import helper`, where
//! `pkg/__init__.py` imports it from `.impl`. The written module is matched to files in the tree
//! the way each language finds modules, without its configuration, so several files can answer one
//! module and a package from outside answers none. A chain that ends at one definition across all
//! of them names the target. Anything else is left to the resolver's own rules.

use std::{
    collections::{BTreeSet, HashMap, HashSet},
    iter::successors,
    sync::Arc,
};

use workcell_source_languages::{Language, SymbolKind};

use crate::{
    model::{Facts, FileId, Link, NodeId, SourceFile},
    resolve::DIRECTORY_MODULE_STEMS,
};

/// Most modules one chain of re-exports is followed through. Barrels can re-export each other, and
/// a chain this long is given up rather than answered in part.
const MAX_CHAIN: usize = 64;
/// Extensions a JavaScript module specifier leaves out, in the order a bundler tries them.
const SCRIPT_EXTENSIONS: &[&str] = &[
    ".ts", ".tsx", ".d.ts", ".js", ".jsx", ".mts", ".cts", ".mjs", ".cjs",
];
/// Extensions a specifier names the compiled file by, where the tree holds its TypeScript source.
const COMPILED_EXTENSIONS: &[&str] = &[".js", ".jsx", ".mjs", ".cjs"];
/// Openings of a specifier that names a path of this package: `@/lib`, `~/lib`, `#web/lib`.
const PACKAGE_PATH_PREFIXES: &[&str] = &["@/", "~/", "#"];
const PYTHON_EXTENSION: &str = ".py";
const PYTHON_PACKAGE_FILE: &str = "__init__.py";
const PYTHON_SOURCE_DIRECTORY: &str = "src";

/// Where a name a file imports comes from.
#[derive(Debug, Eq, PartialEq)]
pub(crate) enum Origin<'a> {
    Definition(NodeId),
    /// The module is in the tree and calls it by this other name, but no single definition was
    /// found there.
    Renamed(&'a str),
}

/// The modules and import renames of one fact table, and of the wider tree it was drawn from.
pub(crate) struct Imports(Vec<Arc<Modules>>);

#[derive(Default)]
struct Modules {
    links: HashMap<String, Vec<Link>>,
    /// Paths by [`module_name`], ascending.
    by_name: HashMap<String, Vec<String>>,
    /// For every name some file renames, what it calls it.
    renames: HashMap<String, BTreeSet<String>>,
    /// The reverse of `renames`.
    originals: HashMap<String, BTreeSet<String>>,
}

impl Imports {
    pub(crate) fn build(facts: &Facts, wider: Option<&Self>) -> Self {
        let mut own = Modules::default();
        for file in &facts.files {
            for link in &file.links {
                if let (Some(local), Some(original)) = (&link.local, &link.original)
                    && local != original
                {
                    own.renames
                        .entry(original.clone())
                        .or_default()
                        .insert(local.clone());
                    own.originals
                        .entry(local.clone())
                        .or_default()
                        .insert(original.clone());
                }
            }
            if !follows_modules(file.language) {
                continue;
            }
            own.links.insert(file.path.clone(), file.links.clone());
            own.by_name
                .entry(module_name(file.language, &file.path).to_owned())
                .or_default()
                .push(file.path.clone());
        }
        let mut layers = vec![Arc::new(own)];
        layers.extend(wider.into_iter().flat_map(|wider| wider.0.iter().cloned()));
        Self(layers)
    }

    pub(crate) fn spellings(&self, name: &str) -> Vec<String> {
        self.closure(name, |modules| &modules.renames)
    }

    pub(crate) fn originals(&self, name: &str) -> Vec<String> {
        self.closure(name, |modules| &modules.originals)
    }

    fn closure(
        &self,
        name: &str,
        pairs: impl Fn(&Modules) -> &HashMap<String, BTreeSet<String>>,
    ) -> Vec<String> {
        let mut names = BTreeSet::from([name.to_owned()]);
        let mut pending = vec![name.to_owned()];
        while let Some(name) = pending.pop() {
            for other in self
                .0
                .iter()
                .filter_map(|modules| pairs(modules).get(&name))
                .flatten()
            {
                if names.insert(other.clone()) {
                    pending.push(other.clone());
                }
            }
        }
        names.into_iter().collect()
    }

    /// What `local` names in `file`, or what `local.member` names when `local` is a module, or
    /// `None` when no import of a module in the tree binds `local`.
    pub(crate) fn origin<'a>(
        &self,
        facts: &Facts,
        file: &'a SourceFile,
        local: &str,
        member: Option<&str>,
    ) -> Option<Origin<'a>> {
        let mut search = Search {
            imports: self,
            facts,
            seen: HashSet::new(),
            found: BTreeSet::new(),
        };
        let mut renamed = None;
        for link in &file.links {
            let (true, Some(module)) = (link.local.as_deref() == Some(local), &link.module) else {
                continue;
            };
            match (&link.original, member) {
                (None, Some(member)) => search.module(file.language, &file.path, module, member),
                (Some(original), Some(member)) if file.language == Language::Python => {
                    let separator = if module.ends_with('.') { "" } else { "." };
                    let submodule = format!("{module}{separator}{original}");
                    search.module(file.language, &file.path, &submodule, member);
                }
                (Some(original), None) => {
                    search.module(file.language, &file.path, module, original);
                }
                _ => {}
            }
            if let Some(original) = &link.original
                && original != local
                && (is_package_path(file.language, module)
                    || !self.files(file.language, &file.path, module).is_empty())
            {
                renamed = Some(Origin::Renamed(original));
            }
        }
        search.answer().map(Origin::Definition).or(renamed)
    }

    fn links(&self, path: &str) -> &[Link] {
        self.0
            .iter()
            .find_map(|modules| modules.links.get(path))
            .map_or(&[], Vec::as_slice)
    }

    fn holds(&self, path: &str) -> bool {
        self.0
            .iter()
            .any(|modules| modules.links.contains_key(path))
    }

    /// The files `module` can name when `path` imports it, sorted.
    fn files(&self, language: Language, path: &str, module: &str) -> BTreeSet<String> {
        let directory = directory_of(path);
        let first = |candidates: Vec<String>| {
            candidates
                .into_iter()
                .find(|candidate| self.holds(candidate))
                .into_iter()
                .collect()
        };
        match language {
            Language::Python => {
                let relative = module.trim_start_matches('.');
                let dots = module.len() - relative.len();
                let segments = relative.replace('.', "/");
                if dots > 0 {
                    return successors(Some(directory), |directory| Some(directory_of(directory)))
                        .nth(dots - 1)
                        .map(|package| first(python_files(package, &segments)))
                        .unwrap_or_default();
                }
                let nearest = successors(Some(directory), |directory| {
                    (!directory.is_empty()).then(|| directory_of(directory))
                })
                .filter(|root| !self.holds(&join(root, PYTHON_PACKAGE_FILE)))
                .flat_map(|root| [root.to_owned(), join(root, PYTHON_SOURCE_DIRECTORY)])
                .map(|root| first(python_files(&root, &segments)))
                .find(|files: &BTreeSet<String>| !files.is_empty());
                match nearest {
                    Some(files) => files,
                    // One word is too little to tell a module of this tree from one outside it.
                    None if !segments.contains('/') => BTreeSet::new(),
                    None => self.ending_with(&segments, python_files),
                }
            }
            Language::Kotlin => {
                let package = module.replace('.', "/");
                self.named(last_segment(&package))
                    .filter(|path| is_or_ends_with(directory_of(path), &package))
                    .cloned()
                    .collect()
            }
            _ if module.starts_with('.') => normalized(directory, module)
                .map(|module| first(script_files("", &module)))
                .unwrap_or_default(),
            _ if is_package_path(language, module) => match module.split_once('/') {
                Some((_, rest)) => self.ending_with(rest, script_files),
                None => BTreeSet::new(),
            },
            _ => BTreeSet::new(),
        }
    }

    /// Every file that is `module` under some directory.
    fn ending_with(
        &self,
        module: &str,
        spelled: impl Fn(&str, &str) -> Vec<String>,
    ) -> BTreeSet<String> {
        let endings = spelled("", module);
        self.named(module_name(Language::TypeScript, module))
            .filter(|path| endings.iter().any(|ending| is_or_ends_with(path, ending)))
            .cloned()
            .collect()
    }

    fn named(&self, name: &str) -> impl Iterator<Item = &String> {
        self.0
            .iter()
            .filter_map(move |modules| modules.by_name.get(name))
            .flatten()
    }
}

/// One walk from an imported name to its definitions.
struct Search<'a> {
    imports: &'a Imports,
    facts: &'a Facts,
    seen: HashSet<(String, String)>,
    found: BTreeSet<NodeId>,
}

impl Search<'_> {
    fn answer(self) -> Option<NodeId> {
        (self.seen.len() <= MAX_CHAIN && self.found.len() == 1)
            .then(|| self.found.first().copied())
            .flatten()
    }

    fn module(&mut self, language: Language, from: &str, module: &str, name: &str) {
        for path in self.imports.files(language, from, module) {
            self.exported(language, &path, name);
        }
    }

    /// Finds what `name` is in the module at `path`: its own definition, else what its imports and
    /// re-exports bind the name to.
    fn exported(&mut self, language: Language, path: &str, name: &str) {
        if self.seen.len() > MAX_CHAIN || !self.seen.insert((path.to_owned(), name.to_owned())) {
            return;
        }
        let defined = top_level(self.facts, path, name);
        if !defined.is_empty() {
            self.found.extend(defined);
            return;
        }
        let imports = self.imports;
        let links = imports.links(path);
        let mut bound = false;
        for link in links {
            if link.local.as_deref() != Some(name) {
                continue;
            }
            bound = true;
            match (&link.module, &link.original) {
                (Some(module), Some(original)) => self.module(language, path, module, original),
                (None, Some(original)) => self.exported(language, path, original),
                (_, None) => {}
            }
        }
        if bound {
            return;
        }
        for link in links {
            if let (None, Some(module)) = (&link.local, &link.module) {
                self.module(language, path, module, name);
            }
        }
    }
}

/// The definitions of `name` in the file at `path` that no other definition surrounds.
fn top_level(facts: &Facts, path: &str, name: &str) -> Vec<NodeId> {
    let Ok(file) = facts
        .files
        .binary_search_by(|file| file.path.as_str().cmp(path))
    else {
        return Vec::new();
    };
    let Ok(file) = FileId::try_from(file) else {
        return Vec::new();
    };
    let mut end = 0;
    let mut found = Vec::new();
    for definition in facts.definitions_in(file) {
        if definition.span.start >= end {
            end = definition.span.end;
            if definition.name == name && definition.kind != SymbolKind::Section {
                found.push(definition.node);
            }
        }
    }
    found
}

const fn follows_modules(language: Language) -> bool {
    matches!(
        language,
        Language::Python
            | Language::TypeScript
            | Language::Tsx
            | Language::JavaScript
            | Language::Kotlin
    )
}

fn is_package_path(language: Language, module: &str) -> bool {
    !matches!(language, Language::Python | Language::Kotlin)
        && PACKAGE_PATH_PREFIXES
            .iter()
            .any(|prefix| module.starts_with(prefix))
}

/// The word a module is looked up by: its file stem, or its directory where the stem stands for
/// the directory. Kotlin imports name a package, which is a directory.
fn module_name(language: Language, path: &str) -> &str {
    let file = last_segment(path);
    let stem = file.split('.').next().unwrap_or(file);
    if language == Language::Kotlin || DIRECTORY_MODULE_STEMS.contains(&stem) {
        last_segment(directory_of(path))
    } else {
        stem
    }
}

fn python_files(root: &str, module: &str) -> Vec<String> {
    let base = join(root, module);
    let mut files = vec![join(&base, PYTHON_PACKAGE_FILE)];
    if !module.is_empty() {
        files.push(format!("{base}{PYTHON_EXTENSION}"));
    }
    files
}

fn script_files(root: &str, module: &str) -> Vec<String> {
    let base = join(root, module);
    let source = COMPILED_EXTENSIONS
        .iter()
        .find_map(|extension| base.strip_suffix(extension));
    let index = join(&base, "index");
    [Some(base.as_str()), source, Some(&index)]
        .into_iter()
        .flatten()
        .flat_map(|stem| {
            SCRIPT_EXTENSIONS
                .iter()
                .map(move |extension| format!("{stem}{extension}"))
        })
        .chain([base.clone()])
        .collect()
}

/// `directory` with the relative specifier `module` applied, or `None` when it leaves the tree.
fn normalized(directory: &str, module: &str) -> Option<String> {
    let mut segments: Vec<&str> = directory
        .split('/')
        .filter(|segment| !segment.is_empty())
        .collect();
    for segment in module.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                segments.pop()?;
            }
            segment => segments.push(segment),
        }
    }
    Some(segments.join("/"))
}

fn directory_of(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(directory, _)| directory)
}

fn last_segment(path: &str) -> &str {
    path.rsplit_once('/').map_or(path, |(_, last)| last)
}

fn join(directory: &str, name: &str) -> String {
    match (directory, name) {
        ("", name) => name.to_owned(),
        (directory, "") => directory.to_owned(),
        (directory, name) => format!("{directory}/{name}"),
    }
}

fn is_or_ends_with(path: &str, ending: &str) -> bool {
    path.strip_suffix(ending)
        .is_some_and(|before| before.is_empty() || before.ends_with('/'))
}
