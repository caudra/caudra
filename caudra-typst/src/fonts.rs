//! The fonts a compilation sees: the project's `fonts/` folder first, then the system's when
//! asked, then Typst's default fonts, which this crate embeds compressed and unpacks on first
//! use.

use std::io::Read;
use std::sync::{Arc, LazyLock};

use caudra_files::fs::confined::{Root, WalkedKind};
use tracing::debug;
use typst::foundations::Bytes;
use typst::text::Font;
use typst_kit::fonts::{self, FontStore};

/// Typst's default fonts as `build.rs` packed them.
static PACKED: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/fonts.zst"));
static EMBEDDED: LazyLock<Vec<Font>> = LazyLock::new(unpack);
/// The project folder whose fonts a compilation sees, as the Typst web app's projects keep them.
const PROJECT_FONTS: &str = "fonts";
const FONT_EXTENSIONS: &[&str] = &["ttf", "otf", "ttc", "otc"];
/// The largest font file a project's folder may hold that a compilation reads.
const MAX_FONT_BYTES: u64 = 64 * 1024 * 1024;
const LENGTH_BYTES: usize = size_of::<u32>();

/// A part of the unpacked fonts: one font file.
struct Slice {
    unpacked: Arc<Vec<u8>>,
    start: usize,
    end: usize,
}

impl AsRef<[u8]> for Slice {
    fn as_ref(&self) -> &[u8] {
        &self.unpacked[self.start..self.end]
    }
}

/// Every font a compilation of the project at `root` sees.
pub(crate) fn store(root: &Root, system: bool) -> FontStore {
    let mut store = FontStore::new();
    store.extend(project(root).into_iter().map(with_info));
    if system {
        store.extend(fonts::system());
    }
    store.extend(EMBEDDED.iter().cloned().map(with_info));
    store
}

/// The file of the first embedded font of `family`, for tests of other crates. Debug builds
/// only.
#[cfg(debug_assertions)]
pub fn embedded_font_file(family: &str) -> Option<Vec<u8>> {
    EMBEDDED
        .iter()
        .find(|font| font.info().family == family)
        .map(|font| font.data().as_slice().to_vec())
}

fn with_info(font: Font) -> (Font, typst::text::FontInfo) {
    let info = font.info().clone();
    (font, info)
}

/// The fonts in the project's `fonts/` folder, read through `root` so none comes from outside it.
fn project(root: &Root) -> Vec<Font> {
    let Ok(walked) = root.walk(PROJECT_FONTS, true) else {
        return Vec::new();
    };
    walked
        .filter_map(Result::ok)
        .filter(|entry| entry.kind == WalkedKind::File && font_file(&entry.path))
        .filter_map(|entry| {
            let relative = format!("{PROJECT_FONTS}/{}", entry.path);
            let mut bytes = Vec::new();
            let read = root
                .open(&relative)
                .map_err(|error| error.to_string())
                .and_then(|file| {
                    file.take(MAX_FONT_BYTES + 1)
                        .read_to_end(&mut bytes)
                        .map_err(|error| error.to_string())
                });
            match read {
                Ok(_) if bytes.len() as u64 <= MAX_FONT_BYTES => Some(bytes),
                Ok(_) => {
                    debug!(font = relative, "a project font is over its limit");
                    None
                }
                Err(error) => {
                    debug!(font = relative, %error, "a project font is unreadable");
                    None
                }
            }
        })
        .flat_map(|bytes| Font::iter(Bytes::new(bytes)))
        .collect()
}

fn font_file(path: &str) -> bool {
    path.rsplit_once('.').is_some_and(|(_, extension)| {
        FONT_EXTENSIONS
            .iter()
            .any(|font| font.eq_ignore_ascii_case(extension))
    })
}

/// The embedded fonts. `build.rs` writes them, so a frame that does not read back is a build
/// fault, and leaves the fonts out rather than failing every compilation.
fn unpack() -> Vec<Font> {
    let unpacked = match zstd::decode_all(PACKED) {
        Ok(unpacked) => Arc::new(unpacked),
        Err(error) => {
            debug!(%error, "the embedded fonts did not unpack");
            return Vec::new();
        }
    };
    let Some(slices) = slices(&unpacked) else {
        debug!("the embedded fonts are framed wrongly");
        return Vec::new();
    };
    slices
        .into_iter()
        .flat_map(|(start, end)| {
            Font::iter(Bytes::new(Slice {
                unpacked: Arc::clone(&unpacked),
                start,
                end,
            }))
        })
        .collect()
}

/// Where each font of the frame `unpacked` starts and ends.
fn slices(unpacked: &[u8]) -> Option<Vec<(usize, usize)>> {
    let number = |at: usize| -> Option<usize> {
        let bytes = unpacked.get(at..at + LENGTH_BYTES)?;
        Some(u32::from_le_bytes(bytes.try_into().ok()?) as usize)
    };
    let count = number(0)?;
    let mut start = LENGTH_BYTES * (count + 1);
    let mut slices = Vec::with_capacity(count);
    for index in 1..=count {
        let end = start.checked_add(number(index * LENGTH_BYTES)?)?;
        slices.push((start, end));
        start = end;
    }
    (start == unpacked.len()).then_some(slices)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use tempfile::TempDir;

    use super::*;

    const FONT_FILE: &str = "fonts/nested/mono.ttf";
    const NOT_A_FONT_FILE: &str = "fonts/readme.txt";

    const FAMILIES: &[&str] = &[
        "Libertinus Serif",
        "New Computer Modern",
        "New Computer Modern Math",
        "DejaVu Sans Mono",
    ];

    #[test]
    fn every_default_font_family_unpacks() {
        for family in FAMILIES {
            assert!(
                EMBEDDED.iter().any(|font| font.info().family == *family),
                "{family}"
            );
        }
    }

    #[test]
    fn the_project_fonts_folder_is_searched_to_any_depth() {
        let directory = TempDir::new().unwrap();
        let mono = EMBEDDED
            .iter()
            .find(|font| font.info().family == FAMILIES[3])
            .unwrap();
        for (path, bytes) in [
            (FONT_FILE, mono.data().as_slice()),
            (NOT_A_FONT_FILE, mono.data().as_slice()),
        ] {
            let path = directory.path().join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, bytes).unwrap();
        }
        let found = project(&Root::new(directory.path()).unwrap());
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].info().family, FAMILIES[3]);
    }
}
