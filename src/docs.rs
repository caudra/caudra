//! The user docs under `docs/content`. They are embedded here rather than in `caudra-docs`, so editing a
//! page rebuilds this crate alone and not every crate that reads the docs. The Release notes page is built from
//! the embedded release notes, not checked in.

use std::sync::LazyLock;

use caudra_agent::tools::native::skill::BuiltinSkill;
use caudra_docs::{Library, NAME, RELEASE_NOTES_PAGE, SKILL_DESCRIPTION};
use include_dir::{Dir, File, include_dir};

use crate::release_notes;

const NAVIGATION: &str = include_str!("../docs/navigation.json");
static CONTENT: Dir<'static> = include_dir!("$CARGO_MANIFEST_DIR/docs/content");
static RELEASE_NOTES: LazyLock<String> = LazyLock::new(|| release_notes::notes().page());
static LIBRARY: LazyLock<Library> = LazyLock::new(|| {
    let mut files = markdown_files(&CONTENT);
    files.push((RELEASE_NOTES_PAGE, RELEASE_NOTES.as_str()));
    Library::parse(files, NAVIGATION).expect("valid embedded documentation")
});

/// Parsed on first use, so a session that never opens the docs never pays for them.
pub fn library() -> &'static Library {
    &LIBRARY
}

/// The builtin `caudra-docs` skill: loading it returns the index, and `caudra-docs/<page>#<section>` or
/// `caudra-docs?<terms>` load a section or a search.
pub fn skill() -> BuiltinSkill {
    BuiltinSkill {
        name: NAME.to_owned(),
        description: SKILL_DESCRIPTION.to_owned(),
        resolve: Box::new(|_| (library().index(), None)),
        pages: Some(Box::new(|address, _| {
            library().load(address).map_err(|error| error.to_string())
        })),
    }
}

fn markdown_files(dir: &'static Dir<'static>) -> Vec<(&'static str, &'static str)> {
    let mut files: Vec<(&'static str, &'static str)> = dir.files().filter_map(text_file).collect();
    for child in dir.dirs() {
        files.extend(markdown_files(child));
    }
    files
}

fn text_file(file: &'static File<'static>) -> Option<(&'static str, &'static str)> {
    Some((file.path().to_str()?, file.contents_utf8()?))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::library;

    const WEB_HELP_TOPICS: &str = include_str!("../caudra-serve/web/src/docs/topics.json");

    #[test]
    fn embedded_docs_hold_every_page() {
        let slugs: Vec<&str> = library().pages().iter().map(|page| page.slug).collect();
        assert!(
            slugs.contains(&"quick-start")
                && slugs.contains(&"lua-api")
                && slugs.contains(&"release-notes"),
            "{slugs:?}"
        );
        assert!(library().load("/permissions#plan-mode").is_ok());
    }

    #[test]
    fn every_modal_links_to_a_section_that_exists() {
        let broken: Vec<_> = caudra_ui::DocsTopic::addresses()
            .filter_map(|address| library().load(address).err())
            .collect();
        assert!(broken.is_empty(), "{broken:#?}");
    }

    #[test]
    fn every_web_help_link_resolves() {
        let topics: BTreeMap<String, String> = serde_json::from_str(WEB_HELP_TOPICS).unwrap();
        let broken: Vec<_> = topics
            .values()
            .filter_map(|address| library().load(address).err())
            .collect();
        assert!(!topics.is_empty() && broken.is_empty(), "{broken:#?}");
    }
}
