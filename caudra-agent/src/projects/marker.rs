//! `.caudra/project.toml`: a checkout naming the project it belongs to, so
//! every clone of it joins that project.

use std::io::ErrorKind;
use std::path::Path;
use std::str;

use caudra_files::fs::confined::{self, Root};
use caudra_storage::project_identity::ProjectId;
use serde::Deserialize;
use tracing::warn;

use super::ProjectsError;

pub const MARKER_PATH: &str = ".caudra/project.toml";
const ID_KEY: &str = "id";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Marker {
    id: ProjectId,
}

/// The project the marker in `root` names, or `None` without a usable one.
pub(super) fn read(root: &Path) -> Option<ProjectId> {
    let found = Root::new(root)
        .and_then(|folder| existing(&folder))
        .map_err(ProjectsError::from)
        .and_then(|bytes| bytes.as_deref().map(parse).transpose());
    found.unwrap_or_else(|error| {
        warn!(root = %root.display(), %error, "ignoring the project marker");
        None
    })
}

/// Names `project` in `root`'s marker, atomically. A marker naming another
/// project, or one that cannot be read, is replaced only with `force`.
pub fn write_marker(root: &Path, project: ProjectId, force: bool) -> Result<(), ProjectsError> {
    let folder = Root::new(root)?;
    let contents = format!("{ID_KEY} = \"{project}\"\n");
    let Some(bytes) = existing(&folder)? else {
        folder.create_parents(MARKER_PATH)?;
        folder.create_file(MARKER_PATH, &contents)?;
        return Ok(());
    };
    match parse(&bytes) {
        Ok(found) if found == project => return Ok(()),
        Ok(found) if !force => return Err(ProjectsError::MarkerTaken(found)),
        Err(error) if !force => return Err(error),
        _ => {}
    }
    folder.replace_bytes(MARKER_PATH, contents.as_bytes(), &bytes)?;
    Ok(())
}

fn existing(folder: &Root) -> Result<Option<Vec<u8>>, confined::Error> {
    match folder.read(MARKER_PATH) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(confined::Error::Io(error)) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn parse(bytes: &[u8]) -> Result<ProjectId, ProjectsError> {
    let text = str::from_utf8(bytes).map_err(|_| ProjectsError::MarkerEncoding)?;
    Ok(toml::from_str::<Marker>(text)?.id)
}
