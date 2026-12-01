//! Typst templates, each a template package in Typst's own format: a folder with a `typst.toml`
//! whose `[template]` names the folder a new document is copied from and the file it starts at.
//!
//! The builtin templates are embedded in the binary. A user's own live in the Caudra config
//! folder's `typst-templates/<name>/`, and a project's in `.caudra/typst-templates/<name>/`. On a
//! name clash the project's template wins over the user's, which wins over the builtin one.
//! Reading a template never leaves its folder: a link that leads out of it, or out of the folder
//! that holds it, is refused, and a template is bounded by [`MAX_TEMPLATE_FILES`] and
//! [`MAX_TEMPLATE_BYTES`]. A template that cannot be read is left out of the [`Catalog`] with a
//! warning.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use caudra_config::PROJECT_DIR;
use caudra_files::fs::confined::{self, Root, WalkedKind};
use include_dir::{Dir, DirEntry, include_dir};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use typst::syntax::package::PackageManifest;

/// The folder below the Caudra config folder and the project's `.caudra/` that holds templates.
pub const TEMPLATES_SUBDIR: &str = "typst-templates";
pub const MANIFEST_FILE: &str = "typst.toml";
/// The most files one template copies.
pub const MAX_TEMPLATE_FILES: usize = 64;
/// The most bytes one template copies, over all its files.
pub const MAX_TEMPLATE_BYTES: u64 = 32 * 1024 * 1024;
const TYPST_EXTENSION: &str = ".typ";
const CURRENT_FOLDER: &str = ".";
const SEPARATOR: char = '/';

static BUILTIN: Dir<'static> = include_dir!("$CARGO_MANIFEST_DIR/templates");

/// One file of a template: its path below the template's folder, and its bytes.
type TemplateFile = (String, Cow<'static, [u8]>);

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
    #[error("{0:?} must name a .typ file")]
    NotTypst(String),
    #[error("{0:?} is not a path inside the project")]
    Outside(String),
    #[error("{} already exists, and a template never replaces a file. Nothing was created", .0.join(", "))]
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
#[derive(Default)]
pub struct Catalog {
    templates: BTreeMap<String, Template>,
    /// Why each template that could not be read was left out.
    pub skipped: Vec<String>,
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
    /// The template's folder, every link in it resolved.
    Disk(PathBuf),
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

impl Catalog {
    /// The builtin templates, then the user's, then those of the project at `project`.
    pub fn discover(project: &Path) -> Self {
        Self::from_dirs(user_dir().as_deref(), Some(&project_dir(project)))
    }

    /// The builtin templates, then those in `user`, then those in `project`, when given.
    pub fn from_dirs(user: Option<&Path>, project: Option<&Path>) -> Self {
        let mut catalog = Self::default();
        for package in BUILTIN.dirs() {
            let name = folder_name(package.path());
            match builtin(package) {
                Ok(template) => catalog.add(&name, template),
                Err(why) => catalog.skip(&name, Source::Builtin, &why),
            }
        }
        let folders = [(user, Source::User), (project, Source::Project)];
        for (folder, source) in folders {
            if let Some(folder) = folder.filter(|folder| folder.is_dir()) {
                catalog.add_folder(folder, source);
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

    /// What starting `main`, a path relative to the project at `project`, from the template
    /// `name` would create, refused when a file is already there or a path leads out of the
    /// project.
    pub fn plan(&self, name: &str, project: &Path, main: &str) -> Result<Plan, TemplateError> {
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
        let mut files: Vec<Planned> = Vec::new();
        let mut existing = Vec::new();
        for (relative, bytes) in template.files().map_err(|why| TemplateError::Malformed {
            name: name.to_owned(),
            why,
        })? {
            let relative = match relative == template.entrypoint {
                true => format!("{folder}{file_name}"),
                false => format!("{folder}{relative}"),
            };
            let path = root
                .entry_path(&relative)
                .map_err(|_| TemplateError::Outside(relative.clone()))?;
            if fs::symlink_metadata(&path).is_ok() {
                existing.push(relative);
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
                bytes,
            });
        }
        if !existing.is_empty() {
            return Err(TemplateError::Exists(existing));
        }
        Ok(Plan {
            root,
            files,
            main: main.to_owned(),
        })
    }

    fn add(&mut self, name: &str, template: Template) {
        self.templates.insert(name.to_owned(), template);
    }

    fn skip(&mut self, name: &str, source: Source, why: &str) {
        let source = source.name();
        tracing::warn!(template = name, source, why, "skipped a Typst template");
        self.skipped
            .push(format!("the {source} template {name:?} was skipped: {why}"));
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
            .collect();
        names.sort();
        for name in names {
            let found = root
                .resolve(&name)
                .map_err(|error| error.to_string())
                .and_then(|package| match package.is_dir() {
                    true => on_disk(&name, &package, source),
                    false => Err(format!("{name} is not a folder")),
                });
            match found {
                Ok(template) => self.add(&name, template),
                Err(why) => self.skip(&name, source, &why),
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
            Place::Disk(package) => disk_files(package, &self.folder)?,
        };
        if files.len() > MAX_TEMPLATE_FILES {
            return Err(format!("it has over {MAX_TEMPLATE_FILES} files"));
        }
        if files
            .iter()
            .map(|(_, bytes)| bytes.len() as u64)
            .sum::<u64>()
            > MAX_TEMPLATE_BYTES
        {
            return Err(format!("its files hold over {MAX_TEMPLATE_BYTES} bytes"));
        }
        if !files.iter().any(|(path, _)| *path == self.entrypoint) {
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
    let manifest = root
        .read(MANIFEST_FILE)
        .map_err(|error| format!("{MANIFEST_FILE} cannot be read: {error}"))?;
    let manifest =
        String::from_utf8(manifest).map_err(|_| format!("{MANIFEST_FILE} is not UTF-8 text"))?;
    let template = template(
        name,
        &manifest,
        source,
        Place::Disk(root.path().to_path_buf()),
    )?;
    let entry = join(&template.folder, &template.entrypoint);
    if !root.resolve(&entry).is_ok_and(|path| path.is_file()) {
        return Err(format!("it has no file {entry}"));
    }
    Ok(template)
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
                let relative = relative.to_string_lossy().replace('\\', "/");
                files.push((relative, Cow::Borrowed(file.contents())));
            }
        }
    }
}

/// The files below `folder` of the package at `package`. A link is read as the file it leads to,
/// and refused when it leads out of the package or to a folder.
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
        let read = root
            .read(&join(folder, &entry.path))
            .map_err(|error| format!("{} cannot be read: {error}", entry.path))?;
        bytes += read.len() as u64;
        if bytes > MAX_TEMPLATE_BYTES {
            return Err(format!("its files hold over {MAX_TEMPLATE_BYTES} bytes"));
        }
        files.push((entry.path, Cow::Owned(read)));
    }
    Ok(files)
}

/// The files starting a document from a template creates, none of them there yet.
pub struct Plan {
    root: Root,
    files: Vec<Planned>,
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

    /// The new document's main file, relative to the project.
    pub fn main(&self) -> &str {
        &self.main
    }

    /// Creates every file, never over one already there, and gives their paths relative to the
    /// project.
    pub fn create(self) -> Result<Vec<String>, TemplateError> {
        let mut created = Vec::new();
        for planned in self.files {
            if let Err(error) = self
                .root
                .upload(&planned.relative, planned.bytes.as_ref(), false)
            {
                return Err(TemplateError::Write {
                    path: planned.relative,
                    why: error.to_string(),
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
