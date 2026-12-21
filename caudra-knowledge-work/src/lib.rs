//! Anthropic's knowledge-work skills, served as pages of one `knowledge-work` skill.
//!
//! Upstream groups its skills into one plugin per area of work, and the pages keep that layout:
//! `<area>/skills/<skill>/SKILL.md` is the skill `<area>/<skill>`. `upstream/` is the copy
//! `make sync-knowledge-work` writes. `translated/` replaces each file that names another
//! harness's tools, paths, or features with its Caudra translation, and `caudra/` holds the pages
//! Caudra adds, such as how the skills reach the user's MCP servers
//! (`.caudra/skills/skillpack-translate`).

#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::sync::LazyLock;

use caudra_skillpack::{Library, MANIFEST, Skill, TRANSLATIONS, Upstream, files, text_file};
use include_dir::{Dir, include_dir};

static UPSTREAM: Dir<'static> = include_dir!("$CARGO_MANIFEST_DIR/upstream");
static TRANSLATED: Dir<'static> = include_dir!("$CARGO_MANIFEST_DIR/translated");
static CAUDRA: Dir<'static> = include_dir!("$CARGO_MANIFEST_DIR/caudra");
static LIBRARY: LazyLock<Library> = LazyLock::new(embedded);

/// The skill's name, and the prefix of every address.
pub const NAME: &str = "knowledge-work";
pub const SKILL_DESCRIPTION: &str = "Anthropic's knowledge-work skills for sales, customer \
     support, product management, marketing, legal, finance, data analysis, HR, operations, \
     design, enterprise search, bio research, small business, and personal productivity. Load \
     when the user wants call prep, a pipeline or deal review, ticket triage, a spec or roadmap, \
     a campaign or content, a contract or NDA review, a month-end close or reconciliation, SQL or \
     a dashboard, hiring or a performance review, a runbook or vendor review, a design critique, \
     or a research synthesis; or sends a `/knowledge-work:<area>-<skill>` \
     command. The index lists every area.";
/// Where the pages Caudra adds sit among the vendored ones.
const CAUDRA_DIR: &str = "caudra";
const TOOLS: &str = "caudra/tools.md";
const OUTPUT: &str = "caudra/output.md";
const SCHEDULES: &str = "caudra/schedules.md";
const SCRIPTS: &str = "caudra/scripts.md";
const LICENSE: &str = "LICENSE";
const PATH_SEPARATOR: char = '/';
const NAME_SEPARATOR: &str = ", ";

/// An area of work: one upstream plugin.
struct Area {
    name: &'static str,
    purpose: &'static str,
}

/// Every area the pack ships, in the order the index lists them.
const AREAS: &[Area] = &[
    Area {
        name: "productivity",
        purpose: "tasks, a daily plan, and a memory of the people and terms of the user's work",
    },
    Area {
        name: "sales",
        purpose: "call prep, account research, pipeline and deal reviews, forecasts, outreach, \
                  and CRM upkeep",
    },
    Area {
        name: "customer-support",
        purpose: "ticket triage, replies, escalations, customer research, and knowledge-base \
                  articles",
    },
    Area {
        name: "product-management",
        purpose: "specs, roadmaps, sprint planning, research synthesis, metrics, and \
                  stakeholder updates",
    },
    Area {
        name: "marketing",
        purpose: "content, campaigns, email sequences, brand review, SEO, competitive briefs, \
                  and performance reports",
    },
    Area {
        name: "legal",
        purpose: "contract review, NDA triage, compliance checks, risk assessment, and legal \
                  responses",
    },
    Area {
        name: "finance",
        purpose: "journal entries, reconciliations, financial statements, variance analysis, \
                  month-end close, and audit support",
    },
    Area {
        name: "data",
        purpose: "SQL, data exploration, statistics, charts, dashboards, and validating an \
                  analysis",
    },
    Area {
        name: "human-resources",
        purpose: "recruiting, interviews, offers, onboarding, performance reviews, \
                  compensation, and policy questions",
    },
    Area {
        name: "operations",
        purpose: "runbooks, process docs, change requests, vendor and risk reviews, capacity \
                  plans, and status reports",
    },
    Area {
        name: "design",
        purpose: "design critique, accessibility review, handoff, design systems, UX copy, and \
                  user research",
    },
    Area {
        name: "engineering",
        purpose: "standups, code review, debugging, architecture, incidents, tech debt, and \
                  deploy checklists",
    },
    Area {
        name: "enterprise-search",
        purpose: "one question answered across the user's mail, chat, documents, and wikis",
    },
    Area {
        name: "small-business",
        purpose: "a small business owner's back office: cash, bills, payroll, invoices, \
                  leads, marketing, hiring, and taxes",
    },
    Area {
        name: "bio-research",
        purpose: "literature search, single-cell analysis, Nextflow pipelines, lab instrument \
                  data, and choosing research problems",
    },
];

pub fn library() -> &'static Library {
    &LIBRARY
}

fn embedded() -> Library {
    let mut pages = BTreeMap::new();
    for (tree, skipped) in [(&UPSTREAM, MANIFEST), (&TRANSLATED, TRANSLATIONS)] {
        for (path, text) in files(tree).into_iter().filter_map(text_file) {
            if path != skipped {
                pages.insert(path.to_owned(), text);
            }
        }
    }
    for (path, text) in files(&CAUDRA).into_iter().filter_map(text_file) {
        pages.insert(format!("{CAUDRA_DIR}/{path}"), text);
    }
    Library::new(NAME, pages, Upstream::read(&UPSTREAM))
}

fn skills_of(area: &str) -> impl Iterator<Item = &'static Skill> {
    library().skills().iter().filter(move |skill| {
        skill
            .name
            .split_once(PATH_SEPARATOR)
            .is_some_and(|(group, _)| group == area)
    })
}

/// What loading `knowledge-work` itself returns: how to read the rest, the pages Caudra adds, and
/// every area with the names of its skills.
pub fn index() -> String {
    let areas: String = AREAS
        .iter()
        .map(|area| {
            let names: Vec<&str> = skills_of(area.name).map(Skill::leaf).collect();
            format!(
                "- `{NAME}/{}`: {}. Skills: {}.\n",
                area.name,
                area.purpose,
                names.join(NAME_SEPARATOR)
            )
        })
        .collect();
    format!(
        "# {NAME}\n\n\
         Anthropic's knowledge-work skills, bundled from anthropics/knowledge-work-plugins at \
         `{short}` under the Apache License 2.0 (`{NAME}/{LICENSE}`). Every file is a page of this \
         skill. Load `{NAME}/<area>` for an area's skills and what each is for, \
         `{NAME}/<area>/<skill>` for a skill, or `{NAME}/<path>` for any file by its path. \
         `{NAME}?<words>` searches every page. Load a skill when its trigger fits the task, or \
         when the user sends `/{NAME}:<area>-<skill>`.\n\n\
         ## How the skills work in Caudra\n\n\
         - `{NAME}/{TOOLS}`: find integrations, apps, MCP servers and files. Handle missing access and refusals.\n\
         - `{NAME}/{OUTPUT}`: pages, workbooks, slides and sourced reports.\n\
         - `{NAME}/{SCHEDULES}`: running a skill on a schedule.\n\
         - `{NAME}/{SCRIPTS}`: running a skill's bundled scripts.\n\n\
         ## Areas\n\n{areas}",
        short = library().upstream().short_commit(),
    )
}

/// What loading `knowledge-work/<area>` returns: the area's skills with what each is for, and
/// its own pages.
fn area_index(area: &Area) -> String {
    let name = area.name;
    let entries: String = skills_of(name)
        .map(|skill| {
            let command = match skill.model_only {
                true => String::new(),
                false => format!(", run as `/{NAME}:{}`", skill.command()),
            };
            format!("- `{NAME}/{}`{command}: {}\n", skill.name, skill.summary())
        })
        .collect();
    let pages: Vec<String> = library()
        .pages()
        .keys()
        .filter(|path| {
            path.strip_prefix(name)
                .and_then(|rest| rest.strip_prefix(PATH_SEPARATOR))
                .is_some_and(|rest| !rest.contains(PATH_SEPARATOR))
        })
        .map(|path| format!("`{NAME}/{path}`"))
        .collect();
    format!(
        "# {NAME}/{name}\n\n\
         The {name} skills: {purpose}. Load one when its trigger fits the task, or when the user \
         sends its command.\n\n{entries}\n\
         The area's own pages: {pages}. `{NAME}/{TOOLS}` says how the skills reach the user's \
         tools.\n",
        purpose = area.purpose,
        pages = pages.join(NAME_SEPARATOR),
    )
}

/// A page by its address. An area's name loads the area's index rather than its README.
pub fn load(address: &str) -> Result<String, String> {
    let requested = address.trim_matches(PATH_SEPARATOR);
    match AREAS.iter().find(|area| area.name == requested) {
        Some(area) => Ok(area_index(area)),
        None => library().load(address).map(|loaded| loaded.text),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use caudra_skillpack::checks;
    use regex::Regex;

    use super::*;

    const UNSHIPPED_MSG: &str = "a page names a page the pack does not ship";
    const UNLISTED_AREA_MSG: &str = "every vendored area needs an entry in AREAS";
    const MISSING_SKILL_MSG: &str = "an area's index must list every skill of the area";
    const COMMANDLESS_MSG: &str = "a skill the user may run must show its command";
    const SHARED_NAME: &str = "competitive-brief";
    const SHARING_AREAS: [&str; 2] = ["marketing", "product-management"];
    const SALES: &str = "sales";
    const CALL_PREP_COMMAND: &str = "`/knowledge-work:sales-call-prep`";
    const AREA_COMMAND_MSG: &str = "a command the user types is `/knowledge-work:<area>-<skill>`, \
         never upstream's `/<area>:<skill>`";
    const PLUGIN_TERM: &str = r"(^|[^\w/-])[Pp]lugins?($|[^\w.-])";
    /// Every served page reads as Caudra's: a page that still names one of these was not
    /// translated. `.caudra/skills/skillpack-translate/references/knowledge-work.md` says what
    /// each becomes. A term is matched as a word, never inside a file name such as
    /// `connector-neutrality.md`.
    const FOREIGN_TERMS: &[&str] = &[
        r"~~",
        r"\bCowork\b",
        r"\bClaude\b",
        r"CLAUDE_PLUGIN_ROOT|\.claude\b|\.mcp\.json",
        r"AskUserQuestion|TodoWrite|ToolSearch|^allowed-tools:",
        r"\b(WebSearch|WebFetch)\b|\b(Read|Write|Edit|Bash|Grep|Glob) tool\b",
        r"[Ss]ub-?agents?\b|\bTask tool\b",
        r"(^|[^\w/-])[Cc]onnectors?($|[^\w.-])",
        PLUGIN_TERM,
        r"\bSlides\b|\bas a Page\b|\bPages\b",
        r"slides as one page with a section per slide|each of those tools is an MCP server",
        r"prompt button",
    ];
    /// Pages that name a term on purpose: Chart.js's `plugins` option in the dashboard examples.
    const ALLOWED_TERMS: &[(&str, &str)] = &[("data/skills/build-dashboard/SKILL.md", PLUGIN_TERM)];

    fn unread(page: &str) -> bool {
        page == LICENSE || page.ends_with(LICENSE) || page.ends_with(".txt")
    }

    #[test]
    fn shared_guides_distinguish_readers_from_writers_and_connections_from_grants() {
        let output = load(OUTPUT).unwrap();
        for capability in [
            "docs.read",
            "slide-decks",
            ".excalidraw",
            "typst.preview",
            "typst.compile",
            "graph.evidence",
        ] {
            assert!(output.contains(capability), "{OUTPUT}: {capability}");
        }
        let tools = load(TOOLS).unwrap();
        for capability in ["integrations.list", "apps.list", "mcp.search", "refused"] {
            assert!(tools.contains(capability), "{TOOLS}: {capability}");
        }
    }

    #[test]
    fn every_skill_is_named_by_its_directory() {
        checks::every_skill_is_named_by_its_directory(library());
    }

    #[test]
    fn every_relative_link_resolves_to_a_page() {
        checks::every_relative_link_resolves(library(), &[]);
    }

    #[test]
    fn the_manifest_hashes_every_vendored_file() {
        checks::the_manifest_hashes_every_vendored_file(library(), &UPSTREAM);
    }

    #[test]
    fn every_translation_follows_its_upstream_file() {
        checks::every_translation_follows_its_upstream_file(library(), &UPSTREAM, &TRANSLATED);
    }

    #[test]
    fn every_changed_file_carries_the_change_notice() {
        checks::every_changed_file_carries_the_change_notice(library(), &UPSTREAM, &TRANSLATED);
    }

    #[test]
    fn no_page_names_a_foreign_term() {
        checks::no_page_names_a_foreign_term(library(), FOREIGN_TERMS, ALLOWED_TERMS, unread);
    }

    #[test]
    fn a_skill_command_carries_the_knowledge_work_scope() {
        checks::every_skill_command_carries_the_scope(library(), unread);
    }

    #[test]
    fn a_command_names_the_pack_before_the_area() {
        let areas: Vec<String> = AREAS.iter().map(|area| regex::escape(area.name)).collect();
        let upstream_form =
            Regex::new(&format!(r"(^|[\s`(*])/({}):[a-z]", areas.join("|"))).unwrap();
        let found = checks::lines_naming(library(), &upstream_form, &[], unread);
        assert!(
            found.is_empty(),
            "{AREA_COMMAND_MSG}:\n{}",
            found.join("\n")
        );
    }

    #[test]
    fn a_translation_replaces_its_upstream_page() {
        for (path, text) in files(&TRANSLATED).into_iter().filter_map(text_file) {
            if path != TRANSLATIONS {
                assert_eq!(library().pages()[path], text, "{path}");
            }
        }
    }

    #[test]
    fn every_page_a_page_names_is_shipped() {
        let named = Regex::new(&format!(r"`{NAME}/([\w./-]+)`")).unwrap();
        for (path, text) in library().pages() {
            for capture in named.captures_iter(text) {
                let target = capture[1].trim_end_matches(PATH_SEPARATOR);
                assert!(load(target).is_ok(), "{UNSHIPPED_MSG}: {path} -> {target}");
            }
        }
    }

    #[test]
    fn every_vendored_area_is_listed() {
        let vendored: BTreeSet<&str> = UPSTREAM
            .dirs()
            .filter_map(|dir| dir.path().to_str())
            .collect();
        let listed: BTreeSet<&str> = AREAS.iter().map(|area| area.name).collect();
        assert_eq!(vendored, listed, "{UNLISTED_AREA_MSG}");
    }

    #[test]
    fn each_area_index_lists_its_skills_and_their_commands() {
        for area in AREAS {
            let index = load(area.name).unwrap();
            for skill in skills_of(area.name) {
                assert!(
                    index.contains(&format!("`{NAME}/{}`", skill.name)),
                    "{MISSING_SKILL_MSG}: {}",
                    skill.name
                );
                let command = format!("`/{NAME}:{}`", skill.command());
                assert_eq!(
                    index.contains(&command),
                    !skill.model_only,
                    "{COMMANDLESS_MSG}: {command}"
                );
            }
        }
    }

    #[test]
    fn a_name_two_areas_share_stays_two_skills() {
        for area in SHARING_AREAS {
            let name = format!("{area}/{SHARED_NAME}");
            assert!(library().skill(&name).is_some(), "{name}");
            assert!(
                load(&name)
                    .unwrap()
                    .contains(&format!("{area}/skills/{SHARED_NAME}/"))
            );
        }
    }

    #[test]
    fn the_index_names_every_area() {
        let index = index();
        for area in AREAS {
            assert!(
                index.contains(&format!("`{NAME}/{}`", area.name)),
                "{}",
                area.name
            );
        }
    }

    #[test]
    fn an_area_address_loads_the_area_index() {
        assert!(load(SALES).unwrap().contains(CALL_PREP_COMMAND));
        assert!(
            load(&format!("/{SALES}/README.md"))
                .unwrap()
                .starts_with("Page")
        );
    }
}
