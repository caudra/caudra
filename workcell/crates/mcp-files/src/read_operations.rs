mod glob;
pub(crate) mod grep;
mod listing_metadata;
mod traversal;

use std::path::Path;

use tokio::fs;
use tokio_util::sync::CancellationToken;

use crate::{
    FilesystemError,
    operations::FilesystemCore,
    text::{
        check_cancelled, decode_text, exceeds_maximum, read_bounded, reject_binary,
        split_text_lines, truncate_line,
    },
    types::{
        DirectoryEntryDetail, FileEntryKind, FileReadOutput, FileResource, FileResourceAccess,
    },
};

use self::listing_metadata::file_listing_metadata;

impl FilesystemCore {
    pub(crate) async fn file_read_prepared(
        &self,
        resource: FileResource,
        relative_path: String,
        offset: usize,
        limit: usize,
        token: &CancellationToken,
    ) -> Result<FileReadOutput, FilesystemError> {
        check_cancelled(token)?;
        let FileResource {
            path: file_path,
            requested_path,
            access,
            ..
        } = resource;
        if access == FileResourceAccess::Traverse {
            return self.read_directory(&file_path, relative_path, token).await;
        }
        let metadata = match fs::metadata(&file_path).await {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Err(FilesystemError::not_found(format!(
                    "File not found: {}",
                    requested_path
                )));
            }
            Err(error) => {
                return Err(FilesystemError::io_path(
                    "Cannot inspect",
                    &file_path,
                    error,
                ));
            }
        };
        if !metadata.is_file() {
            return Err(FilesystemError::invalid(format!(
                "Path is not a regular file: {}",
                requested_path
            )));
        }
        let document = self.document(&file_path);
        let bytes = read_bounded(&file_path, self.read_maximum(document.as_ref()), token).await?;
        let (text, read_only_notice) = match document.filter(|(_, file)| file.holds(&bytes)) {
            Some(document) => {
                let converted = self.convert(document, bytes, &file_path, token).await?;
                (converted.text, Some(converted.notice))
            }
            None => {
                if bytes.len() > self.limits.max_file_bytes {
                    return Err(exceeds_maximum(&file_path, self.limits.max_file_bytes));
                }
                reject_binary(&file_path, &bytes)?;
                (decode_text(&bytes), None)
            }
        };
        let lines = split_text_lines(&text);
        let mut selected = Vec::new();
        let mut numbered = Vec::new();
        let mut output_bytes = 0usize;
        let mut truncated = false;
        for (index, source) in lines.iter().enumerate().skip(offset - 1).take(limit) {
            check_cancelled(token)?;
            let line = truncate_line(source, self.limits.max_line_length);
            let numbered_line = format!("{}: {line}", index + 1);
            let size = numbered_line.len() + usize::from(!numbered.is_empty());
            if output_bytes + size > self.limits.max_read_bytes {
                truncated = true;
                break;
            }
            selected.push(line);
            numbered.push(numbered_line);
            output_bytes += size;
        }
        if offset - 1 + selected.len() < lines.len() {
            truncated = true;
        }
        Ok(FileReadOutput::File {
            path: path_string(&file_path),
            relative_path,
            text: selected.join("\n"),
            numbered_text: numbered.join("\n"),
            line_start: offset,
            line_end: offset + selected.len() - 1,
            total_lines: lines.len(),
            truncated,
            limit_clamped_to: None,
            read_only_notice,
        })
    }

    async fn read_directory(
        &self,
        path: &Path,
        relative_path: String,
        token: &CancellationToken,
    ) -> Result<FileReadOutput, FilesystemError> {
        let mut reader = fs::read_dir(path)
            .await
            .map_err(|error| FilesystemError::io_path("Cannot read directory", path, error))?;
        let mut raw_entries = Vec::new();
        let mut scan_truncated = false;
        loop {
            check_cancelled(token)?;
            let Some(entry) = reader
                .next_entry()
                .await
                .map_err(|error| FilesystemError::io_path("Cannot read directory", path, error))?
            else {
                break;
            };
            if raw_entries.len() == self.limits.max_traversal_entries {
                scan_truncated = true;
                break;
            }
            raw_entries.push(entry);
        }
        raw_entries.sort_by_key(|entry| entry.file_name());
        let mut entries = Vec::new();
        let mut entry_details = Vec::new();
        let mut truncated = scan_truncated;
        for entry in raw_entries {
            check_cancelled(token)?;
            if entries.len() == self.limits.max_search_results {
                truncated = true;
                break;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            let Ok(authorized) = self.policy.resolve(&path_string(&entry.path())).await else {
                continue;
            };
            // A broken symlink remains visible as a file-like directory entry
            // with no metadata, matching Node's Dirent + failed stat behavior.
            let metadata = fs::metadata(&authorized).await.ok();
            let directory = metadata.as_ref().is_some_and(std::fs::Metadata::is_dir);
            let relative_path = format!("{name}{}", if directory { "/" } else { "" });
            let listing = if directory {
                Default::default()
            } else {
                file_listing_metadata(self, &authorized, token).await?
            };
            entries.push(relative_path.clone());
            entry_details.push(DirectoryEntryDetail {
                relative_path,
                kind: if directory {
                    FileEntryKind::Directory
                } else {
                    FileEntryKind::File
                },
                size_bytes: listing.size_bytes,
                line_count: listing.line_count,
            });
        }
        Ok(FileReadOutput::Directory {
            path: path_string(path),
            relative_path,
            entries,
            entry_details,
            truncated,
        })
    }
}

fn path_string(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn relative_to(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .components()
        .map(|component| component.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

#[cfg(test)]
mod tests {
    use crate::{FileReadInput, FileToolGroup};
    use std::fs;
    use tokio_util::sync::CancellationToken;

    const READ_START: usize = 1;
    const CONTENT: &str = "not authorized by a directory listing";

    #[tokio::test]
    async fn prepared_reads_never_switch_kind_after_resource_revalidation() {
        for directory in [true, false] {
            let root = tempfile::tempdir().unwrap();
            let path = root.path().join("target");
            if directory {
                fs::create_dir(&path).unwrap();
            } else {
                fs::write(&path, CONTENT).unwrap();
            }
            let files = FileToolGroup::new(root.path(), false, None).await.unwrap();
            let token = CancellationToken::new();
            let prepared = files
                .prepare_read(
                    FileReadInput {
                        file_path: "target".into(),
                        offset: None,
                        limit: None,
                    },
                    &token,
                )
                .await
                .unwrap();
            let resource = prepared.resource().clone();
            files.core.revalidate_resource(&resource).await.unwrap();
            if directory {
                fs::remove_dir(&path).unwrap();
                fs::write(&path, CONTENT).unwrap();
            } else {
                fs::remove_file(&path).unwrap();
                fs::create_dir(&path).unwrap();
            }
            let result = files
                .core
                .file_read_prepared(
                    resource,
                    prepared.relative_path().into(),
                    READ_START,
                    files.limits().max_read_lines,
                    &token,
                )
                .await;
            assert!(result.is_err(), "prepared kind changed: {result:?}");
        }
    }
}
