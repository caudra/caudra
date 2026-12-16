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
    use test_case::test_case;

    use super::{FALLBACK_NAME, computers_skill};
    use crate::code::tool_module::COMPUTER_DOC;
    use crate::tools::native::skill::SkillServe;

    const HEADING: &str = "# Working in computers";
    const DESCRIBED_MSG: &str = "the skill needs a description for the model to pick it by";
    const HEADER_LEAKED_MSG: &str = "the frontmatter must not be part of the body";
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

    #[test_case("exec" ; "exec")]
    #[test_case("terminal" ; "terminal")]
    #[test_case("send" ; "send")]
    #[test_case("since" ; "since")]
    #[test_case("screen" ; "screen")]
    #[test_case("read" ; "read")]
    #[test_case("write" ; "write")]
    #[test_case("upload" ; "upload")]
    #[test_case("download" ; "download")]
    #[test_case("list" ; "list")]
    #[test_case("open" ; "open")]
    fn the_skill_names_only_calls_the_module_has(member: &str) {
        let (body, _) = (computers_skill().resolve)(&SkillServe::unrestricted());
        assert!(body.contains(&format!("computer.{member}(")), "{member}");
        assert!(
            COMPUTER_DOC.member(member).is_some(),
            "{UNDOCUMENTED_MSG}: {member}"
        );
    }
}
