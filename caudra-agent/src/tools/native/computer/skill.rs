//! The `caudra-computers` builtin skill: how to work in the computers of `caudra serve` through
//! the `computer` module of `code`, offered through the native `skill` tool.

use crate::tools::native::skill::BuiltinSkill;

const SKILL: &str = include_str!("SKILL.md");
const FALLBACK_NAME: &str = "caudra-computers";

pub fn computers_skill() -> BuiltinSkill {
    BuiltinSkill {
        pages: None,
        ..BuiltinSkill::paged(SKILL, FALLBACK_NAME, Vec::new())
    }
}

#[cfg(test)]
mod tests {
    use super::{FALLBACK_NAME, computers_skill};
    use crate::code::tool_module::COMPUTER_DOC;
    use crate::tools::native::skill::SkillServe;

    const HEADING: &str = "# Working in computers";
    const DESCRIBED_MSG: &str = "the skill needs a description for the model to pick it by";
    const HEADER_LEAKED_MSG: &str = "the frontmatter must not be part of the body";
    const CALL_PREFIX: &str = "computer.";
    const NO_CALLS_MSG: &str = "the skill names no `computer.<call>(`";
    const UNDOCUMENTED_MSG: &str = "the skill names a call the computer module does not have";

    #[test]
    fn the_skill_is_named_and_described_by_its_frontmatter() {
        let skill = computers_skill();
        assert_eq!(skill.name, FALLBACK_NAME);
        assert!(!skill.description.is_empty(), "{DESCRIBED_MSG}");
        assert!(skill.pages.is_none());

        let (body, reference) = (skill.resolve)(&SkillServe::unrestricted());
        assert!(reference.is_none());
        assert!(body.starts_with(HEADING), "{HEADER_LEAKED_MSG}");
    }

    #[test]
    fn the_skill_names_only_calls_the_module_has() {
        let (body, _) = (computers_skill().resolve)(&SkillServe::unrestricted());
        let members: Vec<&str> = body
            .split(CALL_PREFIX)
            .skip(1)
            .filter_map(|rest| {
                let end = rest.find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))?;
                rest[end..].starts_with('(').then(|| &rest[..end])
            })
            .collect();
        assert!(!members.is_empty(), "{NO_CALLS_MSG}");
        for member in members {
            assert!(
                COMPUTER_DOC.member(member).is_some(),
                "{UNDOCUMENTED_MSG}: {member}"
            );
        }
    }
}
