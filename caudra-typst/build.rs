//! Packs Typst's default fonts into one zstd frame in `OUT_DIR`, which the crate embeds and
//! unpacks on first use: a fraction of the bytes the raw fonts would add to the binary.
//!
//! The frame holds the font count as a little-endian `u32`, each font's length as one, then the
//! fonts back to back.
//!
//! `include_dir!` embeds the templates it finds when it expands, so a change below `templates/`
//! reruns this script, which rebuilds the crate.

use std::env;
use std::fs;
use std::io;
use std::path::PathBuf;

const BLOB: &str = "fonts.zst";
const TEMPLATES: &str = "templates";
/// zstd's strongest level without its long-window mode, which the decoder would need told about.
const LEVEL: i32 = 19;

fn main() -> io::Result<()> {
    println!("cargo::rerun-if-changed=build.rs");
    println!("cargo::rerun-if-changed={TEMPLATES}");
    let fonts: Vec<&[u8]> = typst_assets::fonts().collect();
    let mut framed = Vec::with_capacity(fonts.iter().map(|font| font.len()).sum());
    framed.extend_from_slice(&length(fonts.len())?);
    for font in &fonts {
        framed.extend_from_slice(&length(font.len())?);
    }
    for font in &fonts {
        framed.extend_from_slice(font);
    }
    let compressed = zstd::encode_all(framed.as_slice(), LEVEL)?;
    let out = PathBuf::from(env::var_os("OUT_DIR").ok_or(io::ErrorKind::NotFound)?);
    fs::write(out.join(BLOB), compressed)
}

fn length(count: usize) -> io::Result<[u8; 4]> {
    Ok(u32::try_from(count)
        .map_err(io::Error::other)?
        .to_le_bytes())
}
