//! The `caudra-hooks` builtin skill: the authoring guide bundled with `caudra-hooks`, offered
//! through the native `skill` tool while the `hooks` experiment is on.

use caudra_hooks::HOOKS_SKILL;
use caudra_hooks::engine::DECLARATIONS;

use crate::tools::native::skill::BuiltinSkill;

const FALLBACK_NAME: &str = "caudra-hooks";
/// The page holding the declarations a handler compiles against.
const DECLARATIONS_PAGE: &str = "hooks.d.ts";

pub fn hooks_skill() -> BuiltinSkill {
    BuiltinSkill::paged(
        HOOKS_SKILL,
        FALLBACK_NAME,
        vec![(DECLARATIONS_PAGE, DECLARATIONS)],
    )
}

#[cfg(test)]
mod tests {
    use caudra_apps::APP_SKILL;
    use test_case::test_case;

    use super::{DECLARATIONS, DECLARATIONS_PAGE, FALLBACK_NAME, HOOKS_SKILL, hooks_skill};
    use crate::tools::native::skill::{PAGE_PREFIX, SkillServe};

    const HEADING: &str = "# Writing Caudra hooks";
    const RULE: &str = "A hook belongs to one session and acts only while that session is open. An app runs with no session open, or has a UI or webhook.";
    const DESCRIBED_MSG: &str = "the skill needs a description for the model to pick it by";
    const HEADER_LEAKED_MSG: &str = "the frontmatter must not be part of the body";

    #[test]
    fn the_skill_is_named_and_described_by_its_frontmatter() {
        let skill = hooks_skill();
        assert_eq!(skill.name, FALLBACK_NAME);
        assert!(!skill.description.is_empty(), "{DESCRIBED_MSG}");

        let (body, reference) = (skill.resolve)(&SkillServe::unrestricted());
        assert!(reference.is_none());
        assert!(body.starts_with(HEADING), "{HEADER_LEAKED_MSG}");
    }

    #[test]
    fn the_skill_names_its_declarations_page_and_hands_it_out() {
        let skill = hooks_skill();
        let address = format!("{FALLBACK_NAME}{PAGE_PREFIX}{DECLARATIONS_PAGE}");
        assert!(HOOKS_SKILL.contains(&format!("`{address}`")), "{address}");

        let page = (skill.pages.as_ref().unwrap())(
            &format!("{PAGE_PREFIX}{DECLARATIONS_PAGE}"),
            &SkillServe::unrestricted(),
        );
        assert_eq!(page.as_deref(), Ok(DECLARATIONS));
    }

    #[test_case(HOOKS_SKILL ; "hooks")]
    #[test_case(APP_SKILL ; "apps")]
    fn both_skills_draw_the_line_between_hooks_and_apps(skill: &str) {
        assert!(skill.lines().any(|line| line == RULE));
    }
}
