//! The `slide-decks` builtin skill: how to build, check, present and export slide decks as Excalidraw
//! drawings with the `drawing` module, with pages the `skill` tool loads as `slide-decks/<page>`.

use crate::tools::native::skill::BuiltinSkill;

const SKILL: &str = include_str!("skill/SKILL.md");
const FALLBACK_NAME: &str = "slide-decks";
const PAGES: &[(&str, &str)] = &[
    ("layouts", include_str!("skill/pages/layouts.md")),
    ("style", include_str!("skill/pages/style.md")),
    (
        "notes-and-steps",
        include_str!("skill/pages/notes-and-steps.md"),
    ),
    ("export", include_str!("skill/pages/export.md")),
    ("from-doc", include_str!("skill/pages/from-doc.md")),
    ("example", include_str!("skill/pages/example.md")),
];

/// The frontmatter names the skill, so `SKILL.md` is the single source for how it is listed.
pub fn slide_decks_skill() -> BuiltinSkill {
    BuiltinSkill::paged(SKILL, FALLBACK_NAME, PAGES.to_vec())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::time::Duration;

    use caudra_config::FeatureFlags;
    use caudra_storage::StateDir;
    use caudra_storage::tool_outputs::ToolOutputStore;
    use serde_json::Value;
    use tempfile::TempDir;

    use super::*;
    use crate::code::drawing::{EXCALIDRAW_EXTENSION, Scene};
    use crate::code::gateway;
    use crate::code::js::JsRunner;
    use crate::code::names::DRAWING_MODULE;
    use crate::code::output::CodeOutcome;
    use crate::code::runner::install;
    use crate::code::tool_module::DRAWING_DOC;
    use crate::permissions::PermissionMode;
    use crate::tools::ToolContext;
    use crate::tools::native::skill::snippets::{calls, every_block, fenced_blocks};
    use crate::tools::native::skill::{PAGE_PREFIX, SkillServe};
    use crate::tools::test_support::stub_ctx_in;

    const SKILL_FILE: &str = "SKILL.md";
    /// The fence of a block the tests run. A block that needs `caudra serve` or a file the project
    /// lacks, such as a `drawing.render` call or a PDF to read, opens with [`FRAGMENT_FENCE`].
    const RUNNABLE_FENCE: &str = "```js";
    const FRAGMENT_FENCE: &str = "```js-fragment";
    const HEADING: &str = "# Slides";
    const ADDRESS_START: &str = "`slide-decks/";
    const NOT_A_PAGE: &str = "/not-a-page";
    const LISTED: &str = "when the skill list has it";
    const LAYOUTS_ADDRESS: &str = "`slide-decks/layouts`";
    const DEADLINE: Duration = Duration::from_secs(120);
    const ARROW: &str = "arrow";
    const BINDINGS: [&str; 2] = ["startBinding", "endBinding"];
    /// The members whose objects are elements or fields to change, not options.
    const DATA_MEMBERS: [&str; 2] = ["add", "update"];
    const NO_BLOCKS: &str = "the skill holds no block to run";
    const NO_DRAWINGS: &str = "made no drawing";
    const NO_CALLS: &str = "names no `drawing` call, so the drift check checks nothing";

    fn every_text() -> impl Iterator<Item = (&'static str, &'static str)> {
        [(SKILL_FILE, SKILL)]
            .into_iter()
            .chain(PAGES.iter().copied())
    }

    /// A project whose agent runs `code` snippets with the `drawing` module, approving every call.
    fn project(root: &Path, state: &Path) -> ToolContext {
        install(Arc::new(JsRunner::default()));
        let mut ctx = stub_ctx_in(root, Vec::new());
        ctx.permissions.set_session_mode(Some(PermissionMode::Yolo));
        crate::tools::native::register(&ctx.registry, FeatureFlags::all()).unwrap();
        ctx.tool_output_store = Some(Arc::new(ToolOutputStore::new(StateDir::from_path(
            state.to_path_buf(),
        ))));
        ctx
    }

    fn drawings(dir: &Path) -> Vec<PathBuf> {
        let mut found = Vec::new();
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                found.extend(drawings(&path));
            } else if path
                .extension()
                .is_some_and(|extension| extension == EXCALIDRAW_EXTENSION)
            {
                found.push(path);
            }
        }
        found
    }

    /// What `drawing.slides` reports of the drawing at `path`, and each arrow end it left unbound.
    fn problems(path: &Path) -> Vec<String> {
        let bytes = fs::read(path).unwrap();
        let deck = Scene::load(&bytes).unwrap().slides().unwrap();
        let shown = path.display();
        let mut found: Vec<String> = deck
            .issues
            .iter()
            .map(|issue| format!("{shown}: {issue}"))
            .collect();
        for slide in &deck.slides {
            found.extend(
                slide
                    .issues
                    .iter()
                    .map(|issue| format!("{shown} slide {:?}: {issue}", slide.title)),
            );
        }
        let file: Value = serde_json::from_slice(&bytes).unwrap();
        for element in file["elements"].as_array().unwrap() {
            if element["type"] == ARROW {
                found.extend(
                    BINDINGS
                        .iter()
                        .filter(|binding| element[**binding].is_null())
                        .map(|binding| format!("{shown} arrow {}: no {binding}", element["id"])),
                );
            }
        }
        found
    }

    /// Runs the runnable blocks of each file in order in one project through the `code` tool, and
    /// after each block checks every drawing as `drawing.slides` does.
    #[test]
    fn every_runnable_block_builds_decks_without_issues() {
        let mut ran = 0;
        let mut failed = BTreeSet::new();
        for (file, text) in every_text() {
            let blocks = fenced_blocks(text, &[RUNNABLE_FENCE]);
            if blocks.is_empty() {
                continue;
            }
            let (dir, state) = (TempDir::new().unwrap(), TempDir::new().unwrap());
            let root = dir.path().canonicalize().unwrap();
            let ctx = project(&root, state.path());
            for (index, block) in blocks.into_iter().enumerate() {
                ran += 1;
                let output = smol::block_on(gateway::run(&ctx, block, false, DEADLINE));
                if output.outcome != CodeOutcome::Completed {
                    failed.insert(format!("{file} block {index}: {:?}", output.outcome));
                }
                let made = drawings(&root);
                if made.is_empty() {
                    failed.insert(format!("{file} block {index} {NO_DRAWINGS}"));
                }
                failed.extend(made.iter().flat_map(|path| problems(path)));
            }
        }
        assert!(ran > 0, "{NO_BLOCKS}");
        assert!(
            failed.is_empty(),
            "{}",
            failed.into_iter().collect::<Vec<_>>().join("\n")
        );
    }

    /// Every `drawing` call the skill shows, runnable or not, is a member of the module, and every
    /// option it passes is one of that member's parameters.
    #[test]
    fn every_call_names_a_member_and_its_options() {
        let mut named = 0;
        let mut unknown = Vec::new();
        for (file, text) in every_text() {
            for (member, keys) in calls(text, DRAWING_MODULE) {
                named += 1;
                let Some(found) = DRAWING_DOC.member(member) else {
                    unknown.push(format!("{file}: {DRAWING_MODULE}.{member}"));
                    continue;
                };
                if DATA_MEMBERS.contains(&member) {
                    continue;
                }
                unknown.extend(
                    keys.into_iter()
                        .filter(|key| !found.params.iter().any(|param| param.name == *key))
                        .map(|key| format!("{file}: {DRAWING_MODULE}.{member} option {key}")),
                );
            }
        }
        assert!(named > 0, "{NO_CALLS}");
        assert!(unknown.is_empty(), "{unknown:?}");
    }

    /// Every block is one the tests run or one they knowingly skip, and every block closes, so a
    /// mistyped fence cannot hide an example from them.
    #[test]
    fn every_block_is_runnable_or_a_fragment() {
        for (file, text) in every_text() {
            let unknown: Vec<&str> = every_block(text)
                .unwrap_or_else(|unclosed| panic!("{file}: {unclosed}"))
                .into_iter()
                .map(|(fence, _)| fence)
                .filter(|fence| ![RUNNABLE_FENCE, FRAGMENT_FENCE].contains(fence))
                .collect();
            assert!(unknown.is_empty(), "{file}: {unknown:?}");
        }
    }

    /// The skill can be off, so the page sends the agent to it only when the skill list has it.
    #[test]
    fn the_help_page_names_the_skill_only_where_it_is_listed() {
        let named = format!("`{}` skill {LISTED}", slide_decks_skill().name);
        assert!(
            DRAWING_DOC.page.contains(&named),
            "the page must say {named}"
        );
    }

    #[test]
    fn the_skill_is_named_and_described_by_its_frontmatter() {
        let skill = slide_decks_skill();
        assert_eq!(skill.name, FALLBACK_NAME);
        assert!(!skill.description.is_empty());
        let (body, reference) = (skill.resolve)(&SkillServe::unrestricted());
        assert!(reference.is_none());
        assert!(body.starts_with(HEADING), "{body}");
    }

    #[test]
    fn the_skill_names_every_page_and_every_named_page_loads() {
        let skill = slide_decks_skill();
        let load = skill.pages.as_ref().unwrap();
        let serve = SkillServe::unrestricted();
        let named: Vec<&str> = every_text()
            .flat_map(|(_, text)| text.split(ADDRESS_START).skip(1))
            .filter_map(|rest| rest.split_once('`').map(|(page, _)| page))
            .collect();
        let unnamed: Vec<&str> = PAGES
            .iter()
            .map(|(page, _)| *page)
            .filter(|page| !named.contains(page))
            .collect();
        assert!(unnamed.is_empty(), "{SKILL_FILE} never names {unnamed:?}");
        for page in named {
            let loaded = load(&format!("{PAGE_PREFIX}{page}"), &serve);
            assert!(loaded.is_ok(), "{loaded:?}");
        }
    }

    #[test]
    fn an_unknown_page_lists_the_pages() {
        let skill = slide_decks_skill();
        let error =
            (skill.pages.as_ref().unwrap())(NOT_A_PAGE, &SkillServe::unrestricted()).unwrap_err();
        assert!(error.contains(LAYOUTS_ADDRESS), "{error}");
    }
}
