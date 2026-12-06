//! The `caudra-app-dev` builtin skill: the authoring guide bundled with `caudra-apps`, offered
//! through the native `skill` tool while the `apps` experiment is on.

use caudra_apps::{APP_SKILL, APP_UI_TYPES};

use crate::tools::native::skill::BuiltinSkill;

const FALLBACK_NAME: &str = "caudra-app-dev";
/// The page holding the declarations of `@caudra/app-ui` and `window.caudra`.
const UI_TYPES_PAGE: &str = "app-ui.d.ts";

pub fn app_dev_skill() -> BuiltinSkill {
    BuiltinSkill::paged(
        APP_SKILL,
        FALLBACK_NAME,
        vec![(UI_TYPES_PAGE, APP_UI_TYPES)],
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::native::skill::{PAGE_PREFIX, SkillServe};

    const HEADING: &str = "# Writing Caudra apps";
    const DESCRIBED_MSG: &str = "the skill needs a description for the model to pick it by";
    const HEADER_LEAKED_MSG: &str = "the frontmatter must not be part of the body";

    #[test]
    fn the_skill_is_named_and_described_by_its_frontmatter() {
        let skill = app_dev_skill();
        assert_eq!(skill.name, FALLBACK_NAME);
        assert!(!skill.description.is_empty(), "{DESCRIBED_MSG}");

        let (body, reference) = (skill.resolve)(&SkillServe::unrestricted());
        assert!(reference.is_none());
        assert!(body.starts_with(HEADING), "{HEADER_LEAKED_MSG}");
    }

    #[test]
    fn the_skill_names_its_ui_declarations_page_and_hands_it_out() {
        let skill = app_dev_skill();
        let address = format!("{FALLBACK_NAME}{PAGE_PREFIX}{UI_TYPES_PAGE}");
        assert!(APP_SKILL.contains(&format!("`{address}`")), "{address}");

        let page = (skill.pages.as_ref().unwrap())(
            &format!("{PAGE_PREFIX}{UI_TYPES_PAGE}"),
            &SkillServe::unrestricted(),
        );
        assert_eq!(page.as_deref(), Ok(APP_UI_TYPES));
    }
}
