//! The vendored skill packs `[plugins.skill]` turns on, each off unless its key is true: one
//! builtin skill that serves the pack's pages, and a `/<pack>:<skill>` command for every skill the
//! user runs.

use caudra_config::SkillPacks;
use caudra_skillpack::{Library, Skill};

use crate::command::{ARGUMENTS_PLACEHOLDER, CommandScope, CommandSource, CustomCommand};
use crate::pstack::PSTACK;
use crate::tools::native::skill::{
    BuiltinSkill, SkillServe, builtin_skill_names, install_builtin_skill, remove_builtin_skill,
};

const PACK_SEPARATOR: char = '/';

/// How one pack is served. A plain pack serves its index and pages as they are; pstack tailors
/// both to the session's model roles.
pub struct Pack {
    pub description: &'static str,
    pub library: fn() -> &'static Library,
    pub index: fn(&SkillServe) -> String,
    pub load: fn(&str, &SkillServe) -> Result<String, String>,
    /// Whether a skill gets a command, `false` for the leaves other skills read.
    pub commanded: fn(&Skill) -> bool,
}

pub static MATTPOCOCK: Pack = Pack {
    description: caudra_mattpocock::SKILL_DESCRIPTION,
    library: caudra_mattpocock::library,
    index: |_| caudra_mattpocock::index(),
    load: |address, _| {
        caudra_mattpocock::library()
            .load(address)
            .map(|loaded| loaded.text)
    },
    commanded: |_| true,
};

pub static EMIL: Pack = Pack {
    description: caudra_emil::SKILL_DESCRIPTION,
    library: caudra_emil::library,
    index: |_| caudra_emil::index(),
    load: |address, _| {
        caudra_emil::library()
            .load(address)
            .map(|loaded| loaded.text)
    },
    commanded: |_| true,
};

pub static KNOWLEDGE_WORK: Pack = Pack {
    description: caudra_knowledge_work::SKILL_DESCRIPTION,
    library: caudra_knowledge_work::library,
    index: |_| caudra_knowledge_work::index(),
    load: |address, _| caudra_knowledge_work::load(address),
    commanded: |_| true,
};

/// One skill of a pack that skill suggestions may offer in place of the whole pack.
#[derive(Debug, PartialEq, Eq)]
pub struct SuggestedSkill {
    /// `<pack>/<skill>`, such as `knowledge-work/sales/call-prep`.
    pub address: String,
    pub description: String,
}

fn packs() -> [&'static Pack; 4] {
    [&PSTACK, &MATTPOCOCK, &EMIL, &KNOWLEDGE_WORK]
}

fn pack_named(name: &str) -> Option<&'static Pack> {
    packs()
        .into_iter()
        .find(|pack| (pack.library)().name() == name)
}

pub fn is_pack(name: &str) -> bool {
    pack_named(name).is_some()
}

/// The skills of the pack called `name` that the agent may start on its own: none that only the
/// user runs, and none of the leaves other skills read. `None` when no pack has that name.
pub fn suggested_skills(name: &str) -> Option<Vec<SuggestedSkill>> {
    let pack = pack_named(name)?;
    let skills = (pack.library)()
        .skills()
        .iter()
        .filter(|skill| !skill.user_only && (pack.commanded)(skill))
        .map(|skill| SuggestedSkill {
            address: format!("{name}/{}", skill.name),
            description: skill.description.clone(),
        })
        .collect();
    Some(skills)
}

/// The `<pack>/<skill>` a page of a pack belongs to, such as `knowledge-work/sales/call-prep` for
/// `knowledge-work/sales/call-prep/references/questions.md`. `None` for a pack's index, an area,
/// a search, or an address outside every pack.
pub fn skill_at(address: &str) -> Option<String> {
    let (name, rest) = address.split_once(PACK_SEPARATOR)?;
    let skill = (pack_named(name)?.library)().skill_at(rest)?;
    Some(format!("{name}/{}", skill.name))
}

/// Applied at startup and on every settings reload: the skill registry is process-wide.
pub fn install_all(packs: &SkillPacks) {
    crate::pstack::install(packs.pstack);
    install(&MATTPOCOCK, packs.mattpocock);
    install(&EMIL, packs.emil);
    install(&KNOWLEDGE_WORK, packs.knowledge_work);
}

/// The packs whose skill this process offers now, as [`install_all`] last
/// turned them on.
pub fn installed_packs() -> SkillPacks {
    let installed = builtin_skill_names();
    let on = |pack: &Pack| installed.iter().any(|name| name == (pack.library)().name());
    SkillPacks {
        pstack: on(&PSTACK),
        mattpocock: on(&MATTPOCOCK),
        emil: on(&EMIL),
        knowledge_work: on(&KNOWLEDGE_WORK),
    }
}

/// The `/<pack>:` commands of every pack that is on.
pub fn all_commands(packs: &SkillPacks) -> Vec<CustomCommand> {
    let mut commands = crate::pstack::commands(packs.pstack);
    commands.extend(commands_of(&MATTPOCOCK, packs.mattpocock));
    commands.extend(commands_of(&EMIL, packs.emil));
    commands.extend(commands_of(&KNOWLEDGE_WORK, packs.knowledge_work));
    commands
}

pub fn install(pack: &'static Pack, on: bool) {
    let name = (pack.library)().name();
    match on {
        true => install_builtin_skill(skill(pack)),
        false => remove_builtin_skill(name),
    }
}

pub fn commands_of(pack: &Pack, on: bool) -> Vec<CustomCommand> {
    match on {
        true => skill_commands(pack),
        false => Vec::new(),
    }
}

fn skill(pack: &'static Pack) -> BuiltinSkill {
    BuiltinSkill {
        name: (pack.library)().name().to_owned(),
        description: pack.description.to_owned(),
        resolve: Box::new(|serve| ((pack.index)(serve), None)),
        pages: Some(Box::new(|address, serve| (pack.load)(address, serve))),
    }
}

fn skill_commands(pack: &Pack) -> Vec<CustomCommand> {
    let library = (pack.library)();
    let name = library.name();
    library
        .skills()
        .iter()
        .filter(|skill| !skill.model_only && (pack.commanded)(skill))
        .map(|skill| CustomCommand {
            name: skill.command(),
            description: skill.summary().to_owned(),
            content: format!(
                "Load the `{name}/{}` skill with the `skill` tool and follow it.\n\n{ARGUMENTS_PLACEHOLDER}",
                skill.name
            ),
            scope: CommandScope::Builtin(name),
            accepts_args: true,
            argument_hint: skill.argument_hint.clone(),
            source: CommandSource::Builtin,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use caudra_config::spaces::SpaceContext;
    use caudra_storage::hub_managed::HUB_SCOPE;
    use test_case::test_case;

    use super::*;

    const FIX: &str = "the onboarding flow";
    const CALL_PREP: &str = "knowledge-work/sales/call-prep";
    const USER_ONLY: &str = "emil/prototype";
    const PRINCIPLE: &str = "pstack/principle-";
    const SHARED_NAMES: [&str; 2] = [
        "knowledge-work/marketing/competitive-brief",
        "knowledge-work/product-management/competitive-brief",
    ];
    const MODEL_ONLY: &str = "knowledge-work/data/sql-queries";
    const SUGGESTED_MSG: &str = "a skill the agent may start on its own must be suggestable";
    const UNSUGGESTED_MSG: &str = "a user-only skill or a principle leaf must never be suggested";

    fn suggested(pack: &str) -> Vec<String> {
        suggested_skills(pack)
            .unwrap()
            .into_iter()
            .map(|skill| skill.address)
            .collect()
    }

    #[test]
    fn each_pack_routes_deliverables_from_its_own_skills() {
        for pack in packs() {
            let library = (pack.library)();
            for builtin in ["`drawing`", "`slide-decks`", "`typst`"] {
                assert!(
                    library.pages().iter().any(|(path, text)| {
                        path.ends_with("/SKILL.md") && text.contains(builtin)
                    }),
                    "{} has no skill that points to {builtin}",
                    library.name()
                );
            }
        }
    }

    #[test]
    fn a_pack_suggests_each_skill_the_agent_may_start() {
        let addresses: Vec<String> = packs()
            .into_iter()
            .flat_map(|pack| suggested((pack.library)().name()))
            .collect();
        for address in [CALL_PREP, MODEL_ONLY].iter().chain(&SHARED_NAMES) {
            assert!(
                addresses.iter().any(|found| found == address),
                "{SUGGESTED_MSG}: {address}"
            );
        }
        assert!(
            addresses
                .iter()
                .all(|address| address != USER_ONLY && !address.starts_with(PRINCIPLE)),
            "{UNSUGGESTED_MSG}"
        );
    }

    /// `/hub:` belongs to the commands a hub assigns, so no pack may name it.
    #[test]
    fn no_pack_takes_the_hub_scope() {
        assert!(!is_pack(HUB_SCOPE));
    }

    #[test]
    fn only_a_pack_has_suggested_skills() {
        assert_eq!(suggested_skills("caudra-docs"), None);
    }

    #[test_case("knowledge-work/sales/call-prep", Some(CALL_PREP) ; "skill")]
    #[test_case("knowledge-work/sales/call-prep/references/x.md", Some(CALL_PREP) ; "page")]
    #[test_case("knowledge-work/sales", None ; "area")]
    #[test_case("knowledge-work", None ; "index")]
    #[test_case("knowledge-work/caudra/tools.md", None ; "pack_page")]
    #[test_case("emil/animate/RECIPES.md", Some("emil/animate") ; "ungrouped_page")]
    #[test_case("caudra-docs/tools", None ; "not_a_pack")]
    fn a_page_belongs_to_its_pack_skill(address: &str, expected: Option<&str>) {
        assert_eq!(skill_at(address).as_deref(), expected);
    }

    #[test_case(&MATTPOCOCK, "grill-me", "/mattpocock:grill-me", "`mattpocock/grill-me`" ; "mattpocock")]
    #[test_case(&EMIL, "prototype", "/emil:prototype", "`emil/prototype`" ; "emil_user_only")]
    #[test_case(&KNOWLEDGE_WORK, "sales-call-prep", "/knowledge-work:sales-call-prep", "`knowledge-work/sales/call-prep`" ; "knowledge_work_grouped")]
    fn every_pack_skill_has_a_scoped_command(
        pack: &Pack,
        skill: &str,
        display_name: &str,
        loaded: &str,
    ) {
        let commands = commands_of(pack, true);
        let commanded = (pack.library)()
            .skills()
            .iter()
            .filter(|skill| !skill.model_only)
            .count();
        assert_eq!(commands.len(), commanded);
        let command = commands
            .iter()
            .find(|command| command.name == skill)
            .unwrap();
        assert_eq!(command.display_name(), display_name);
        let sent = command
            .render(FIX, &SpaceContext::detached(), Path::new(""))
            .unwrap();
        assert!(sent.contains(loaded) && sent.ends_with(FIX), "{sent}");
    }

    #[test_case(SkillPacks::default(), (false, false, false, false) ; "all_off")]
    #[test_case(SkillPacks { mattpocock: true, ..SkillPacks::default() }, (false, true, false, false) ; "mattpocock_alone")]
    #[test_case(SkillPacks { emil: true, ..SkillPacks::default() }, (false, false, true, false) ; "emil_alone")]
    #[test_case(SkillPacks { knowledge_work: true, ..SkillPacks::default() }, (false, false, false, true) ; "knowledge_work_alone")]
    #[test_case(SkillPacks { pstack: true, mattpocock: true, emil: true, knowledge_work: true }, (true, true, true, true) ; "all_on")]
    fn each_pack_follows_its_own_switch(packs: SkillPacks, expected: (bool, bool, bool, bool)) {
        let commands = all_commands(&packs);
        let has = |scope: &'static str| {
            commands
                .iter()
                .any(|command| command.scope == CommandScope::Builtin(scope))
        };
        let scopes = (
            has(caudra_pstack::NAME),
            has(caudra_mattpocock::NAME),
            has(caudra_emil::NAME),
            has(caudra_knowledge_work::NAME),
        );
        assert_eq!(scopes, expected);
    }
}
