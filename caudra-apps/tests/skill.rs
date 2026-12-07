//! The authoring guide against the engine it describes: its complete example is the tested copy
//! in `tests/examples/`, so it validates and passes its tests, and the frontmatter that lists the
//! skill stays out of the guide's body.

use std::fs;
use std::path::{Path, PathBuf};

use caudra_apps::{APP_SKILL, parse_app};

const TS_FENCE: &str = "```ts\n";
const JSON_FENCE: &str = "```json\n";
const FENCE: &str = "```";
const HEADER_START: &str = "export const meta = {";
const FRONTMATTER_OPEN: &str = "---\n";
const FRONTMATTER_CLOSE: &str = "\n---\n";
const NAME_LINE: &str = "name: caudra-app-dev";
const DESCRIPTION_KEY: &str = "description:";
const HEADING: &str = "# Writing Caudra apps";
const EXAMPLES_DIR: &str = "tests/examples";
const APP_SOURCE: &str = "app.ts";
const TOOL_EXPORT: &str = "export async function";
const EMBEDDED_APPS: [&str; 1] = ["standup"];
const EMBEDDED_TESTS: [&str; 1] = ["standup/tests/add_note.json"];
const UNNAMED: &str = "a complete app has a valid header";
const NO_TESTED_COPY: &str = "every complete app in the guide is a tested example";
const NO_FRONTMATTER: &str = "the guide opens with frontmatter between --- lines";
const UNNAMED_SKILL: &str = "the frontmatter names the skill";
const UNDESCRIBED: &str = "the frontmatter describes the skill for the model to pick it by";
const FRONTMATTER_LEAKED: &str = "the body starts at the heading, after the frontmatter";

fn blocks(fence: &str) -> impl Iterator<Item = &'static str> {
    APP_SKILL
        .split(fence)
        .skip(1)
        .filter_map(|rest| rest.split_once(FENCE).map(|(block, _)| block))
}

fn examples_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join(EXAMPLES_DIR)
}

/// Fragments that only illustrate the header end before the tools, so only a block that
/// exports a function counts as a complete app.
#[test]
fn complete_apps_are_their_tested_copies() {
    let mut embedded = Vec::new();
    for source in blocks(TS_FENCE)
        .filter(|block| block.starts_with(HEADER_START) && block.contains(TOOL_EXPORT))
    {
        let name = parse_app(source).expect(UNNAMED).meta.name;
        let tested =
            fs::read_to_string(examples_dir().join(&name).join(APP_SOURCE)).expect(NO_TESTED_COPY);
        assert_eq!(source, tested, "{name}");
        embedded.push(name);
    }
    assert_eq!(embedded, EMBEDDED_APPS);
}

#[test]
fn embedded_tests_are_their_tested_copies() {
    let embedded: Vec<&str> = blocks(JSON_FENCE).collect();
    let tested: Vec<String> = EMBEDDED_TESTS
        .iter()
        .map(|path| fs::read_to_string(examples_dir().join(path)).unwrap())
        .collect();
    assert_eq!(embedded, tested);
}

#[test]
fn the_frontmatter_names_and_describes_the_skill_outside_the_body() {
    let (frontmatter, body) = APP_SKILL
        .strip_prefix(FRONTMATTER_OPEN)
        .and_then(|rest| rest.split_once(FRONTMATTER_CLOSE))
        .expect(NO_FRONTMATTER);
    let fields: Vec<&str> = frontmatter.lines().collect();
    assert!(fields.contains(&NAME_LINE), "{UNNAMED_SKILL}");
    assert!(
        fields.iter().any(|field| field
            .strip_prefix(DESCRIPTION_KEY)
            .is_some_and(|description| !description.trim().is_empty())),
        "{UNDESCRIBED}"
    );
    assert!(
        body.trim_start().starts_with(HEADING),
        "{FRONTMATTER_LEAKED}"
    );
    assert!(!body.contains(NAME_LINE), "{FRONTMATTER_LEAKED}");
}
