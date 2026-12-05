//! The digest that ties a built web UI to the sources it was built from.
//! `build.rs` includes this file, and `scripts/web-ui-stamp.py` computes the
//! same digest for the builds that run bun outside Cargo.

use std::fmt::Write;
use std::fs;
use std::io;
use std::path::Path;

use sha2::{Digest, Sha256};

/// Every file and directory under `web` that a built web UI's contents depend on.
pub const FRONTEND_INPUTS: [&str; 14] = [
    "src",
    "client",
    "public",
    "fonts",
    "index.html",
    "drawing-print.html",
    "package.json",
    "bun.lock",
    "bunfig.toml",
    "patches",
    "vite.config.ts",
    "scripts",
    "tsconfig.json",
    "components.json",
];
/// The file in a built web UI that holds the digest of its sources.
pub const STAMP_FILE: &str = "caudra-web-ui.sha256";

/// SHA-256 of a `sha256sum` listing of every input file, one
/// `<hex digest>  <path>` line each, sorted by its `/`-separated path under
/// `web`, then a `version  <version>` line for the Caudra version the bundle
/// is built for.
pub fn sources_digest(web: &Path, version: &str) -> io::Result<String> {
    let mut files = Vec::new();
    for input in FRONTEND_INPUTS {
        collect(web, input, &mut files)?;
    }
    files.sort();
    let mut listing = Sha256::new();
    for path in files {
        let contents = fs::read(web.join(&path))?;
        listing.update(format!("{}  {path}\n", hex(&Sha256::digest(contents))));
    }
    listing.update(format!("version  {version}\n"));
    Ok(hex(&listing.finalize()))
}

fn hex(bytes: &[u8]) -> String {
    bytes
        .iter()
        .fold(String::with_capacity(bytes.len() * 2), |mut text, byte| {
            write!(text, "{byte:02x}").expect("writing to a String");
            text
        })
}

fn collect(web: &Path, relative: &str, files: &mut Vec<String>) -> io::Result<()> {
    let path = web.join(relative);
    if !path.is_dir() {
        files.push(relative.to_owned());
        return Ok(());
    }
    for entry in fs::read_dir(path)? {
        let name = entry?.file_name();
        collect(
            web,
            &format!("{relative}/{}", name.to_string_lossy()),
            files,
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;

    /// `scripts/test-web-ui-stamp.py` pins the same digest for the same tree.
    const FIXTURE_DIGEST: &str = "83f77e30d8fda0cc2b15e28ebcc7d25fe85f00a4475c87af58cc7422e247285a";
    const FIXTURE_SOURCES: &str = "src";
    const FIXTURE_VERSION: &str = "0.0.0-fixture";
    const NEXT_VERSION: &str = "0.0.1-fixture";

    fn fixture() -> TempDir {
        let web = TempDir::new().unwrap();
        for input in FRONTEND_INPUTS
            .into_iter()
            .filter(|input| *input != FIXTURE_SOURCES)
        {
            fs::write(web.path().join(input), input).unwrap();
        }
        let sources = web.path().join(FIXTURE_SOURCES);
        fs::create_dir_all(sources.join("chat")).unwrap();
        fs::write(sources.join("main.tsx"), "main\n").unwrap();
        fs::write(sources.join("chat/view.tsx"), "view\n").unwrap();
        web
    }

    #[test]
    fn digest_matches_the_stamp_script() {
        assert_eq!(
            sources_digest(fixture().path(), FIXTURE_VERSION).unwrap(),
            FIXTURE_DIGEST
        );
    }

    #[test_case("src/chat/view.tsx" ; "a_source")]
    #[test_case("scripts" ; "a_build_script_vite_config_imports")]
    fn a_change_changes_the_digest(changed: &str) {
        let web = fixture();
        let before = sources_digest(web.path(), FIXTURE_VERSION).unwrap();

        fs::write(web.path().join(changed), "changed\n").unwrap();

        assert_ne!(sources_digest(web.path(), FIXTURE_VERSION).unwrap(), before);
    }

    #[test]
    fn a_version_change_changes_the_digest() {
        let web = fixture();

        assert_ne!(
            sources_digest(web.path(), NEXT_VERSION).unwrap(),
            sources_digest(web.path(), FIXTURE_VERSION).unwrap()
        );
    }
}
