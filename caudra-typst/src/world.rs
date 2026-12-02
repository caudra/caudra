//! The world a compilation sees: the project's files, read only below its root, packages from
//! the package directories, fonts, `sys.inputs`, and a fixed today.

use std::collections::BTreeSet;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use caudra_files::fs::confined::{self, Root};
use typst::diag::{FileError, FileResult, PackageError};
use typst::foundations::{Bytes, Datetime, Dict, Duration, IntoValue};
use typst::syntax::package::PackageSpec;
use typst::syntax::{FileId, RootedPath, Source, VirtualPath, VirtualRoot};
use typst::text::{Font, FontBook};
use typst::utils::LazyHash;
use typst::{Library, LibraryExt, World};
use typst_kit::files::{FileLoader, FileStore};
use typst_kit::fonts::FontStore;

use crate::diagnostics::name;
use crate::packages::{PackageDirs, PackageId, UNIVERSE_NAMESPACE};
use crate::{CompileError, Now, Request, fonts};

/// The largest file a compilation reads, image or data.
pub const MAX_INPUT_FILE_BYTES: u64 = 64 * 1024 * 1024;
const SECONDS_PER_HOUR: f64 = 3600.0;

pub(crate) struct ProjectWorld {
    library: LazyHash<Library>,
    fonts: FontStore,
    files: FileStore<ProjectFiles>,
    main: FileId,
    now: Now,
}

/// Reads the files of the project at `project` and of the packages in `packages`.
struct ProjectFiles {
    project: Root,
    packages: PackageDirs,
    /// The packages imported that no directory holds.
    missing: Mutex<Vec<PackageSpec>>,
    /// The project files opened, each by the path it was opened at once its links resolved.
    opened: Mutex<BTreeSet<PathBuf>>,
}

/// What a compilation read: the project files it asked for by name, those it opened by the path
/// each was opened at, and the packages it missed.
pub(crate) struct Accessed {
    pub(crate) files: Vec<String>,
    pub(crate) opened: Vec<PathBuf>,
    pub(crate) missing: Vec<PackageId>,
}

impl ProjectWorld {
    pub(crate) fn new(request: &Request) -> Result<Self, CompileError> {
        let project = Root::new(&request.root)
            .map_err(|error| CompileError::Root(request.root.clone(), error.to_string()))?;
        let main = VirtualPath::new(&request.main)
            .map_err(|error| CompileError::Main(request.main.clone(), error.to_string()))?;
        let inputs: Dict = request
            .inputs
            .iter()
            .map(|(key, value)| (key.as_str().into(), value.as_str().into_value()))
            .collect();
        Ok(Self {
            library: LazyHash::new(Library::builder().with_inputs(inputs).build()),
            fonts: fonts::store(&project, request.system_fonts),
            main: RootedPath::new(VirtualRoot::Project, main).intern(),
            files: FileStore::new(ProjectFiles {
                project,
                packages: request.packages.clone(),
                missing: Mutex::default(),
                opened: Mutex::default(),
            }),
            now: request.now,
        })
    }

    /// What the compilation read, each list sorted.
    pub(crate) fn read(mut self) -> Accessed {
        let (_, accessed) = self.files.dependencies();
        let files: BTreeSet<String> = accessed
            .filter(|id| matches!(id.root(), VirtualRoot::Project))
            .map(name)
            .collect();
        let loader = self.files.into_loader();
        let mut missing = loader
            .missing
            .into_inner()
            .unwrap_or_else(PoisonError::into_inner);
        missing.sort_by_key(ToString::to_string);
        missing.dedup();
        let opened = loader
            .opened
            .into_inner()
            .unwrap_or_else(PoisonError::into_inner);
        Accessed {
            files: files.into_iter().collect(),
            opened: opened.into_iter().collect(),
            missing: missing.into_iter().map(PackageId).collect(),
        }
    }
}

impl World for ProjectWorld {
    fn library(&self) -> &LazyHash<Library> {
        &self.library
    }

    fn book(&self) -> &LazyHash<FontBook> {
        self.fonts.book()
    }

    fn main(&self) -> FileId {
        self.main
    }

    fn source(&self, id: FileId) -> FileResult<Source> {
        self.files.source(id)
    }

    fn file(&self, id: FileId) -> FileResult<Bytes> {
        self.files.file(id)
    }

    fn font(&self, index: usize) -> Option<Font> {
        self.fonts.font(index)
    }

    /// The date at the request's moment, in the local time zone or `offset` hours from UTC.
    fn today(&self, offset: Option<Duration>) -> Option<Datetime> {
        let seconds = match offset {
            None => self.now.local_offset_seconds,
            Some(offset) => {
                let seconds = (offset.hours() * SECONDS_PER_HOUR).trunc();
                if !seconds.is_finite()
                    || seconds < f64::from(i32::MIN)
                    || seconds > f64::from(i32::MAX)
                {
                    return None;
                }
                seconds as i32
            }
        };
        let date = self.now.at_offset(seconds)?.date();
        Datetime::from_ymd(
            date.year().into(),
            date.month().try_into().ok()?,
            date.day().try_into().ok()?,
        )
    }
}

impl FileLoader for ProjectFiles {
    fn load(&self, id: FileId) -> FileResult<Bytes> {
        match id.root() {
            VirtualRoot::Project => {
                let (path, bytes) = read(&self.project, id.vpath())?;
                self.opened
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .insert(path);
                Ok(bytes)
            }
            VirtualRoot::Package(spec) => {
                let Some(directory) = self.packages.find(spec).map_err(FileError::Package)? else {
                    if spec.namespace == UNIVERSE_NAMESPACE {
                        self.missing
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .push(spec.clone());
                    }
                    return Err(FileError::Package(PackageError::NotFound(spec.clone())));
                };
                let root =
                    Root::new(&directory).map_err(|error| refused(error, spec.name.as_str()))?;
                read(&root, id.vpath()).map(|(_, bytes)| bytes)
            }
        }
    }
}

/// The file at `path` below `root`, with the path it was opened at once its links resolved,
/// refused when it leads out of `root` or is past [`MAX_INPUT_FILE_BYTES`].
fn read(root: &Root, path: &VirtualPath) -> FileResult<(PathBuf, Bytes)> {
    let relative = path.get_without_slash();
    if relative.is_empty() {
        return Err(FileError::AccessDenied);
    }
    let resolved = root
        .resolve(relative)
        .map_err(|error| refused(error, relative))?;
    let file = confined::open_no_follow(&resolved).map_err(|error| refused(error, relative))?;
    if file
        .metadata()
        .map_err(|error| io(error, relative))?
        .is_dir()
    {
        return Err(FileError::IsDirectory);
    }
    let mut bytes = Vec::new();
    file.take(MAX_INPUT_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| io(error, relative))?;
    if bytes.len() as u64 > MAX_INPUT_FILE_BYTES {
        return Err(FileError::Other(Some(
            format!("the file is over the {MAX_INPUT_FILE_BYTES}-byte limit").into(),
        )));
    }
    Ok((resolved, Bytes::new(bytes)))
}

fn refused(error: confined::Error, relative: &str) -> FileError {
    match error {
        confined::Error::Io(error) => io(error, relative),
        confined::Error::Path | confined::Error::Escape => FileError::AccessDenied,
        confined::Error::Dangling => FileError::NotFound(relative.into()),
        error => FileError::Other(Some(error.to_string().into())),
    }
}

fn io(error: io::Error, relative: &str) -> FileError {
    match error.kind() {
        io::ErrorKind::IsADirectory => FileError::IsDirectory,
        _ => FileError::from_io(error, Path::new(relative)),
    }
}
