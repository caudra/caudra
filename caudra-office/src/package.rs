//! The archive of a DOCX, PPTX or XLSX document, held to the limits: its entries, their names, and
//! what they unpack to, as they declare it and as they read.

use std::borrow::Cow;
use std::io::{Cursor, Read, Write};

use zip::result::ZipError;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

use crate::{MAX_ENTRIES, MAX_PART_BYTES, MAX_UNPACKED_BYTES, OfficeError};

const DUPLICATE_NAMES: &str = "the archive holds two entries of one name";
const BACKSLASH: char = '\\';

pub(crate) struct Package<'a> {
    archive: ZipArchive<Cursor<&'a [u8]>>,
    /// The bytes the entries read so far unpacked to.
    unpacked: u64,
}

impl<'a> Package<'a> {
    /// Opens the archive `bytes`, refused past [`MAX_ENTRIES`], with two entries of one name, as
    /// office_oxide refuses it, with an entry whose name leaves the archive, or with entries that
    /// declare more than [`MAX_PART_BYTES`] each or [`MAX_UNPACKED_BYTES`] together.
    pub(crate) fn open(bytes: &'a [u8]) -> Result<Self, OfficeError> {
        let mut archive = ZipArchive::new(Cursor::new(bytes)).map_err(malformed)?;
        if archive.has_duplicate_names() {
            return Err(OfficeError::Malformed(DUPLICATE_NAMES.to_owned()));
        }
        if archive.len() > MAX_ENTRIES {
            return Err(OfficeError::TooManyEntries {
                entries: archive.len(),
                limit: MAX_ENTRIES,
            });
        }
        let mut declared = 0u64;
        for index in 0..archive.len() {
            let entry = archive.by_index_raw(index).map_err(malformed)?;
            let name = entry.name().map_err(malformed)?;
            if entry.enclosed_name().is_none() {
                return Err(OfficeError::Malformed(format!(
                    "the entry {name:?} names a place outside the archive"
                )));
            }
            if entry.size() > MAX_PART_BYTES {
                return Err(part_too_large(&name));
            }
            declared = declared.saturating_add(entry.size());
            if declared > MAX_UNPACKED_BYTES {
                return Err(OfficeError::UnpackedTooLarge {
                    limit: MAX_UNPACKED_BYTES,
                });
            }
        }
        Ok(Self {
            archive,
            unpacked: 0,
        })
    }

    /// The entry that holds the part `name`, a path without a leading slash: the entry of that
    /// name, or else the first whose name matches it in any ASCII case with `\` read as `/`, as
    /// office_oxide finds a part.
    pub(crate) fn entry(&self, name: &str) -> Option<String> {
        if self.archive.index_for_name(name).is_some() {
            return Some(name.to_owned());
        }
        let wanted = loose(name);
        self.archive
            .file_names()
            .flatten()
            .find(|candidate| loose(candidate) == wanted)
            .map(Cow::into_owned)
    }

    /// What the entry `name` unpacks to, or none when the archive has no such entry, refused once
    /// it reads past [`MAX_PART_BYTES`] or the entries read so far past [`MAX_UNPACKED_BYTES`],
    /// whatever they declared.
    pub(crate) fn read(&mut self, name: &str) -> Result<Option<Vec<u8>>, OfficeError> {
        let entry = match self.archive.by_name(name) {
            Ok(entry) => entry,
            Err(ZipError::FileNotFound) => return Ok(None),
            Err(error) => return Err(malformed(error)),
        };
        let limit = MAX_PART_BYTES.min(MAX_UNPACKED_BYTES - self.unpacked);
        let mut bytes = Vec::new();
        entry
            .take(limit + 1)
            .read_to_end(&mut bytes)
            .map_err(malformed)?;
        if bytes.len() as u64 > MAX_PART_BYTES {
            return Err(part_too_large(name));
        }
        self.unpacked += bytes.len() as u64;
        if self.unpacked > MAX_UNPACKED_BYTES {
            return Err(OfficeError::UnpackedTooLarge {
                limit: MAX_UNPACKED_BYTES,
            });
        }
        Ok(Some(bytes))
    }

    /// The archive with each entry `replaced` names holding what it gives instead, stored as it
    /// is, and every other entry as it was.
    pub(crate) fn replaced(mut self, replaced: &[(&str, &[u8])]) -> Result<Vec<u8>, OfficeError> {
        let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
        let stored = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
        for index in 0..self.archive.len() {
            let entry = self.archive.by_index_raw(index).map_err(malformed)?;
            let name = entry.name().map_err(malformed)?.into_owned();
            match replaced.iter().find(|(part, _)| *part == name) {
                Some((_, bytes)) => {
                    writer.start_file(name, stored).map_err(malformed)?;
                    writer.write_all(bytes).map_err(malformed)?;
                }
                None => writer.raw_copy_file(entry).map_err(malformed)?,
            }
        }
        Ok(writer.finish().map_err(malformed)?.into_inner())
    }
}

/// `name` as [`Package::entry`] matches it loosely.
fn loose(name: &str) -> String {
    name.replace(BACKSLASH, "/").to_ascii_lowercase()
}

fn part_too_large(part: &str) -> OfficeError {
    OfficeError::PartTooLarge {
        part: part.to_owned(),
        limit: MAX_PART_BYTES,
    }
}

fn malformed(error: impl ToString) -> OfficeError {
    OfficeError::Malformed(error.to_string())
}
