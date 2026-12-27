use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use caudra_config::SkillPacks;
use caudra_config::spaces::SpaceContext;
use caudra_storage::hub_managed::{self, HUB_SCOPE};
use caudra_storage::paths;
use serde::Deserialize;
use tracing::{debug, warn};

use crate::library::LibraryRoots;
use crate::permissions::{PermissionPolicyError, readable};

/// Tier lists, highest priority first. The first directory that exists is the
/// only one read, so a Caudra directory shuts out the compatibility ones.
pub(crate) const PROJECT_COMMAND_DIRS: &[&str] =
    &[".caudra/commands", ".claude/commands", ".opencode/commands"];
pub(crate) const GLOBAL_THIRD_PARTY_COMMAND_DIRS: &[&str] =
    &[".claude/commands", ".config/opencode/commands"];
pub(crate) const COMMANDS_SUBDIR: &str = "commands";
pub(crate) const ARGUMENTS_PLACEHOLDER: &str = "$ARGUMENTS";
const BUILTIN_SOURCE: &str = "builtin";

#[derive(Debug, Default, Deserialize)]
struct Frontmatter {
    name: Option<String>,
    description: Option<String>,
    #[serde(rename = "argument-hint")]
    argument_hint: Option<String>,
}

pub(crate) fn find_project_ancestor_dirs(cwd: &Path) -> impl Iterator<Item = PathBuf> {
    let mut current = Some(cwd.to_path_buf());

    std::iter::from_fn(move || {
        let dir = current.take()?;
        if !dir.join(".git").exists() {
            current = dir.parent().map(Path::to_path_buf);
        }
        Some(dir)
    })
}

fn parse_frontmatter(content: &str) -> (Frontmatter, &str) {
    let content = content.trim_start();

    let Some(rest) = content.strip_prefix("---") else {
        return (Frontmatter::default(), content);
    };

    let Some(end) = rest.find("\n---") else {
        return (Frontmatter::default(), content);
    };

    let yaml = &rest[1..end + 1];
    let body = rest[end + 4..].trim();

    let fm = serde_yaml::from_str(yaml).unwrap_or_default();
    (fm, body)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommandScope {
    Project,
    User,
    /// Shipped with Caudra under its own `/<scope>:` prefix, such as `/pstack:`.
    Builtin(&'static str),
    /// Assigned by the hub this node links to, under `/hub:`.
    Hub,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CustomCommand {
    pub name: String,
    pub description: String,
    pub content: String,
    pub scope: CommandScope,
    pub accepts_args: bool,
    /// What the frontmatter says the arguments are, such as `<file>`.
    pub argument_hint: Option<String>,
    /// The file this came from, so a shadowed or missing command can be traced
    /// to a directory rather than guessed at.
    pub source: CommandSource,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommandSource {
    Local(PathBuf),
    Builtin,
}

impl std::fmt::Display for CommandSource {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Local(path) => path.display().fmt(formatter),
            Self::Builtin => formatter.write_str(BUILTIN_SOURCE),
        }
    }
}

impl CustomCommand {
    pub fn display_name(&self) -> String {
        let prefix = match self.scope {
            CommandScope::Project => "project",
            CommandScope::User => "user",
            CommandScope::Builtin(scope) => scope,
            CommandScope::Hub => HUB_SCOPE,
        };
        format!("/{prefix}:{}", self.name)
    }

    pub fn has_args(&self) -> bool {
        self.accepts_args
    }

    /// The prompt it stands for. Empty `args` leave no trailing space or blank
    /// line behind the placeholder. One from a project folder is refused while
    /// the agents of `space` that work in `cwd` may not read it.
    pub fn render(
        &self,
        args: &str,
        space: &SpaceContext,
        cwd: &Path,
    ) -> Result<String, PermissionPolicyError> {
        if let (CommandScope::Project, CommandSource::Local(path)) = (&self.scope, &self.source) {
            readable(space, cwd)(path)?;
        }
        Ok(self
            .content
            .replace(ARGUMENTS_PLACEHOLDER, args)
            .trim_end()
            .to_owned())
    }
}

/// `packs` is `builtin_skills.packs()` from the caller's config.
pub fn discover_commands(cwd: &Path, packs: &SkillPacks) -> Vec<CustomCommand> {
    discover_commands_in(cwd, packs, &LibraryRoots::discover())
}

/// The commands of `cwd`'s project and of the user's and the hub's directories
/// in `roots`. Hub and builtin commands follow the discovered ones: their own
/// prefix keeps them apart, so a user command of the same name never shadows
/// one.
pub fn discover_commands_in(
    cwd: &Path,
    packs: &SkillPacks,
    roots: &LibraryRoots,
) -> Vec<CustomCommand> {
    let mut commands = discover_commands_inner(cwd, roots.home.as_deref(), roots.config.as_deref());
    if let Some(hub) = &roots.hub {
        commands.extend(hub_commands(hub));
    }
    commands.extend(crate::skill_pack::all_commands(packs));
    commands
}

/// The `/hub:` commands in the hub-managed root `hub`, sorted by name.
pub fn hub_commands(hub: &Path) -> Vec<CustomCommand> {
    let mut commands = HashMap::new();
    scan_command_dir(
        &hub.join(hub_managed::COMMANDS_DIR),
        CommandScope::Hub,
        &mut commands,
    );
    let mut result: Vec<_> = commands.into_values().collect();
    result.sort_by(|a, b| a.name.cmp(&b.name));
    result
}

/// The user's command tier group, the Caudra directory first.
pub(crate) fn global_command_dirs(config: Option<&Path>, home: Option<&Path>) -> Vec<PathBuf> {
    paths::user_config_dir(config, COMMANDS_SUBDIR)
        .into_iter()
        .chain(home.iter().flat_map(|home| {
            GLOBAL_THIRD_PARTY_COMMAND_DIRS
                .iter()
                .map(|rel| home.join(rel))
        }))
        .collect()
}

/// What the frontmatter of a command names and says of it.
pub struct CommandSummary {
    /// The name the loader lists it under instead of its file's.
    pub name: Option<String>,
    pub description: String,
}

/// The summary of the command `content` holds, `None` when it has no body,
/// which the loader skips.
pub fn command_summary(content: &str) -> Option<CommandSummary> {
    let (frontmatter, body) = parse_frontmatter(content);
    (!body.is_empty()).then(|| CommandSummary {
        name: frontmatter.name,
        description: frontmatter.description.unwrap_or_default(),
    })
}

/// One tier group: the first directory that exists is the only one read.
fn first_existing(candidates: impl IntoIterator<Item = PathBuf>) -> Option<PathBuf> {
    candidates.into_iter().find(|dir| dir.is_dir())
}

fn discover_commands_inner(
    cwd: &Path,
    home: Option<&Path>,
    xdg_config: Option<&Path>,
) -> Vec<CustomCommand> {
    let mut commands: HashMap<String, CustomCommand> = HashMap::new();
    let mut scanned: Vec<PathBuf> = Vec::new();

    if let Some(dir) = first_existing(global_command_dirs(xdg_config, home)) {
        scan_command_dir(&dir, CommandScope::User, &mut commands);
        scanned.push(dir);
    }

    for ancestor in find_project_ancestor_dirs(cwd) {
        let level = PROJECT_COMMAND_DIRS.iter().map(|rel| ancestor.join(rel));
        if let Some(dir) = first_existing(level) {
            scan_command_dir(&dir, CommandScope::Project, &mut commands);
            scanned.push(dir);
        }
    }

    let mut result: Vec<_> = commands.into_values().collect();
    result.sort_by(|a, b| a.name.cmp(&b.name));
    debug!(count = result.len(), dirs = ?scanned, "commands discovered");
    result
}

fn scan_command_dir(
    dir: &Path,
    scope: CommandScope,
    commands: &mut HashMap<String, CustomCommand>,
) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };

    for entry in entries.flatten() {
        let path = entry.path();
        let Some(ext) = path.extension() else {
            continue;
        };
        if ext != "md" {
            continue;
        }
        if let Ok(content) = fs::read_to_string(&path)
            && let Some(cmd) = parse_command(&content, &path, scope.clone())
            && let Some(existing) = commands.insert(cmd.name.clone(), cmd)
        {
            debug!(
                command = existing.name,
                path = ?path,
                "command overridden by later priority"
            );
        }
    }
}

fn parse_command(content: &str, path: &Path, scope: CommandScope) -> Option<CustomCommand> {
    let name_from_file = path.file_stem()?.to_string_lossy().into_owned();
    let (fm, body) = parse_frontmatter(content);

    if body.is_empty() {
        let name = fm.name.as_deref().unwrap_or(&name_from_file);
        warn!(command = name, path = ?path, "command file has no content, skipping");
        return None;
    }

    let accepts_args = fm.argument_hint.is_some() || body.contains(ARGUMENTS_PLACEHOLDER);

    Some(CustomCommand {
        name: fm.name.unwrap_or(name_from_file),
        description: fm.description.unwrap_or_default(),
        content: body.to_string(),
        scope,
        accepts_args,
        argument_hint: fm.argument_hint,
        source: CommandSource::Local(path.to_path_buf()),
    })
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;

    #[test_case(
        "---\nname: review\ndescription: Code review\nargument-hint: <file>\n---\nReview $ARGUMENTS",
        "review", "Code review", true
        ; "full_frontmatter"
    )]
    #[test_case(
        "Review $ARGUMENTS",
        "test-cmd", "", true
        ; "body_placeholder_without_hint"
    )]
    #[test_case(
        "Just do things",
        "test-cmd", "", false
        ; "no_frontmatter_uses_filename"
    )]
    #[test_case(
        "---\ndescription: Quick fix\n---\nFix the code",
        "test-cmd", "Quick fix", false
        ; "no_args_placeholder"
    )]
    #[test_case(
        "---\nname: &name review\ndescription: *name\n---\nReview",
        "review", "review", false
        ; "yaml_alias"
    )]
    #[test_case(
        "---\nname: first\nname: second\ndescription: Ignored\n---\nReview",
        "test-cmd", "", false
        ; "duplicate_yaml_field_uses_defaults"
    )]
    #[test_case(
        "---\nname: [unterminated\n---\nReview",
        "test-cmd", "", false
        ; "malformed_yaml_uses_defaults"
    )]
    fn parse_command_fields(
        content: &str,
        expected_name: &str,
        expected_desc: &str,
        expected_has_args: bool,
    ) {
        let path = PathBuf::from("/fake/test-cmd.md");
        let cmd = parse_command(content, &path, CommandScope::Project).unwrap();
        assert_eq!(cmd.name, expected_name);
        assert_eq!(cmd.description, expected_desc);
        assert_eq!(cmd.has_args(), expected_has_args);
    }

    #[test]
    fn parse_command_empty_body_returns_none() {
        let path = PathBuf::from("/fake/empty.md");
        assert!(parse_command("---\nname: empty\n---\n   \n", &path, CommandScope::User).is_none());
    }

    #[test_case(CommandScope::Project, "/project:review" ; "project_scope")]
    #[test_case(CommandScope::User, "/user:review" ; "user_scope")]
    #[test_case(CommandScope::Hub, "/hub:review" ; "hub_scope")]
    fn display_name_prefix(scope: CommandScope, expected: &str) {
        let cmd = CustomCommand {
            name: "review".into(),
            description: String::new(),
            content: "body".into(),
            scope,
            accepts_args: false,
            argument_hint: None,
            source: CommandSource::Local(PathBuf::from("/fake/review.md")),
        };
        assert_eq!(cmd.display_name(), expected);
    }

    const HUB_COMMAND: &str = "/hub:review";
    const USER_COMMAND: &str = "/user:review";
    const HUB_COMMAND_TEXT: &str =
        "---\ndescription: Hub review\n---\nReview $ARGUMENTS as the hub says";
    const HUB_RENDERED: &str = "Review src/lib.rs as the hub says";
    const RENDER_ARGS: &str = "src/lib.rs";

    #[test]
    fn a_hub_command_sits_beside_the_users_own_of_the_same_name() {
        let cwd = TempDir::new().unwrap();
        let config = TempDir::new().unwrap();
        let hub = TempDir::new().unwrap();
        for (dir, text) in [
            (config.path().join(COMMANDS_SUBDIR), "Review"),
            (hub.path().join(hub_managed::COMMANDS_DIR), HUB_COMMAND_TEXT),
        ] {
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("review.md"), text).unwrap();
        }

        let mut commands = discover_commands_inner(cwd.path(), None, Some(config.path()));
        commands.extend(hub_commands(hub.path()));

        let names: Vec<_> = commands.iter().map(CustomCommand::display_name).collect();
        assert_eq!(names, [USER_COMMAND, HUB_COMMAND]);
        let hub_command = &commands[1];
        assert_eq!(hub_command.scope, CommandScope::Hub);
        let rendered = hub_command.render(RENDER_ARGS, &SpaceContext::detached(), cwd.path());
        assert_eq!(rendered.unwrap(), HUB_RENDERED);
    }

    #[test]
    fn a_missing_hub_directory_has_no_commands() {
        let hub = TempDir::new().unwrap();
        assert!(hub_commands(hub.path()).is_empty());
    }

    #[test]
    fn discover_project_overrides_global() {
        let project = TempDir::new().unwrap();
        let cmd_dir = project.path().join(".caudra/commands");
        fs::create_dir_all(&cmd_dir).unwrap();
        fs::write(
            cmd_dir.join("overlap.md"),
            "---\ndescription: Project version\n---\nProject content",
        )
        .unwrap();

        let config = TempDir::new().unwrap();
        let global_cmd_dir =
            caudra_storage::paths::user_config_dir(Some(config.path()), "commands").unwrap();
        fs::create_dir_all(&global_cmd_dir).unwrap();
        for name in ["overlap.md", "global-only.md"] {
            fs::write(
                global_cmd_dir.join(name),
                "---\ndescription: Global version\n---\nGlobal content",
            )
            .unwrap();
        }

        let commands = discover_commands_inner(project.path(), None, Some(config.path()));
        let overlap: Vec<_> = commands.iter().filter(|c| c.name == "overlap").collect();
        assert_eq!(overlap.len(), 1);
        assert_eq!(overlap[0].description, "Project version");
        assert_eq!(overlap[0].scope, CommandScope::Project);

        let global_only = commands.iter().find(|c| c.name == "global-only").unwrap();
        assert_eq!(global_only.scope, CommandScope::User);
    }

    /// The Caudra directory is a decision, not a merge: the compatibility
    /// directories beside it are never read, even for names they alone define.
    #[test]
    fn a_caudra_directory_shuts_out_the_compatibility_ones() {
        let dir = TempDir::new().unwrap();

        for (cmd_dir, filename) in [
            (".caudra/commands", "a-cmd.md"),
            (".claude/commands", "b-cmd.md"),
            (".opencode/commands", "c-cmd.md"),
        ] {
            let path = dir.path().join(cmd_dir);
            fs::create_dir_all(&path).unwrap();
            fs::write(path.join(filename), "Content").unwrap();
        }

        let commands = discover_commands_inner(dir.path(), None, None);
        let names: Vec<_> = commands.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, vec!["a-cmd"]);
    }

    #[test_case(".claude/commands" ; "claude")]
    #[test_case(".opencode/commands" ; "opencode")]
    fn a_compatibility_directory_is_read_when_it_is_the_only_one(cmd_dir: &str) {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join(cmd_dir);
        fs::create_dir_all(&path).unwrap();
        fs::write(path.join("b-cmd.md"), "Content").unwrap();

        let commands = discover_commands_inner(dir.path(), None, None);
        assert_eq!(commands.len(), 1);
        assert_eq!(commands[0].name, "b-cmd");
        assert_eq!(
            commands[0].source,
            CommandSource::Local(path.join("b-cmd.md"))
        );
    }

    /// OpenCode writes `description`, `agent`, `model` and `subtask`. The two
    /// fields Caudra shares are read and the rest are ignored, so a command
    /// written for OpenCode loads unchanged.
    #[test]
    fn an_opencode_command_keeps_the_fields_caudra_shares() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join(".opencode/commands");
        fs::create_dir_all(&path).unwrap();
        fs::write(
            path.join("test.md"),
            "---\ndescription: Run tests with coverage\nagent: build\nsubtask: true\n---\nRun the suite for $ARGUMENTS",
        )
        .unwrap();

        let commands = discover_commands_inner(dir.path(), None, None);
        assert_eq!(commands[0].name, "test");
        assert_eq!(commands[0].description, "Run tests with coverage");
        assert!(commands[0].has_args());
    }

    /// An empty `~/.config/caudra/commands` is still an answer, so the home
    /// compatibility directories below it stay unread.
    #[test]
    fn an_empty_user_config_directory_shuts_out_the_home_ones() {
        let cwd = TempDir::new().unwrap();
        let config = TempDir::new().unwrap();
        let home = TempDir::new().unwrap();

        fs::create_dir_all(
            caudra_storage::paths::user_config_dir(Some(config.path()), "commands").unwrap(),
        )
        .unwrap();
        for rel in [".claude/commands", ".config/opencode/commands"] {
            let dir = home.path().join(rel);
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("global.md"), "Content").unwrap();
        }

        let commands = discover_commands_inner(cwd.path(), Some(home.path()), Some(config.path()));
        assert!(commands.is_empty(), "{commands:?}");
    }

    #[test]
    fn the_opencode_home_directory_is_the_last_global_tier() {
        let cwd = TempDir::new().unwrap();
        let home = TempDir::new().unwrap();
        let opencode = home.path().join(".config/opencode/commands");
        fs::create_dir_all(&opencode).unwrap();
        fs::write(opencode.join("git-commit.md"), "Content").unwrap();

        let commands = discover_commands_inner(cwd.path(), Some(home.path()), None);
        assert_eq!(commands.len(), 1);
        assert_eq!(commands[0].name, "git-commit");
        assert_eq!(commands[0].scope, CommandScope::User);
    }

    /// Each ancestor is its own tier group, so a nested Caudra directory does
    /// not suppress the repository root's commands.
    #[test]
    fn project_levels_still_merge() {
        let root = TempDir::new().unwrap();
        let nested = root.path().join("nested");
        fs::create_dir_all(root.path().join(".git")).unwrap();

        for (dir, filename) in [
            (root.path().join(".claude/commands"), "root-cmd.md"),
            (nested.join(".caudra/commands"), "nested-cmd.md"),
        ] {
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join(filename), "Content").unwrap();
        }

        let commands = discover_commands_inner(&nested, None, None);
        let names: Vec<_> = commands.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, vec!["nested-cmd", "root-cmd"]);
    }

    #[test]
    fn discover_ignores_non_md_files() {
        let dir = TempDir::new().unwrap();
        let cmd_dir = dir.path().join(".caudra/commands");
        fs::create_dir_all(&cmd_dir).unwrap();
        fs::write(cmd_dir.join("valid.md"), "Content").unwrap();
        fs::write(cmd_dir.join("invalid.txt"), "Content").unwrap();

        let commands = discover_commands_inner(dir.path(), None, None);
        assert_eq!(commands.len(), 1);
        assert_eq!(commands[0].name, "valid");
    }

    #[test_case(
        "---\n: invalid: yaml: [[\n---\nBody",
        None, "Body"
        ; "invalid_yaml_falls_back"
    )]
    #[test_case(
        "---\nname: oops\nThis never closes",
        None, "---\nname: oops\nThis never closes"
        ; "no_closing_delimiter"
    )]
    #[test_case(
        "  \n---\nname: trimmed\n---\nBody",
        Some("trimmed"), "Body"
        ; "leading_whitespace"
    )]
    fn parse_frontmatter_edge_cases(input: &str, expected_name: Option<&str>, expected_body: &str) {
        let (fm, body) = parse_frontmatter(input);
        assert_eq!(fm.name.as_deref(), expected_name);
        assert_eq!(body, expected_body);
    }

    #[test]
    fn find_project_ancestor_dirs_stops_at_git() {
        let tmp = TempDir::new().unwrap();
        let deep = tmp.path().join("a/b/c");
        fs::create_dir_all(&deep).unwrap();
        fs::create_dir_all(tmp.path().join("a/.git")).unwrap();

        let dirs: Vec<_> = find_project_ancestor_dirs(&deep).collect();
        let dir_strs: Vec<_> = dirs
            .iter()
            .map(|d| d.to_string_lossy().into_owned())
            .collect();

        assert!(dir_strs.contains(&deep.to_string_lossy().into_owned()));
        assert!(dir_strs.contains(&tmp.path().join("a/b").to_string_lossy().into_owned()));
        assert!(dir_strs.contains(&tmp.path().join("a").to_string_lossy().into_owned()));
        assert!(
            !dir_strs.contains(&tmp.path().to_string_lossy().into_owned()),
            "should not traverse past .git"
        );
    }
}
