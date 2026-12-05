//! The `caudra-app-dev` builtin skill: the authoring guide bundled with `caudra-apps`, offered
//! through the native `skill` tool while the `apps` experiment is on.

use caudra_apps::APP_SKILL;

use crate::tools::native::skill::{BuiltinSkill, parse_frontmatter};

const NAME_FIELD: &str = "name";
const DESCRIPTION_FIELD: &str = "description";
const FALLBACK_NAME: &str = "caudra-app-dev";

pub fn app_dev_skill() -> BuiltinSkill {
    let (frontmatter, body) = parse_frontmatter(APP_SKILL);
    BuiltinSkill {
        name: frontmatter
            .get(NAME_FIELD)
            .cloned()
            .unwrap_or_else(|| FALLBACK_NAME.to_owned()),
        description: frontmatter
            .get(DESCRIPTION_FIELD)
            .cloned()
            .unwrap_or_default(),
        resolve: Box::new(move |_| (body.clone(), None)),
        pages: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::native::skill::SkillServe;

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
}
