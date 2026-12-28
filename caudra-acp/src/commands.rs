use std::borrow::Cow;
use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;

use agent_client_protocol_schema::v1::{
    AvailableCommand, AvailableCommandInput, ContentBlock, Meta, UnstructuredCommandInput,
};
use caudra_agent::McpPromptInfo;
use caudra_agent::agent::COMPACT_DESCRIPTION;
use caudra_agent::command::CustomCommand;
use caudra_agent::mcp::McpHandle;
use caudra_agent::permissions::PermissionPolicyError;
use caudra_agent::session::cd::{CD_DESCRIPTION, CD_HINT};
use caudra_agent::session::control::CONTINUE_DESCRIPTION;
use caudra_agent::tools::ToolRegistry;
use caudra_agent::tools::native::skill::{self, SkillInventoryEntry};
use caudra_config::spaces::SpaceContext;
use serde_json::json;

use crate::translate::META_NAMESPACE;

pub(crate) const COMPACT_COMMAND: &str = "compact";
pub(crate) const CONTINUE_COMMAND: &str = "continue";
pub(crate) const CD_COMMAND: &str = "cd";
const COMMAND_PREFIX: char = '/';
const SKILL_HINT: &str = "optional instructions for the skill";
const CUSTOM_HINT: &str = "arguments for the command";
/// Marks a custom command in its `_meta.caudra`, which a client may also run as a side question.
const META_CUSTOM: &str = "custom";
const META_CONTINUATION: &str = "continuation";

/// The slash commands one session offers, read from what its skill tool and
/// MCP servers hold now, and the custom commands it opened with.
#[derive(Default)]
pub(crate) struct CommandCatalog {
    pub(crate) skills: Vec<SkillInventoryEntry>,
    pub(crate) prompts: Vec<McpPromptInfo>,
    pub(crate) custom: Arc<[CustomCommand]>,
}

/// A prompt that names an offered command, and what it asked of it.
pub(crate) enum Invocation<'a> {
    Compact,
    Continue,
    Skill(&'a str),
    McpPrompt {
        prompt: &'a McpPromptInfo,
        args: &'a str,
    },
    Custom {
        command: &'a CustomCommand,
        args: &'a str,
    },
}

enum Command<'a> {
    Compact,
    Continue,
    Cd,
    Skill(&'a SkillInventoryEntry),
    McpPrompt(&'a McpPromptInfo),
    Custom(&'a CustomCommand),
}

impl Command<'_> {
    fn description(&self) -> &str {
        match self {
            Self::Compact => COMPACT_DESCRIPTION,
            Self::Continue => CONTINUE_DESCRIPTION,
            Self::Cd => CD_DESCRIPTION,
            Self::Skill(skill) => &skill.description,
            Self::McpPrompt(prompt) => &prompt.description,
            Self::Custom(command) => &command.description,
        }
    }

    fn meta(&self) -> Option<Meta> {
        let marker = match self {
            Self::Continue => META_CONTINUATION,
            Self::Custom(_) => META_CUSTOM,
            Self::Compact | Self::Cd | Self::Skill(_) | Self::McpPrompt(_) => return None,
        };
        Some(Meta::from_iter([(
            META_NAMESPACE.to_owned(),
            json!({ marker: true }),
        )]))
    }

    fn hint(&self) -> Option<String> {
        match self {
            Self::Compact | Self::Continue => None,
            Self::Cd => Some(CD_HINT.to_owned()),
            Self::Skill(_) => Some(SKILL_HINT.to_owned()),
            Self::Custom(command) => command
                .argument_hint
                .clone()
                .or_else(|| command.accepts_args.then(|| CUSTOM_HINT.to_owned())),
            Self::McpPrompt(prompt) => (!prompt.arguments.is_empty()).then(|| {
                prompt
                    .arguments
                    .iter()
                    .map(|arg| {
                        if arg.required {
                            format!("<{}>", arg.name)
                        } else {
                            format!("[{}]", arg.name)
                        }
                    })
                    .collect::<Vec<_>>()
                    .join(" ")
            }),
        }
    }
}

impl CommandCatalog {
    pub(crate) fn of(
        registry: &ToolRegistry,
        space: &SpaceContext,
        cwd: &Path,
        mcp: Option<&McpHandle>,
        custom: Arc<[CustomCommand]>,
    ) -> Self {
        Self {
            skills: skill::allowed(registry, space, cwd),
            prompts: mcp
                .map(|mcp| mcp.reader().load().prompts.clone())
                .unwrap_or_default(),
            custom,
        }
    }

    /// Every command once, a built-in before a skill before an MCP prompt
    /// before a custom command when two share a name. `/cd` only for a client
    /// that `follows_moves`, since a move holds every client off the session
    /// until it loads the session again.
    fn entries(&self, follows_moves: bool) -> Vec<(Cow<'_, str>, Command<'_>)> {
        let skills = self
            .skills
            .iter()
            .map(|skill| (Cow::Borrowed(skill.name.as_str()), Command::Skill(skill)));
        let prompts = self.prompts.iter().map(|prompt| {
            (
                Cow::Borrowed(prompt.display_name.as_str()),
                Command::McpPrompt(prompt),
            )
        });
        let custom = self
            .custom
            .iter()
            .map(|command| (Cow::Owned(custom_name(command)), Command::Custom(command)));
        let cd = follows_moves.then_some((Cow::Borrowed(CD_COMMAND), Command::Cd));
        let mut seen = HashSet::new();
        [
            (Cow::Borrowed(COMPACT_COMMAND), Command::Compact),
            (Cow::Borrowed(CONTINUE_COMMAND), Command::Continue),
        ]
        .into_iter()
        .chain(cd)
        .chain(skills)
        .chain(prompts)
        .chain(custom)
        .filter(|(name, _)| seen.insert(name.clone()))
        .collect()
    }

    pub(crate) fn commands(&self, follows_moves: bool) -> Vec<AvailableCommand> {
        self.entries(follows_moves)
            .into_iter()
            .map(|(name, command)| {
                let input = command.hint().map(|hint| {
                    AvailableCommandInput::Unstructured(UnstructuredCommandInput::new(hint))
                });
                AvailableCommand::new(name, command.description())
                    .input(input)
                    .meta(command.meta())
            })
            .collect()
    }

    /// `None` for text that names no offered command, which goes to the
    /// model as typed. A `/cd` that moves the session never gets here: see [`cd_args`].
    pub(crate) fn route<'a>(&'a self, text: &'a str) -> Option<Invocation<'a>> {
        let (name, args) = parse_command(text)?;
        let (_, command) = self
            .entries(false)
            .into_iter()
            .find(|(offered, _)| *offered == name)?;
        Some(match command {
            Command::Compact => Invocation::Compact,
            Command::Continue => Invocation::Continue,
            Command::Cd => return None,
            Command::Skill(skill) => Invocation::Skill(&skill.name),
            Command::McpPrompt(prompt) => Invocation::McpPrompt { prompt, args },
            Command::Custom(command) => Invocation::Custom { command, args },
        })
    }
}

/// What follows `/cd` in a prompt that is the command alone, as one text block. A built-in
/// shadows every other command by its name, so no catalog is needed to tell.
pub(crate) fn cd_args(blocks: &[ContentBlock]) -> Option<&str> {
    let [ContentBlock::Text(text)] = blocks else {
        return None;
    };
    parse_command(&text.text).and_then(|(name, args)| (name == CD_COMMAND).then_some(args))
}

/// The text a side question runs for `text` that names one of `custom`, as the TUI's `/btw`
/// asks it; `None` for any other text, which is asked as typed.
pub(crate) fn custom_question(
    custom: &[CustomCommand],
    text: &str,
    space: &SpaceContext,
    cwd: &Path,
) -> Result<Option<String>, PermissionPolicyError> {
    let Some((name, args)) = parse_command(text) else {
        return Ok(None);
    };
    custom
        .iter()
        .find(|command| custom_name(command) == name)
        .map(|command| command.render(args, space, cwd))
        .transpose()
}

/// A custom command's name as a client lists it, without the slash.
fn custom_name(command: &CustomCommand) -> String {
    command.display_name().split_off(COMMAND_PREFIX.len_utf8())
}

/// Splits `/name args` into the name and the trimmed rest.
fn parse_command(text: &str) -> Option<(&str, &str)> {
    let rest = text.strip_prefix(COMMAND_PREFIX)?;
    let (name, args) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
    (!name.is_empty()).then_some((name, args.trim()))
}

#[cfg(test)]
mod tests {
    use agent_client_protocol_schema::v1::{AvailableCommandsUpdate, SessionUpdate, TextContent};
    use caudra_agent::McpPromptArg;
    use caudra_agent::command::CommandScope;
    use caudra_agent::tools::native::skill::SkillScope;
    use serde_json::{Value, json};
    use test_case::test_case;

    use super::*;
    use crate::test_support::{
        CUSTOM_ARGS, CUSTOM_COMMAND_NAME, CUSTOM_DESCRIPTION, CUSTOM_RENDERED, chat_fixture,
        custom_command,
    };

    const SKILL: &str = "review";
    const SKILL_DESCRIPTION: &str = "Review a change";
    const PROMPT: &str = "server:summarize";
    const PROMPT_DESCRIPTION: &str = "Summarize text";
    const REQUIRED_ARG: &str = "text";
    const OPTIONAL_ARG: &str = "style";
    const ARGS: &str = "src/lib.rs and more";
    const UNKNOWN: &str = "unknown";
    const SKILL_KIND: &str = "skill";
    const PROMPT_KIND: &str = "prompt";
    const CUSTOM_KIND: &str = "custom";
    /// The prefix [`PROMPT`] runs under, which a custom command of a pack by that name shares.
    const PROMPT_SERVER: &str = "server";
    const PROMPT_COMMAND: &str = "summarize";

    /// A pack's custom command that [`PROMPT`] shadows.
    fn shadowed() -> CustomCommand {
        CustomCommand {
            name: PROMPT_COMMAND.into(),
            scope: CommandScope::Builtin(PROMPT_SERVER),
            ..custom_command()
        }
    }

    fn skill(name: &str) -> SkillInventoryEntry {
        SkillInventoryEntry {
            name: name.into(),
            description: SKILL_DESCRIPTION.into(),
            location: String::new(),
            scope: SkillScope::Project,
        }
    }

    fn prompt(name: &str) -> McpPromptInfo {
        McpPromptInfo {
            display_name: name.into(),
            qualified_name: name.into(),
            description: PROMPT_DESCRIPTION.into(),
            arguments: [(REQUIRED_ARG, true), (OPTIONAL_ARG, false)]
                .into_iter()
                .map(|(name, required)| McpPromptArg {
                    name: name.into(),
                    description: String::new(),
                    required,
                })
                .collect(),
            completions: false,
        }
    }

    fn catalog() -> CommandCatalog {
        CommandCatalog {
            skills: vec![
                skill(SKILL),
                skill(COMPACT_COMMAND),
                skill(CONTINUE_COMMAND),
                skill(CD_COMMAND),
            ],
            prompts: vec![prompt(PROMPT), prompt(SKILL)],
            custom: Arc::from([custom_command(), shadowed()]),
        }
    }

    #[test]
    fn commands_list_each_name_once_with_its_input_hint() {
        let listed = serde_json::to_value(catalog().commands(true)).unwrap();
        assert_eq!(
            listed,
            json!([
                {"name": COMPACT_COMMAND, "description": COMPACT_DESCRIPTION},
                {
                    "name": CONTINUE_COMMAND,
                    "description": CONTINUE_DESCRIPTION,
                    "_meta": {META_NAMESPACE: {META_CONTINUATION: true}},
                },
                {"name": CD_COMMAND, "description": CD_DESCRIPTION, "input": {"hint": CD_HINT}},
                {"name": SKILL, "description": SKILL_DESCRIPTION, "input": {"hint": SKILL_HINT}},
                {
                    "name": PROMPT,
                    "description": PROMPT_DESCRIPTION,
                    "input": {"hint": format!("<{REQUIRED_ARG}> [{OPTIONAL_ARG}]")},
                },
                {
                    "name": CUSTOM_COMMAND_NAME,
                    "description": CUSTOM_DESCRIPTION,
                    "input": {"hint": CUSTOM_HINT},
                    "_meta": {META_NAMESPACE: {META_CUSTOM: true}},
                },
            ])
        );
    }

    #[test_case(true, &[COMPACT_COMMAND, CONTINUE_COMMAND, CD_COMMAND] ; "to_a_client_that_follows_moves")]
    #[test_case(false, &[COMPACT_COMMAND, CONTINUE_COMMAND] ; "to_any_other_client")]
    fn an_empty_catalog_still_offers_the_built_ins(follows_moves: bool, expected: &[&str]) {
        let listed =
            serde_json::to_value(CommandCatalog::default().commands(follows_moves)).unwrap();
        let names: Vec<&Value> = listed
            .as_array()
            .unwrap()
            .iter()
            .map(|command| &command["name"])
            .collect();
        assert_eq!(names, expected);
    }

    #[test]
    fn a_skill_named_cd_is_offered_to_a_client_that_does_not_follow_moves() {
        let listed = catalog().commands(false);
        let cd = listed
            .iter()
            .find(|command| command.name == CD_COMMAND)
            .unwrap();
        assert_eq!(cd.description, SKILL_DESCRIPTION);
    }

    #[test_case(format!("/{COMPACT_COMMAND}"), Some(COMPACT_COMMAND.to_owned()) ; "compact")]
    #[test_case(format!("/{COMPACT_COMMAND} {ARGS}"), Some(COMPACT_COMMAND.to_owned()) ; "compact_ignores_arguments")]
    #[test_case(format!("/{CONTINUE_COMMAND}"), Some(CONTINUE_COMMAND.to_owned()) ; "continue_wins_over_a_skill")]
    #[test_case(format!("/{CONTINUE_COMMAND} {ARGS}"), Some(CONTINUE_COMMAND.to_owned()) ; "continue_ignores_arguments")]
    #[test_case(format!("/{CD_COMMAND} {ARGS}"), Some(format!("{SKILL_KIND} {CD_COMMAND}")) ; "cd_runs_a_skill_of_its_name")]
    #[test_case(format!("/{SKILL} {ARGS}"), Some(format!("{SKILL_KIND} {SKILL}")) ; "skill_wins_over_prompt")]
    #[test_case(format!("/{PROMPT}  {ARGS} "), Some(format!("{PROMPT_KIND} {PROMPT} {ARGS}")) ; "mcp_prompt_with_args")]
    #[test_case(format!("/{CUSTOM_COMMAND_NAME} {CUSTOM_ARGS}"), Some(format!("{CUSTOM_KIND} {CUSTOM_RENDERED}")) ; "custom_command_runs_its_text")]
    #[test_case(format!("/{UNKNOWN} {ARGS}"), None ; "unknown_command_is_plain_text")]
    #[test_case(COMPACT_COMMAND.to_owned(), None ; "no_slash")]
    #[test_case(format!("/ {COMPACT_COMMAND}"), None ; "empty_name")]
    #[test_case(format!(" /{COMPACT_COMMAND}"), None ; "slash_not_first")]
    fn prompts_route_to_the_command_they_name(text: String, expected: Option<String>) {
        let catalog = catalog();
        let routed = catalog.route(&text).map(|invocation| match invocation {
            Invocation::Compact => COMPACT_COMMAND.to_owned(),
            Invocation::Continue => CONTINUE_COMMAND.to_owned(),
            Invocation::Skill(name) => format!("{SKILL_KIND} {name}"),
            Invocation::McpPrompt { prompt, args } => {
                format!("{PROMPT_KIND} {} {args}", prompt.display_name)
            }
            Invocation::Custom { command, args } => {
                let text = command.render(args, &SpaceContext::detached(), Path::new(""));
                format!("{CUSTOM_KIND} {}", text.unwrap())
            }
        });
        assert_eq!(routed, expected);
    }

    #[test_case(vec![text(&format!("/{CD_COMMAND}  {ARGS} "))], Some(ARGS) ; "with_a_path")]
    #[test_case(vec![text(&format!("/{CD_COMMAND}"))], Some("") ; "bare")]
    #[test_case(vec![text(&format!("/{CD_COMMAND}x"))], None ; "another_name")]
    #[test_case(vec![text(&format!(" /{CD_COMMAND}"))], None ; "slash_not_first")]
    #[test_case(vec![text(&format!("/{CD_COMMAND}")), text(ARGS)] , None ; "more_than_one_block")]
    fn cd_args_reads_a_prompt_that_is_cd_alone(blocks: Vec<ContentBlock>, expected: Option<&str>) {
        assert_eq!(cd_args(&blocks), expected);
    }

    fn text(text: &str) -> ContentBlock {
        ContentBlock::Text(TextContent::new(text))
    }

    #[test_case(format!("/{CUSTOM_COMMAND_NAME} {CUSTOM_ARGS}"), Some(CUSTOM_RENDERED) ; "custom_command")]
    #[test_case(format!("/{COMPACT_COMMAND}"), None ; "session_command")]
    #[test_case(CUSTOM_COMMAND_NAME.to_owned(), None ; "no_slash")]
    fn a_side_question_runs_only_a_custom_commands_text(text: String, expected: Option<&str>) {
        let space = SpaceContext::detached();
        let asked = custom_question(&[custom_command()], &text, &space, Path::new(""));
        assert_eq!(asked.unwrap().as_deref(), expected);
    }

    #[test]
    fn a_custom_command_is_listed_as_the_web_client_reads_it() {
        let catalog = CommandCatalog {
            custom: Arc::from([custom_command()]),
            ..CommandCatalog::default()
        };
        let update = SessionUpdate::AvailableCommandsUpdate(AvailableCommandsUpdate::new(
            catalog.commands(true),
        ));
        chat_fixture("available-commands-custom", &json!(update));
    }
}
