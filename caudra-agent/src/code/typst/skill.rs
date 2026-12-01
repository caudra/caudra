//! The `typst` builtin skill: how to write Typst documents for the release `caudra-typst`
//! compiles, with template pages the `skill` tool loads as `typst/<page>`.

use caudra_typst::{SKILL, SKILL_PAGES};

use crate::tools::native::skill::{BuiltinSkill, parse_frontmatter};

const NAME_FIELD: &str = "name";
const DESCRIPTION_FIELD: &str = "description";
const FALLBACK_NAME: &str = "typst";
const PAGE_PREFIX: char = '/';
/// The fence of a block that imports a Typst Universe package. It compiles only once the package
/// is downloaded, so the offline tests skip it and the live download tests compile it.
#[cfg(test)]
pub(crate) const PACKAGE_FENCE: &str = "```typst-package";
#[cfg(test)]
const CLOSING_FENCE: &str = "```";

/// The frontmatter names the skill, so `SKILL.md` is the single source for how it is listed.
pub fn typst_skill() -> BuiltinSkill {
    let (frontmatter, body) = parse_frontmatter(SKILL);
    let name = frontmatter
        .get(NAME_FIELD)
        .cloned()
        .unwrap_or_else(|| FALLBACK_NAME.to_owned());
    let addresses = SKILL_PAGES
        .iter()
        .map(|(page, _)| format!("`{name}{PAGE_PREFIX}{page}`"))
        .collect::<Vec<_>>()
        .join(", ");
    let skill_name = name.clone();
    BuiltinSkill {
        description: frontmatter
            .get(DESCRIPTION_FIELD)
            .cloned()
            .unwrap_or_default(),
        resolve: Box::new(move |_| (body.clone(), None)),
        pages: Some(Box::new(move |address, _| {
            address
                .strip_prefix(PAGE_PREFIX)
                .and_then(|wanted| SKILL_PAGES.iter().find(|(page, _)| *page == wanted))
                .map(|(_, text)| (*text).to_owned())
                .ok_or_else(|| {
                    format!("`{skill_name}{address}` is not a page of this skill. Its pages are {addresses}.")
                })
        })),
        name,
    }
}

/// The fenced blocks of `text` that open with one of `fences`, each a document on its own.
#[cfg(test)]
pub(crate) fn fenced_blocks(text: &str, fences: &[&str]) -> Vec<String> {
    let mut blocks = Vec::new();
    let mut open: Option<Vec<&str>> = None;
    for line in text.lines() {
        match open.as_mut() {
            Some(lines) if line.trim_end() == CLOSING_FENCE => {
                blocks.push(lines.join("\n"));
                open = None;
            }
            Some(lines) => lines.push(line),
            None if fences.contains(&line.trim_end()) => open = Some(Vec::new()),
            None => {}
        }
    }
    blocks
}

/// The skill's one block that imports a Universe package, which the live download tests compile.
#[cfg(test)]
pub(crate) fn package_block() -> String {
    let blocks = fenced_blocks(SKILL, &[PACKAGE_FENCE]);
    let [block] = blocks.as_slice() else {
        panic!(
            "SKILL.md holds {} {PACKAGE_FENCE} blocks, not 1",
            blocks.len()
        );
    };
    block.clone()
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::{fs, iter};

    use caudra_typst::templates::Catalog;
    use caudra_typst::{Now, OutputOptions, PackageDirs, Request, compile};
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;
    use crate::code::tool_module::TYPST_DOC;
    use crate::tools::native::skill::SkillServe;

    const SKILL_FILE: &str = "SKILL.md";
    const HELP_PAGE: &str = "help(\"typst\")";
    const MAIN: &str = "main.typ";
    /// The fences of the blocks every offline test compiles. [`PACKAGE_FENCE`] is left out.
    const TYPST_FENCES: [&str; 2] = ["```typ", "```typst-fragment"];
    const CETZ_IMPORT: &str = "#import \"@preview/cetz:0.5.3\": canvas, draw";
    const HEADING: &str = "# Typst";
    const ADDRESS_START: &str = "`typst/";
    const NO_BLOCKS: &str = "holds no Typst block to compile";
    const NOT_A_PAGE: &str = "/not-a-page";
    const REPORT_ADDRESS: &str = "`typst/report`";
    const NEW_YEAR_2026: i64 = 1_767_225_600;

    fn page(name: &str) -> &'static str {
        SKILL_PAGES
            .iter()
            .find(|(page, _)| *page == name)
            .map(|(_, text)| *text)
            .unwrap()
    }

    fn typst_blocks(text: &str) -> Vec<String> {
        fenced_blocks(text, &TYPST_FENCES)
    }

    /// Every failure as `<file> block <index>: <diagnostics>`, compiled with the embedded fonts
    /// only, so a block that needs a system font fails here as it would on another machine.
    fn failures(file: &str, blocks: &[String]) -> Vec<String> {
        let project = TempDir::new().unwrap();
        let root = project.path().join("project");
        fs::create_dir(&root).unwrap();
        blocks
            .iter()
            .enumerate()
            .filter_map(|(index, block)| {
                fs::write(root.join(MAIN), block).unwrap();
                let request = Request {
                    root: root.clone(),
                    main: MAIN.to_owned(),
                    inputs: BTreeMap::new(),
                    now: Now {
                        unix_seconds: NEW_YEAR_2026,
                        local_offset_seconds: 0,
                    },
                    output: OutputOptions::default(),
                    packages: PackageDirs {
                        cache: project.path().join("cache"),
                        data: None,
                    },
                    system_fonts: false,
                };
                match compile(&request) {
                    Ok(compiled) if compiled.diagnostics.is_empty() => None,
                    Ok(compiled) => {
                        Some(format!("{file} block {index}: {:#?}", compiled.diagnostics))
                    }
                    Err(refused) => Some(format!("{file} block {index}: {refused}")),
                }
            })
            .collect()
    }

    fn help_texts() -> impl Iterator<Item = &'static str> {
        iter::once(TYPST_DOC.page).chain(TYPST_DOC.members.iter().map(|member| member.page))
    }

    #[test_case(SKILL_FILE, SKILL ; "skill")]
    #[test_case("pages/math.md", page("math") ; "math")]
    fn every_typst_block_compiles_without_diagnostics(file: &str, text: &str) {
        let blocks = typst_blocks(text);
        assert!(!blocks.is_empty(), "{file} {NO_BLOCKS}");
        let failed = failures(file, &blocks);
        assert!(failed.is_empty(), "{}", failed.join("\n"));
    }

    /// Each page teaches the builtin template of its name and starts it with `typst.new`, and
    /// every builtin template has its page. The templates' own test compiles them.
    #[test]
    fn every_page_starts_the_builtin_template_of_its_name() {
        let builtin: Vec<String> = Catalog::from_dirs(None, None)
            .summaries()
            .into_iter()
            .map(|summary| summary.name)
            .collect();
        let mut pages: Vec<String> = SKILL_PAGES
            .iter()
            .map(|(page, _)| (*page).to_owned())
            .collect();
        pages.sort();
        assert_eq!(pages, builtin);
        for (page, text) in SKILL_PAGES {
            let started = format!("{{ template: \"{page}\" }}");
            assert!(
                text.contains(&started),
                "pages/{page}.md never shows {started}"
            );
        }
    }

    #[test]
    fn every_typst_block_in_the_help_page_compiles_without_diagnostics() {
        let blocks: Vec<String> = help_texts().flat_map(typst_blocks).collect();
        assert!(!blocks.is_empty(), "{HELP_PAGE} {NO_BLOCKS}");
        let failed = failures(HELP_PAGE, &blocks);
        assert!(failed.is_empty(), "{}", failed.join("\n"));
    }

    #[test]
    fn the_package_block_imports_the_pinned_cetz() {
        assert!(
            package_block().starts_with(CETZ_IMPORT),
            "{}",
            package_block()
        );
    }

    #[test]
    fn the_help_page_names_the_skill() {
        let skill = typst_skill();
        let named = format!("`{}` skill", skill.name);
        assert!(
            TYPST_DOC.page.contains(&named),
            "{HELP_PAGE} must name {named}"
        );
    }

    #[test]
    fn the_skill_is_named_and_described_by_its_frontmatter() {
        let skill = typst_skill();
        assert_eq!(skill.name, FALLBACK_NAME);
        assert!(!skill.description.is_empty());
        let (body, reference) = (skill.resolve)(&SkillServe::unrestricted());
        assert!(reference.is_none());
        assert!(body.starts_with(HEADING), "{body}");
    }

    #[test]
    fn the_skill_names_every_page_and_every_named_page_loads() {
        let skill = typst_skill();
        let pages = skill.pages.as_ref().unwrap();
        let serve = SkillServe::unrestricted();
        let named: Vec<&str> = iter::once(SKILL)
            .chain(SKILL_PAGES.iter().map(|(_, text)| *text))
            .flat_map(|text| text.split(ADDRESS_START).skip(1))
            .filter_map(|rest| rest.split_once('`').map(|(page, _)| page))
            .collect();
        let unnamed: Vec<&str> = SKILL_PAGES
            .iter()
            .map(|(page, _)| *page)
            .filter(|page| !named.contains(page))
            .collect();
        assert!(unnamed.is_empty(), "{SKILL_FILE} never names {unnamed:?}");
        for page in named {
            let loaded = pages(&format!("{PAGE_PREFIX}{page}"), &serve);
            assert!(loaded.is_ok(), "{loaded:?}");
        }
    }

    #[test]
    fn an_unknown_page_lists_the_pages() {
        let skill = typst_skill();
        let error =
            (skill.pages.as_ref().unwrap())(NOT_A_PAGE, &SkillServe::unrestricted()).unwrap_err();
        assert!(error.contains(REPORT_ADDRESS), "{error}");
    }
}
