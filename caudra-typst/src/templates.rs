//! Typst templates, each a template package in Typst's own format: a folder with a `typst.toml`
//! whose `[template]` names the folder a new document is copied from and the file it starts at.
//!
//! The builtin templates are embedded in the binary. A user's own live in the Caudra config
//! folder's `typst-templates/<name>/`, and a project's in `.caudra/typst-templates/<name>/`. On a
//! name clash the project's template wins over the user's, which wins over the builtin one.
//! Reading templates never leaves the folder that holds them: the templates folder must resolve
//! inside the project, or inside the config folder for the user's, and a link that leads out of a
//! template, or out of its templates folder, is refused. A template is bounded by
//! [`MAX_TEMPLATE_FILES`], [`MAX_TEMPLATE_BYTES`] and [`MAX_FILE_BYTES`] for each file, and the
//! catalog by [`MAX_CATALOG_TEMPLATES`], [`MAX_MANIFEST_BYTES`] and [`MAX_CATALOG_TEXT_BYTES`]. A
//! template that cannot be read is left out of the [`Catalog`] with a warning, and so is any
//! template of the same name with a lower priority, so its name is never silently another one.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fs;
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};

use caudra_config::PROJECT_DIR;
use caudra_files::fs::confined::{self, MAX_FILE_BYTES, Root, WalkedKind};
use include_dir::{Dir, DirEntry, include_dir};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use typst::syntax::package::PackageManifest;

/// The folder below the Caudra config folder and the project's `.caudra/` that holds templates.
pub const TEMPLATES_SUBDIR: &str = "typst-templates";
pub const MANIFEST_FILE: &str = "typst.toml";
/// The most files one template copies.
pub const MAX_TEMPLATE_FILES: usize = 64;
/// The most bytes one template copies, over all its files. Each file holds at most
/// [`MAX_FILE_BYTES`].
pub const MAX_TEMPLATE_BYTES: u64 = 32 * 1024 * 1024;
/// The most user and project templates a catalog reads.
pub const MAX_CATALOG_TEMPLATES: usize = 256;
/// The most entries a catalog reads from one templates folder.
pub const MAX_FOLDER_ENTRIES: usize = 1024;
/// The most bytes a template's `typst.toml` holds.
pub const MAX_MANIFEST_BYTES: u64 = 64 * 1024;
/// The most bytes of descriptions and warnings a catalog holds, over all its templates.
pub const MAX_CATALOG_TEXT_BYTES: usize = 64 * 1024;
pub const EXISTS: &str = "already exists, and a template never replaces a file";
pub const OUTSIDE: &str = "is not a path inside the project";
pub const NOT_TYPST: &str = "must name a .typ file";
pub const FOLDER_CHANGED: &str = "a folder on its way changed after the files were planned";
const UNREADABLE_TEMPLATE: &str = "a template of this name could not be read";
const TYPST_EXTENSION: &str = ".typ";
const CURRENT_FOLDER: &str = ".";
const SEPARATOR: char = '/';
const HIDDEN_PREFIX: char = '.';
const CLIPPED: char = '…';

static BUILTIN: Dir<'static> = include_dir!("$CARGO_MANIFEST_DIR/templates");

/// Where a template comes from, in the order a name clash is settled: a later one wins.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Source {
    Builtin,
    User,
    Project,
}

impl Source {
    pub fn name(self) -> &'static str {
        match self {
            Self::Builtin => "builtin",
            Self::User => "user",
            Self::Project => "project",
        }
    }
}

/// What a listing tells of one template.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Summary {
    pub name: String,
    pub description: String,
    pub source: Source,
}

#[derive(Debug, Error, PartialEq)]
pub enum TemplateError {
    #[error("no template is named {name:?}. The templates are {known}")]
    Unknown { name: String, known: String },
    #[error("the template {name:?} cannot be used: {why}")]
    Malformed { name: String, why: String },
    #[error("{0:?} {NOT_TYPST}")]
    NotTypst(String),
    #[error("{0:?} {OUTSIDE}")]
    Outside(String),
    #[error("{} {EXISTS}. Nothing was created", .0.join(", "))]
    Exists(Vec<String>),
    #[error("creating {path} failed: {why}. {}", created_note(.created))]
    Write {
        path: String,
        why: String,
        created: Vec<String>,
    },
}

fn created_note(created: &[String]) -> String {
    match created {
        [] => "Nothing was created".to_owned(),
        created => format!("Created before it failed: {}", created.join(", ")),
    }
}

/// Every template a project can start a document from, by name.
pub struct Catalog {
    templates: BTreeMap<String, Template>,
    /// Why each template that could not be read was left out.
    pub skipped: Vec<String>,
    /// The names whose template of the highest priority was left out, with why.
    blocked: BTreeMap<String, String>,
    /// The user and project templates read so far.
    on_disk: usize,
    /// The bytes of descriptions and warnings the catalog may still hold.
    text_left: usize,
}

struct Template {
    summary: Summary,
    place: Place,
    /// The folder inside the package a new document is copied from, empty for the package itself.
    folder: String,
    /// The file a new document starts at, relative to [`Self::folder`].
    entrypoint: String,
}

enum Place {
    Builtin(&'static Dir<'static>),
    /// The template's folder, and its `typst.toml`, every link resolved.
    Disk {
        package: PathBuf,
        manifest: PathBuf,
    },
}

/// One file of a template: its path below the template's folder, its bytes, and for a template
/// on disk the file it was read from.
struct TemplateFile {
    relative: String,
    bytes: Cow<'static, [u8]>,
    source: Option<PathBuf>,
}

/// The user's templates folder, in the Caudra config folder.
pub fn user_dir() -> Option<PathBuf> {
    caudra_storage::paths::config_dir_path()
        .ok()
        .map(|config| config.join(TEMPLATES_SUBDIR))
}

/// The templates folder of the project at `project`.
pub fn project_dir(project: &Path) -> PathBuf {
    project.join(PROJECT_DIR).join(TEMPLATES_SUBDIR)
}

impl Default for Catalog {
    fn default() -> Self {
        Self {
            templates: BTreeMap::new(),
            skipped: Vec::new(),
            blocked: BTreeMap::new(),
            on_disk: 0,
            text_left: MAX_CATALOG_TEXT_BYTES,
        }
    }
}

impl Catalog {
    /// The builtin templates, then the user's, then those of the project at `project`. Each
    /// templates folder is read only when it resolves inside the folder that holds it: the
    /// config folder, or the project.
    pub fn discover(project: &Path) -> Self {
        Self::below(
            caudra_storage::paths::config_dir_path().ok().as_deref(),
            project,
        )
    }

    /// The builtin templates, then those of the config folder `config`, then the project's.
    fn below(config: Option<&Path>, project: &Path) -> Self {
        let mut catalog = Self::builtin();
        if let Some(config) = config {
            catalog.add_below(config, TEMPLATES_SUBDIR, Source::User);
        }
        let in_project = format!("{PROJECT_DIR}{SEPARATOR}{TEMPLATES_SUBDIR}");
        catalog.add_below(project, &in_project, Source::Project);
        catalog
    }

    /// The builtin templates, then those in `user`, then those in `project`, when given.
    pub fn from_dirs(user: Option<&Path>, project: Option<&Path>) -> Self {
        let mut catalog = Self::builtin();
        let folders = [(user, Source::User), (project, Source::Project)];
        for (folder, source) in folders {
            if let Some(folder) = folder.filter(|folder| folder.is_dir()) {
                catalog.add_folder(folder, source);
            }
        }
        catalog
    }

    fn builtin() -> Self {
        let mut catalog = Self::default();
        for package in BUILTIN.dirs() {
            let name = folder_name(package.path());
            match builtin(package) {
                Ok(template) => catalog.add(&name, template),
                Err(why) => catalog.skip_template(&name, Source::Builtin, &why),
            }
        }
        catalog
    }

    /// Every template, sorted by name.
    pub fn summaries(&self) -> Vec<Summary> {
        self.templates
            .values()
            .map(|template| template.summary.clone())
            .collect()
    }

    /// The `typst.toml` each template of `source` read its description from, by template name,
    /// each as the file a link leads to. Builtin templates have none.
    pub fn manifests(&self, source: Source) -> Vec<(String, PathBuf)> {
        self.templates
            .iter()
            .filter(|(_, template)| template.summary.source == source)
            .filter_map(|(name, template)| match &template.place {
                Place::Disk { manifest, .. } => Some((name.clone(), manifest.clone())),
                Place::Builtin(_) => None,
            })
            .collect()
    }

    /// Leaves out the template `name`, which the caller may not read, with `why`, as a template
    /// that cannot be read is left out.
    pub fn withhold(&mut self, name: &str, why: &str) {
        if let Some(template) = self.templates.get(name) {
            let source = template.summary.source;
            self.skip_template(name, source, why);
        }
    }

    /// What starting `main`, a path relative to the project at `project`, from the template
    /// `name` would create, refused when a file other than one with the same bytes is already
    /// there, or a path leads out of the project. A template whose starting file sits in a
    /// sub-folder keeps it, so its relative imports still work, and [`Plan::main`] says where the
    /// new document is.
    pub fn plan(&self, name: &str, project: &Path, main: &str) -> Result<Plan, TemplateError> {
        if let Some(why) = self.blocked.get(name) {
            return Err(TemplateError::Malformed {
                name: name.to_owned(),
                why: why.clone(),
            });
        }
        let template = self
            .templates
            .get(name)
            .ok_or_else(|| TemplateError::Unknown {
                name: name.to_owned(),
                known: self
                    .templates
                    .keys()
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", "),
            })?;
        if !main.ends_with(TYPST_EXTENSION) {
            return Err(TemplateError::NotTypst(main.to_owned()));
        }
        let outside = || TemplateError::Outside(main.to_owned());
        confined::validate(main).map_err(|_| outside())?;
        let root = Root::new(project).map_err(|_| outside())?;
        let (folder, file_name) = match main.rsplit_once(SEPARATOR) {
            Some((folder, file_name)) => (format!("{folder}{SEPARATOR}"), file_name),
            None => (String::new(), main),
        };
        let entry_folder = match template.entrypoint.rsplit_once(SEPARATOR) {
            Some((entry_folder, _)) => format!("{entry_folder}{SEPARATOR}"),
            None => String::new(),
        };
        let new_main = format!("{folder}{entry_folder}{file_name}");
        let mut files: Vec<Planned> = Vec::new();
        let mut sources = Vec::new();
        let mut existing = Vec::new();
        let template_files = template.files().map_err(|why| TemplateError::Malformed {
            name: name.to_owned(),
            why,
        })?;
        for file in template_files {
            sources.extend(file.source);
            let is_main = file.relative == template.entrypoint;
            let relative = match is_main {
                true => new_main.clone(),
                false => format!("{folder}{}", file.relative),
            };
            let path = root
                .entry_path(&relative)
                .map_err(|_| TemplateError::Outside(relative.clone()))?;
            if fs::symlink_metadata(&path).is_ok() {
                if is_main || !holds(&path, &file.bytes) {
                    existing.push(relative);
                }
                continue;
            }
            if files.iter().any(|planned| planned.path == path) {
                return Err(TemplateError::Malformed {
                    name: name.to_owned(),
                    why: format!("two of its files would both be {relative}"),
                });
            }
            files.push(Planned {
                relative,
                path,
                bytes: file.bytes,
            });
        }
        if !existing.is_empty() {
            return Err(TemplateError::Exists(existing));
        }
        Ok(Plan {
            root,
            files,
            sources,
            main: new_main,
        })
    }

    fn add(&mut self, name: &str, mut template: Template) {
        let description = std::mem::take(&mut template.summary.description);
        template.summary.description = self.budgeted(description);
        self.blocked.remove(name);
        self.templates.insert(name.to_owned(), template);
    }

    /// Leaves out the template `name` of `source`, and any of a lower priority by that name.
    fn skip_template(&mut self, name: &str, source: Source, why: &str) {
        let mut why = self.skip(name, source, why);
        if why.is_empty() {
            UNREADABLE_TEMPLATE.clone_into(&mut why);
        }
        self.templates.remove(name);
        self.blocked.insert(name.to_owned(), why);
    }

    /// Notes that `what` of `source` was left out, and gives the note.
    fn skip(&mut self, what: &str, source: Source, why: &str) -> String {
        let source = source.name();
        tracing::warn!(template = what, source, why, "skipped a Typst template");
        let note = self.budgeted(format!("the {source} template {what:?} was skipped: {why}"));
        if !note.is_empty() {
            self.skipped.push(note.clone());
        }
        note
    }

    /// `text` within the bytes of text the catalog may still hold, clipped to them.
    fn budgeted(&mut self, mut text: String) -> String {
        if text.len() > self.text_left {
            let mut end = self.text_left.saturating_sub(CLIPPED.len_utf8());
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            text.truncate(end);
            if end > 0 {
                text.push(CLIPPED);
            }
        }
        self.text_left -= text.len();
        text
    }

    /// Reads the templates folder `relative` below `base`, refused when it leads out of `base`.
    fn add_below(&mut self, base: &Path, relative: &str, source: Source) {
        let Ok(base_root) = Root::new(base) else {
            return;
        };
        match base_root.resolve(relative) {
            Ok(folder) if folder.is_dir() => self.add_folder(&folder, source),
            Ok(_) => {}
            Err(confined::Error::Io(error))
                if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {}
            Err(error) => {
                self.skip(relative, source, &error.to_string());
            }
        }
    }

    fn add_folder(&mut self, folder: &Path, source: Source) {
        let root = match Root::new(folder) {
            Ok(root) => root,
            Err(error) => {
                self.skip(&folder.display().to_string(), source, &error.to_string());
                return;
            }
        };
        let Ok(entries) = fs::read_dir(root.path()) else {
            return;
        };
        let mut names: Vec<String> = entries
            .filter_map(Result::ok)
            .filter_map(|entry| entry.file_name().into_string().ok())
            .filter(|name| !name.starts_with(HIDDEN_PREFIX))
            .take(MAX_FOLDER_ENTRIES + 1)
            .collect();
        if names.len() > MAX_FOLDER_ENTRIES {
            names.truncate(MAX_FOLDER_ENTRIES);
            let why =
                format!("it holds over {MAX_FOLDER_ENTRIES} entries, and the rest are left out");
            self.skip(&folder.display().to_string(), source, &why);
        }
        names.sort();
        for name in names {
            let package = match root.resolve(&name) {
                Ok(package) if package.is_dir() => package,
                Ok(_) => continue,
                Err(error) => {
                    self.skip_template(&name, source, &error.to_string());
                    continue;
                }
            };
            if self.on_disk == MAX_CATALOG_TEMPLATES {
                let why =
                    format!("only {MAX_CATALOG_TEMPLATES} user and project templates are read");
                self.skip_template(&name, source, &why);
                continue;
            }
            self.on_disk += 1;
            match on_disk(&name, &package, source) {
                Ok(template) => self.add(&name, template),
                Err(why) => self.skip_template(&name, source, &why),
            }
        }
    }
}

impl Template {
    /// Every file of the template's folder by its path below it, with its bytes.
    fn files(&self) -> Result<Vec<TemplateFile>, String> {
        let files = match &self.place {
            Place::Builtin(package) => {
                let folder = match self.folder.is_empty() {
                    true => *package,
                    false => package
                        .get_dir(package.path().join(&self.folder))
                        .ok_or_else(|| format!("it has no folder {}", self.folder))?,
                };
                let mut files = Vec::new();
                builtin_files(folder, folder.path(), &mut files);
                files
            }
            Place::Disk { package, .. } => disk_files(package, &self.folder)?,
        };
        if files.len() > MAX_TEMPLATE_FILES {
            return Err(format!("it has over {MAX_TEMPLATE_FILES} files"));
        }
        if files
            .iter()
            .map(|file| file.bytes.len() as u64)
            .sum::<u64>()
            > MAX_TEMPLATE_BYTES
        {
            return Err(format!("its files hold over {MAX_TEMPLATE_BYTES} bytes"));
        }
        if !files.iter().any(|file| file.relative == self.entrypoint) {
            return Err(format!("it has no file {}", self.entrypoint));
        }
        Ok(files)
    }
}

fn folder_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Whether the file at `path`, followed by no link, holds exactly `bytes`.
fn holds(path: &Path, bytes: &[u8]) -> bool {
    let Ok(file) = confined::open_no_follow(path) else {
        return false;
    };
    let mut held = Vec::new();
    file.take(bytes.len() as u64 + 1)
        .read_to_end(&mut held)
        .is_ok_and(|_| held == bytes)
}

/// The template `name` a manifest's text describes, at `place`.
fn template(name: &str, manifest: &str, source: Source, place: Place) -> Result<Template, String> {
    let manifest: PackageManifest = toml::from_str(manifest)
        .map_err(|error| format!("{MANIFEST_FILE} is malformed: {}", error.message()))?;
    let info = manifest
        .template
        .ok_or_else(|| format!("{MANIFEST_FILE} has no [template] section"))?;
    let folder = match info.path.as_str() {
        CURRENT_FOLDER => String::new(),
        folder => folder.trim_end_matches(SEPARATOR).to_owned(),
    };
    let bad_path = |field: &str, value: &str| {
        format!("[template] {field} {value:?} is not a plain relative path")
    };
    confined::validate(&folder).map_err(|_| bad_path("path", &folder))?;
    confined::validate(&info.entrypoint).map_err(|_| bad_path("entrypoint", &info.entrypoint))?;
    if info.entrypoint.is_empty() {
        return Err(bad_path("entrypoint", &info.entrypoint));
    }
    Ok(Template {
        summary: Summary {
            name: name.to_owned(),
            description: manifest
                .package
                .description
                .map(|description| description.to_string())
                .unwrap_or_default(),
            source,
        },
        place,
        folder,
        entrypoint: info.entrypoint.to_string(),
    })
}

fn builtin(package: &'static Dir<'static>) -> Result<Template, String> {
    let manifest = package
        .get_file(package.path().join(MANIFEST_FILE))
        .and_then(|file| file.contents_utf8())
        .ok_or_else(|| format!("it has no {MANIFEST_FILE}"))?;
    template(
        &folder_name(package.path()),
        manifest,
        Source::Builtin,
        Place::Builtin(package),
    )
}

/// The template `name` in the folder `package`, reading nothing outside it.
fn on_disk(name: &str, package: &Path, source: Source) -> Result<Template, String> {
    let root = Root::new(package).map_err(|error| error.to_string())?;
    let unreadable = |why: String| format!("{MANIFEST_FILE} cannot be read: {why}");
    let manifest_path = root
        .resolve(MANIFEST_FILE)
        .map_err(|error| unreadable(error.to_string()))?;
    let manifest = read_bounded(&manifest_path, MAX_MANIFEST_BYTES).map_err(unreadable)?;
    let manifest =
        String::from_utf8(manifest).map_err(|_| format!("{MANIFEST_FILE} is not UTF-8 text"))?;
    let template = template(
        name,
        &manifest,
        source,
        Place::Disk {
            package: root.path().to_path_buf(),
            manifest: manifest_path,
        },
    )?;
    let entry = join(&template.folder, &template.entrypoint);
    if !root.resolve(&entry).is_ok_and(|path| path.is_file()) {
        return Err(format!("it has no file {entry}"));
    }
    Ok(template)
}

/// The file at the canonical `path`, followed by no link, refused past `limit` bytes.
fn read_bounded(path: &Path, limit: u64) -> Result<Vec<u8>, String> {
    let file = confined::open_no_follow(path).map_err(|error| error.to_string())?;
    let mut bytes = Vec::new();
    file.take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| error.to_string())?;
    if bytes.len() as u64 > limit {
        return Err(format!("it holds over {limit} bytes"));
    }
    Ok(bytes)
}

fn join(folder: &str, relative: &str) -> String {
    match folder.is_empty() {
        true => relative.to_owned(),
        false => format!("{folder}{SEPARATOR}{relative}"),
    }
}

fn builtin_files(dir: &'static Dir<'static>, base: &Path, files: &mut Vec<TemplateFile>) {
    for entry in dir.entries() {
        match entry {
            DirEntry::Dir(nested) => builtin_files(nested, base, files),
            DirEntry::File(file) => {
                let relative = file.path().strip_prefix(base).unwrap_or(file.path());
                files.push(TemplateFile {
                    relative: relative.to_string_lossy().replace('\\', "/"),
                    bytes: Cow::Borrowed(file.contents()),
                    source: None,
                });
            }
        }
    }
}

/// The files below `folder` of the package at `package`, each read from the file it resolves to
/// and held to [`MAX_FILE_BYTES`]. A link is read as the file it leads to, and refused when it
/// leads out of the package or to a folder.
fn disk_files(package: &Path, folder: &str) -> Result<Vec<TemplateFile>, String> {
    let root = Root::new(package).map_err(|error| error.to_string())?;
    let mut files = Vec::new();
    let mut bytes = 0;
    let entries = root
        .walk(folder, true)
        .map_err(|error| format!("its folder {folder:?} cannot be read: {error}"))?;
    for entry in entries {
        let entry = entry.map_err(|error| error.to_string())?;
        if entry.kind == WalkedKind::Directory {
            continue;
        }
        if files.len() == MAX_TEMPLATE_FILES {
            return Err(format!("it has over {MAX_TEMPLATE_FILES} files"));
        }
        let unreadable = |why: String| format!("{} cannot be read: {why}", entry.path);
        let source = root
            .resolve(&join(folder, &entry.path))
            .map_err(|error| unreadable(error.to_string()))?;
        let read = read_bounded(&source, MAX_FILE_BYTES).map_err(unreadable)?;
        bytes += read.len() as u64;
        if bytes > MAX_TEMPLATE_BYTES {
            return Err(format!("its files hold over {MAX_TEMPLATE_BYTES} bytes"));
        }
        files.push(TemplateFile {
            relative: entry.path,
            bytes: Cow::Owned(read),
            source: Some(source),
        });
    }
    Ok(files)
}

/// The files starting a document from a template creates, none of them there yet.
pub struct Plan {
    root: Root,
    files: Vec<Planned>,
    sources: Vec<PathBuf>,
    main: String,
}

struct Planned {
    relative: String,
    path: PathBuf,
    bytes: Cow<'static, [u8]>,
}

impl Plan {
    /// Every file the plan creates, each where it goes once the links on the way are resolved.
    pub fn paths(&self) -> Vec<PathBuf> {
        self.files
            .iter()
            .map(|planned| planned.path.clone())
            .collect()
    }

    /// The files of a user or project template the plan copies from, each as the file a link
    /// leads to. Empty for a builtin template, whose files are in the binary.
    pub fn sources(&self) -> &[PathBuf] {
        &self.sources
    }

    /// The new document's main file, relative to the project.
    pub fn main(&self) -> &str {
        &self.main
    }

    /// Creates every file, never over one already there, and gives their paths relative to the
    /// project. Each file goes only where [`Self::paths`] said: a folder on the way that leads
    /// elsewhere since refuses it.
    pub fn create(self) -> Result<Vec<String>, TemplateError> {
        let mut created = Vec::new();
        for planned in self.files {
            let written = self
                .root
                .create_parents(&planned.relative)
                .map_err(|error| error.to_string())
                .and_then(|()| match self.root.entry_path(&planned.relative) {
                    Ok(path) if path == planned.path => Ok(()),
                    Ok(_) => Err(FOLDER_CHANGED.to_owned()),
                    Err(error) => Err(error.to_string()),
                })
                .and_then(|()| {
                    self.root
                        .upload(&planned.relative, planned.bytes.as_ref(), false)
                        .map_err(|error| error.to_string())
                });
            if let Err(why) = written {
                return Err(TemplateError::Write {
                    path: planned.relative,
                    why,
                    created,
                });
            }
            created.push(planned.relative);
        }
        Ok(created)
    }
}

#[cfg(test)]
mod tests;
