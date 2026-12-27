//! `skill`: load a named instruction set on demand.
//!
//! Skills are `SKILL.md` files with YAML frontmatter, discovered in the config
//! directory, the user's home, and every project ancestor up to the repository
//! root. Each of those places is a tier list: the first directory that exists
//! wins outright, and the compatibility directories below it are never read.
//! The skills a hub assigned this node load from the state directory as
//! `hub:<name>`, beside the node's own rather than in place of them. Only the
//! names and descriptions go in the tool description; the body is paid for
//! when the model asks for it.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};

use arc_swap::{ArcSwap, ArcSwapOption};
use caudra_config::ModelPolicy;
use caudra_config::limits::LimitPart;
use caudra_config::spaces::SpaceContext;
use caudra_storage::hub_managed::{self, HUB_SCOPE, HUB_SCOPE_PREFIX, hub_name};
use caudra_terminal_host::skill::SkillSource;
use serde_json::Value;

use crate::library::LibraryRoots;
use crate::permissions::readable;
use crate::tools::registry::{
    ExecFuture, HeaderFuture, HeaderResult, ParseError, RegisteredTool, Tool, ToolError,
    ToolExecResult, ToolFailure, ToolInvocation, ToolRegistry,
};
use crate::tools::schema::{ParamKind, ParamSchema, Property, to_json_schema, validate};
use crate::tools::{DescriptionContext, SKILL_TOOL_NAME, ToolContext, relative_path};
use crate::types::{SkillOutput, ToolOutput};

#[cfg(test)]
pub(crate) mod snippets;

pub const DESCRIPTION: &str =
    "Load a skill that provides instructions and workflows for specific tasks.";

pub const SKILL_FILE: &str = "SKILL.md";
const NOT_FOUND: &str = "skill not found: ";
const NO_SKILLS: &str = "No skills available.";
pub(crate) const SKILLS_SUBDIR: &str = "skills";
const ADDRESS_SEPARATORS: [char; 2] = ['/', '?'];
/// What separates a builtin skill's name from one of its pages in the page's address.
pub(crate) const PAGE_PREFIX: char = ADDRESS_SEPARATORS[0];
const NAME_FIELD: &str = "name";
const DESCRIPTION_FIELD: &str = "description";
/// Starts the name of a directory no scan reads, such as one a writer stages
/// a skill in before swapping it into place.
const HIDDEN_PREFIX: char = '.';

/// Tier lists, highest priority first. The first directory that exists is the
/// only one read, so a Caudra directory shuts out the compatibility ones.
pub(crate) const PROJECT_SKILL_DIRS: &[&str] = &[
    ".caudra/skills",
    ".claude/skills",
    ".opencode/skills",
    ".agents/skills",
];
pub(crate) const GLOBAL_SKILL_DIRS: &[&str] = &[
    ".claude/skills",
    ".config/opencode/skills",
    ".agents/skills",
];

static NAME_PARAM: ParamSchema = ParamSchema::Primitive {
    kind: ParamKind::String,
    description: "Name of the skill to load",
};
static PROPERTIES: &[Property] = &[("name", &NAME_PARAM, true, &[])];
static SCHEMA: ParamSchema = ParamSchema::Object {
    properties: PROPERTIES,
    description: "",
    reject_unknown: false,
};

/// Resolves an address under a builtin skill, given everything from its `/` or
/// `?` on, so `caudra-docs/tools#shell` arrives as `/tools#shell`.
pub type PageLoader = Box<dyn Fn(&str, &SkillServe) -> Result<String, String> + Send + Sync>;

/// A builtin's body, and the file it spilled a reference to, if any.
pub type SkillResolver = Box<dyn Fn(&SkillServe) -> (String, Option<PathBuf>) + Send + Sync>;

/// What a builtin may tailor its text to: the session that loads it.
pub struct SkillServe {
    pub model_policy: Arc<ModelPolicy>,
    pub task_model_choice: bool,
    /// The session's directory, which a skill file's location is named from.
    pub root: PathBuf,
    /// The space whose limits hold, `None` when the user looks at a skill.
    pub space: Option<SpaceContext>,
}

impl SkillServe {
    fn of(ctx: &ToolContext) -> Self {
        Self {
            model_policy: Arc::clone(&ctx.model_policy),
            task_model_choice: ctx.config.task_model_choice,
            root: ctx.permissions.project_cwd(),
            space: Some(ctx.space.clone()),
        }
    }

    #[cfg(test)]
    pub(crate) fn unrestricted() -> Self {
        Self {
            model_policy: Arc::new(ModelPolicy::default()),
            task_model_choice: true,
            root: PathBuf::new(),
            space: None,
        }
    }
}

/// A skill Caudra ships rather than discovers. `caudra-lua` installs the
/// plugin-authoring skill here at startup: it is generated from the live Lua
/// API docs, which only that crate can render, and `caudra-agent` must not
/// depend on it.
pub struct BuiltinSkill {
    pub name: String,
    pub description: String,
    /// Deferred because resolving may write the reference to disk, which is
    /// wasted work for every session that never loads the skill.
    pub resolve: SkillResolver,
    /// Addresses such as `<name>/<page>` or `<name>?<terms>`. They stay out of
    /// the catalog, so they cost nothing until the skill body names them.
    pub pages: Option<PageLoader>,
}

impl BuiltinSkill {
    /// The skill `text` holds, named and described by its frontmatter, with `pages` loading as
    /// `<name>/<page>`. `fallback_name` names it when the frontmatter does not.
    pub(crate) fn paged(
        text: &str,
        fallback_name: &str,
        pages: Vec<(&'static str, &'static str)>,
    ) -> Self {
        let (frontmatter, body) = parse_frontmatter(text);
        let name = frontmatter
            .get(NAME_FIELD)
            .cloned()
            .unwrap_or_else(|| fallback_name.to_owned());
        let addresses = pages
            .iter()
            .map(|(page, _)| format!("`{name}{PAGE_PREFIX}{page}`"))
            .collect::<Vec<_>>()
            .join(", ");
        let skill_name = name.clone();
        Self {
            description: frontmatter
                .get(DESCRIPTION_FIELD)
                .cloned()
                .unwrap_or_default(),
            resolve: Box::new(move |_| (body.clone(), None)),
            pages: Some(Box::new(move |address, _| {
                address
                    .strip_prefix(PAGE_PREFIX)
                    .and_then(|wanted| pages.iter().find(|(page, _)| *page == wanted))
                    .map(|(_, text)| (*text).to_owned())
                    .ok_or_else(|| {
                        format!("`{skill_name}{address}` is not a page of this skill. Its pages are {addresses}.")
                    })
            })),
            name,
        }
    }
}

/// Empty until something installs one, which is exactly how
/// `plugins.skill.plugin_dev = false` turns a builtin skill off.
static BUILTINS: LazyLock<ArcSwap<Vec<Arc<BuiltinSkill>>>> =
    LazyLock::new(|| ArcSwap::from_pointee(Vec::new()));

/// Installing a name twice replaces the earlier skill.
pub fn install_builtin_skill(skill: BuiltinSkill) {
    let skill = Arc::new(skill);
    BUILTINS.rcu(|installed| {
        let mut next: Vec<Arc<BuiltinSkill>> = installed
            .iter()
            .filter(|existing| existing.name != skill.name)
            .cloned()
            .collect();
        next.push(Arc::clone(&skill));
        next
    });
}

/// How a settings reload turns a builtin back off.
pub fn remove_builtin_skill(name: &str) {
    BUILTINS.rcu(|installed| {
        installed
            .iter()
            .filter(|existing| existing.name != name)
            .cloned()
            .collect::<Vec<_>>()
    });
}

fn installed_builtins() -> Arc<Vec<Arc<BuiltinSkill>>> {
    BUILTINS.load_full()
}

/// The names of the builtin skills this process offers now, its skill packs
/// among them, sorted.
pub fn builtin_skill_names() -> Vec<String> {
    let mut names: Vec<String> = installed_builtins()
        .iter()
        .map(|skill| skill.name.clone())
        .collect();
    names.sort();
    names
}

/// Where a skill or a search directory came from, so a report can say why one
/// name won and another was never read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkillScope {
    Builtin,
    User,
    Project,
    /// Assigned by the hub this node links to, and named `hub:<name>`.
    Hub,
}

impl SkillScope {
    pub fn label(self) -> &'static str {
        match self {
            Self::Builtin => "builtin",
            Self::User => "user",
            Self::Project => "project",
            Self::Hub => HUB_SCOPE,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkillDirState {
    /// Exists and is scanned.
    Selected,
    /// A higher tier in the same group won, so this one is never read.
    Superseded,
    /// Nothing here, and no higher tier claimed the group.
    Missing,
}

impl SkillDirState {
    pub fn label(self) -> &'static str {
        match self {
            Self::Selected => "selected",
            Self::Superseded => "superseded",
            Self::Missing => "missing",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillDirCandidate {
    pub path: PathBuf,
    pub scope: SkillScope,
    pub state: SkillDirState,
}

impl SkillDirCandidate {
    fn is_selected(&self) -> bool {
        self.state == SkillDirState::Selected
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillInventoryEntry {
    pub name: String,
    pub description: String,
    /// The `SKILL.md` path, or `builtin:<name>` for a skill Caudra ships.
    pub location: String,
    pub scope: SkillScope,
}

type Locate = Box<dyn Fn() -> Vec<SkillDirCandidate> + Send + Sync>;

/// One scan: where it looked and what it found there.
struct Scanned {
    dirs: Vec<SkillDirCandidate>,
    skills: Vec<SkillInventoryEntry>,
}

impl Scanned {
    fn of(dirs: Vec<SkillDirCandidate>, may_read: impl Fn(&Path) -> bool) -> Arc<Self> {
        let skills = discover(&dirs, &installed_builtins(), may_read)
            .into_values()
            .collect();
        Arc::new(Self { dirs, skills })
    }
}

pub struct SkillTool {
    /// Run again on every scan, so a skills directory created since is read.
    locate: Locate,
    /// Scanned on first use, not at registration: tools register before the
    /// config that decides whether the builtin skill exists. Kept until
    /// [`refresh`], so a list only changes when the disk is known to have.
    scanned: ArcSwapOption<Scanned>,
}

impl SkillTool {
    /// Project skills come from `project`, the session's directory, and its
    /// ancestors, never from wherever this process runs.
    pub fn in_project(project: &Path) -> Self {
        let project = project.to_path_buf();
        Self::new(move || skill_dirs(&project, &LibraryRoots::discover()))
    }

    /// [`Self::in_project`], with the user's and the hub's skills read under
    /// `roots`.
    pub fn in_project_within(project: &Path, roots: LibraryRoots) -> Self {
        let project = project.to_path_buf();
        Self::new(move || skill_dirs(&project, &roots))
    }

    /// Only the user's own skills, for a registry bound to no project.
    pub fn global() -> Self {
        Self::new(|| global_skill_dirs(&LibraryRoots::discover()))
    }

    fn new(locate: impl Fn() -> Vec<SkillDirCandidate> + Send + Sync + 'static) -> Self {
        Self {
            locate: Box::new(locate),
            scanned: ArcSwapOption::empty(),
        }
    }

    fn scanned(&self) -> Arc<Scanned> {
        if let Some(scanned) = self.scanned.load_full() {
            return scanned;
        }
        let scanned = Scanned::of((self.locate)(), |_| true);
        let previous = self
            .scanned
            .compare_and_swap(&None::<Arc<Scanned>>, Some(Arc::clone(&scanned)));
        (*previous).clone().unwrap_or(scanned)
    }

    fn dirs(&self) -> Vec<SkillDirCandidate> {
        self.scanned().dirs.clone()
    }

    pub fn inventory(&self) -> Vec<SkillInventoryEntry> {
        self.scanned().skills.clone()
    }

    /// What the agents of `space` in `cwd` find. A project skill they may not read hides none of
    /// its name that they may.
    fn open_to(&self, space: &SpaceContext, cwd: &Path) -> Arc<Scanned> {
        let scanned = self.scanned();
        let may_read = readable(space, cwd);
        let may_read = |path: &Path| may_read(path).is_ok();
        let open = scanned.skills.iter().all(|skill| {
            skill.scope != SkillScope::Project || may_read(Path::new(&skill.location))
        });
        match open {
            true => scanned,
            false => Scanned::of(scanned.dirs.clone(), may_read),
        }
    }

    /// Drops the scan, so the next use reads the disk again.
    pub fn refresh(&self) {
        self.scanned.store(None);
    }
}

pub fn inventory(registry: &ToolRegistry) -> Vec<SkillInventoryEntry> {
    registry
        .get(SKILL_TOOL_NAME)
        .and_then(|registered| {
            registered
                .downcast_ref::<SkillTool>()
                .map(SkillTool::inventory)
        })
        .unwrap_or_default()
}

/// The skills that the agents of `space` in `cwd` may load.
pub fn allowed(
    registry: &ToolRegistry,
    space: &SpaceContext,
    cwd: &Path,
) -> Vec<SkillInventoryEntry> {
    let shown = space.shown();
    registry
        .get(SKILL_TOOL_NAME)
        .and_then(|registered| {
            let found = registered.downcast_ref::<SkillTool>()?.open_to(space, cwd);
            let mut skills = found.skills.clone();
            skills.retain(|skill| shown.limits().allows(LimitPart::Skill, &skill.name));
            Some(skills)
        })
        .unwrap_or_default()
}

/// Makes `registry`'s skill tool read the disk again on its next use. The
/// description a conversation already declared stays put; the difference
/// reaches the model as a configuration notice.
pub fn refresh(registry: &ToolRegistry) {
    if let Some(registered) = registry.get(SKILL_TOOL_NAME)
        && let Some(tool) = registered.downcast_ref::<SkillTool>()
    {
        tool.refresh();
    }
}

/// Every candidate directory with the state precedence gave it, so `/skills`
/// and `caudra skills` can show what was skipped rather than leaving a missing
/// skill unexplained.
pub fn directories(registry: &ToolRegistry) -> Vec<SkillDirCandidate> {
    registry
        .get(SKILL_TOOL_NAME)
        .and_then(|registered| registered.downcast_ref::<SkillTool>().map(SkillTool::dirs))
        .unwrap_or_default()
}

/// The body exactly as the model receives it, for `caudra skills <name>`.
pub fn load(registry: &ToolRegistry, name: &str, serve: &SkillServe) -> Result<String, String> {
    let registered = registry.get(SKILL_TOOL_NAME);
    let loaded = match registered
        .as_ref()
        .and_then(RegisteredTool::downcast_ref::<SkillTool>)
    {
        Some(tool) => SkillCall {
            name: name.into(),
            dirs: tool.dirs(),
        }
        .load(serve),
        None => load_from(name, &[], &installed_builtins(), serve),
    };
    loaded
        .map(|skill| skill.model_text())
        .map_err(|error| error.message)
}

impl Tool for SkillTool {
    fn name(&self) -> &str {
        SKILL_TOOL_NAME
    }

    fn description(&self, ctx: &DescriptionContext) -> Cow<'_, str> {
        let place = ctx
            .permissions
            .and_then(|permissions| Some((permissions.space()?, permissions.project_cwd())));
        let scanned = match place {
            Some((space, cwd)) => self.open_to(&space, &cwd),
            None => self.scanned(),
        };
        let offered = scanned.skills.iter().filter(|skill| {
            ctx.space
                .is_none_or(|space| space.limits().allows(LimitPart::Skill, &skill.name))
        });
        Cow::Owned(format!("{DESCRIPTION}{}", skill_list(offered)))
    }

    fn schema(&self) -> Value {
        to_json_schema(&SCHEMA)
    }

    fn tool_kind(&self) -> Option<&str> {
        Some("read")
    }

    fn parse(&self, input: &Value) -> Result<Box<dyn ToolInvocation>, ParseError> {
        let input = validate(&SCHEMA, input.clone())?;
        let name = input
            .get("name")
            .and_then(Value::as_str)
            .ok_or_else(|| ParseError::custom("name is required"))?;
        Ok(Box::new(SkillCall {
            name: name.to_owned(),
            dirs: self.dirs(),
        }))
    }
}

struct SkillCall {
    name: String,
    dirs: Vec<SkillDirCandidate>,
}

impl ToolInvocation for SkillCall {
    fn start_header(&self, _root: &Path) -> HeaderFuture {
        HeaderFuture::Ready(HeaderResult::plain(self.name.clone()))
    }

    fn execute<'a>(self: Box<Self>, ctx: &'a ToolContext) -> ExecFuture<'a> {
        Box::pin(async move {
            let serve = SkillServe::of(ctx);
            match smol::unblock(move || self.load(&serve)).await {
                Ok(skill) => ToolExecResult::from(Ok(ToolOutput::Skill(skill))),
                Err(error) => ToolExecResult::failed(error.failure, error.message),
            }
        })
    }
}

impl SkillCall {
    fn load(&self, serve: &SkillServe) -> Result<SkillOutput, ToolError> {
        self.load_with(&installed_builtins(), serve)
    }

    fn load_with(
        &self,
        builtins: &[Arc<BuiltinSkill>],
        serve: &SkillServe,
    ) -> Result<SkillOutput, ToolError> {
        load_from(&self.name, &self.dirs, builtins, serve)
    }
}

/// Splits `caudra-docs/tools#shell` into `caudra-docs` and the address its
/// builtin resolves, `/tools#shell`. An exact skill name is looked up first,
/// so a name that happens to hold a separator still loads.
pub fn split_address(name: &str) -> Option<(&str, &str)> {
    name.find(ADDRESS_SEPARATORS)
        .map(|separator| name.split_at(separator))
}

fn load_from(
    name: &str,
    dirs: &[SkillDirCandidate],
    builtins: &[Arc<BuiltinSkill>],
    serve: &SkillServe,
) -> Result<SkillOutput, ToolError> {
    let readable = serve
        .space
        .as_ref()
        .map(|space| readable(space, &serve.root));
    let may_read = |path: &Path| {
        readable
            .as_ref()
            .is_none_or(|readable| readable(path).is_ok())
    };
    let mut discovered = discover(dirs, builtins, may_read);
    if let Some(space) = &serve.space {
        let asked = match split_address(name) {
            Some((parent, _)) if !discovered.contains_key(name) => parent,
            _ => name,
        };
        if discovered.contains_key(asked) {
            space.check(LimitPart::Skill, asked)?;
        }
        let shown = space.shown();
        discovered.retain(|name, _| shown.limits().allows(LimitPart::Skill, name));
    }
    if let Some(skill) = discovered.get(name) {
        let (body, location) = read_skill(skill, builtins, serve)?;
        return Ok(SkillOutput { location, body });
    }
    if let Some((parent, address)) = split_address(name)
        && let Some(pages) = discovered
            .get(parent)
            .and_then(|skill| builtin_for(skill, builtins))
            .and_then(|builtin| builtin.pages.as_ref())
    {
        return pages(address, serve)
            .map(|body| SkillOutput {
                location: builtin_location(name),
                body,
            })
            .map_err(|message| ToolError::new(ToolFailure::NotFound, message));
    }
    Err(ToolError::new(
        ToolFailure::NotFound,
        format!("{NOT_FOUND}{name}{}", skill_list(discovered.values())),
    ))
}

/// The model reads this to decide whether to load anything at all, so it
/// carries names and descriptions only.
fn skill_list<'a>(skills: impl IntoIterator<Item = &'a SkillInventoryEntry>) -> String {
    let lines: Vec<String> = skills
        .into_iter()
        .map(|s| format!("- {}: {}", s.name, s.description))
        .collect();
    if lines.is_empty() {
        return format!("\n\n<available_skills>\n{NO_SKILLS}\n</available_skills>");
    }
    format!(
        "\n\n<available_skills>\n{}\n</available_skills>",
        lines.join("\n")
    )
}

/// `may_read` tells which skills of the project the reader may see.
fn discover(
    dirs: &[SkillDirCandidate],
    builtins: &[Arc<BuiltinSkill>],
    may_read: impl Fn(&Path) -> bool,
) -> BTreeMap<String, SkillInventoryEntry> {
    let mut skills = BTreeMap::new();
    for builtin in builtins {
        skills.insert(
            builtin.name.clone(),
            SkillInventoryEntry {
                name: builtin.name.clone(),
                description: builtin.description.clone(),
                location: builtin_location(&builtin.name),
                scope: SkillScope::Builtin,
            },
        );
    }
    for dir in dirs.iter().filter(|dir| dir.is_selected()) {
        scan(&dir.path, dir.scope, &may_read, &mut skills);
    }
    skills
}

fn builtin_location(name: &str) -> String {
    format!("builtin:{name}")
}

fn scan(
    dir: &Path,
    scope: SkillScope,
    may_read: impl Fn(&Path) -> bool,
    skills: &mut BTreeMap<String, SkillInventoryEntry>,
) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if !entry.file_type().is_ok_and(|t| t.is_dir())
            || entry
                .file_name()
                .to_string_lossy()
                .starts_with(HIDDEN_PREFIX)
        {
            continue;
        }
        let path = entry.path().join(SKILL_FILE);
        if scope == SkillScope::Project && !may_read(&path) {
            continue;
        }
        let Ok(content) = std::fs::read_to_string(&path) else {
            continue;
        };
        let (frontmatter, body) = parse_frontmatter(&content);
        if body.is_empty() {
            continue;
        }
        let name = frontmatter
            .get("name")
            .cloned()
            .unwrap_or_else(|| entry.file_name().to_string_lossy().into_owned());
        let name = match scope {
            SkillScope::Hub => hub_name(&name),
            _ if name.starts_with(HUB_SCOPE_PREFIX) => {
                tracing::warn!(path = %path.display(), name, "skill name takes the hub scope, skipping");
                continue;
            }
            _ => name,
        };
        let description = frontmatter.get("description").cloned().unwrap_or_default();
        skills.insert(
            name.clone(),
            SkillInventoryEntry {
                name,
                description,
                location: path.to_string_lossy().into_owned(),
                scope,
            },
        );
    }
}

/// `None` when a skill file took the name, since the catalog entry then
/// points at the file.
fn builtin_for<'a>(
    skill: &SkillInventoryEntry,
    builtins: &'a [Arc<BuiltinSkill>],
) -> Option<&'a BuiltinSkill> {
    builtins
        .iter()
        .find(|builtin| skill.location == builtin_location(&builtin.name))
        .map(Arc::as_ref)
}

fn read_skill(
    skill: &SkillInventoryEntry,
    builtins: &[Arc<BuiltinSkill>],
    serve: &SkillServe,
) -> Result<(String, String), String> {
    if let Some(builtin) = builtin_for(skill, builtins) {
        let (content, reference) = (builtin.resolve)(serve);
        let location = reference.map_or_else(
            || skill.location.clone(),
            |path| path.to_string_lossy().into_owned(),
        );
        return Ok((content, location));
    }
    let content = std::fs::read_to_string(&skill.location)
        .map_err(|e| format!("cannot read {}: {e}", skill.location))?;
    let (_, body) = parse_frontmatter(&content);
    Ok((body, relative_path(&skill.location, &serve.root)))
}

/// The skill a terminal host prints with its own CLI, offered only inside
/// that host. A disk skill of the same name still wins, like every builtin.
pub fn host_skill(source: SkillSource) -> BuiltinSkill {
    BuiltinSkill {
        name: source.name.to_owned(),
        description: source.description.to_owned(),
        resolve: Box::new(move |_| {
            let body = source.fetch().map_or_else(
                |unavailable| unavailable,
                |printed| parse_frontmatter(&printed).1,
            );
            (body, None)
        }),
        pages: None,
    }
}

/// Only the scalar `key: value` pairs are read: `name` and `description` are
/// all a skill header is allowed to carry, and a full YAML parse would accept
/// shapes the rest of the code cannot use.
pub fn parse_frontmatter(content: &str) -> (BTreeMap<String, String>, String) {
    let Some(rest) = content.trim_start().strip_prefix("---\n") else {
        return (BTreeMap::new(), content.trim().to_owned());
    };
    let Some(end) = rest.find("\n---") else {
        return (BTreeMap::new(), content.trim().to_owned());
    };
    let mut fields = BTreeMap::new();
    for line in rest[..end].lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim().trim_matches(['"', '\'']).trim();
        if !value.is_empty() {
            fields.insert(key.trim().to_owned(), value.to_owned());
        }
    }
    let body = rest[end + "\n---".len()..].trim().to_owned();
    (fields, body)
}

/// One tier group. The first directory that exists is selected and everything
/// below it is superseded, existing or not: a Caudra directory is a decision,
/// not a merge.
fn resolve_group(
    candidates: impl IntoIterator<Item = PathBuf>,
    scope: SkillScope,
    dirs: &mut Vec<SkillDirCandidate>,
) {
    let mut claimed = false;
    for path in candidates {
        let state = if claimed {
            SkillDirState::Superseded
        } else if path.is_dir() {
            claimed = true;
            SkillDirState::Selected
        } else {
            SkillDirState::Missing
        };
        dirs.push(SkillDirCandidate { path, scope, state });
    }
}

/// Search order is widest to narrowest, and the map keeps the last write, so a
/// project skill shadows a global one of the same name. The global tier is one
/// group; each project ancestor is a group of its own, so levels still merge
/// and a repo-root skill still shadows a nested one.
fn skill_dirs(project: &Path, roots: &LibraryRoots) -> Vec<SkillDirCandidate> {
    let mut dirs = global_skill_dirs(roots);
    for ancestor in project_ancestors(project) {
        let level = PROJECT_SKILL_DIRS.iter().map(|rel| ancestor.join(rel));
        resolve_group(level, SkillScope::Project, &mut dirs);
    }
    dirs
}

/// The skills directory read at `root`: the first of [`PROJECT_SKILL_DIRS`]
/// that exists, so a skill written there never shuts the others out, else
/// the Caudra one.
pub(crate) fn project_skill_dir(root: &Path) -> PathBuf {
    PROJECT_SKILL_DIRS
        .iter()
        .map(|rel| root.join(rel))
        .find(|dir| dir.is_dir())
        .unwrap_or_else(|| root.join(PROJECT_SKILL_DIRS[0]))
}

/// The user's tier group, then the hub's directory, which is in no group: its
/// skills carry the `hub:` prefix, so it never shuts out or is shut out.
fn global_skill_dirs(roots: &LibraryRoots) -> Vec<SkillDirCandidate> {
    let mut dirs = Vec::new();
    resolve_group(roots.skill_dirs(), SkillScope::User, &mut dirs);
    if let Some(hub) = &roots.hub {
        let path = hub.join(hub_managed::SKILLS_DIR);
        let state = match path.is_dir() {
            true => SkillDirState::Selected,
            false => SkillDirState::Missing,
        };
        dirs.push(SkillDirCandidate {
            path,
            scope: SkillScope::Hub,
            state,
        });
    }
    dirs
}

/// Stops at the repository root: past it the directories belong to an
/// unrelated project, or to the whole filesystem.
fn project_ancestors(project: &Path) -> Vec<PathBuf> {
    let mut dirs = vec![project.to_path_buf()];
    if project.join(".git").exists() {
        return dirs;
    }
    for parent in project.ancestors().skip(1) {
        dirs.push(parent.to_path_buf());
        if parent.join(".git").exists() {
            break;
        }
    }
    dirs
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::slice::from_ref;

    use caudra_storage::id::SpaceId;
    use caudra_storage::project_registry::DecidedBy;
    use caudra_storage::spaces::limits::{ItemSet, Limits};
    use caudra_storage::spaces::{Access, ItemKind};

    use super::*;
    use crate::spaces::tests::{Fixture, settle};
    use crate::tools::test_support::stub_ctx_in;
    use crate::tools::{ToolAudience, ToolFilter};
    use test_case::test_case;

    const BUILTIN_NAME: &str = "caudra-plugin-dev";
    #[cfg(unix)]
    const HOST_SKILL_BODY: &str = "# Host\n\nRun host pane list.";
    const BUILTIN_BODY: &str = "how to write plugins";
    const BUILTIN_DESC: &str = "author plugins";
    const LOCAL_BODY: &str = "local project canary";
    const PAGE_BODY: &str = "page at ";
    const PAGE_ADDRESS: &str = "/tools";
    const MISSING_PAGE: &str = "/missing";
    const PAGE_ERROR: &str = "unknown page: missing";
    const LATE_SKILLS_DIR: &str = ".caudra/skills";
    const LATE_SKILL: &str = "release";
    const LATE_SKILL_FILE: &str = "---\ndescription: cut a release\n---\nbody\n";

    fn discover(
        dirs: &[SkillDirCandidate],
        builtins: &[Arc<BuiltinSkill>],
    ) -> BTreeMap<String, SkillInventoryEntry> {
        super::discover(dirs, builtins, |_| true)
    }

    #[cfg(unix)]
    #[test]
    fn a_host_skill_is_what_the_host_prints_without_its_header() {
        let source = SkillSource {
            host: "Host",
            name: "host",
            description: "Control the host.",
            command: Arc::new(|| {
                let mut command = std::process::Command::new("sh");
                command.args([
                    "-c",
                    &format!("printf -- '---\\nname: host\\ndescription: x\\n---\\n\\n{HOST_SKILL_BODY}\\n'"),
                ]);
                command
            }),
            fallback: "Run `host --help`.",
        };

        let skill = host_skill(source);
        let (body, reference) = (skill.resolve)(&SkillServe::unrestricted());

        assert_eq!(skill.name, "host");
        assert_eq!(body, HOST_SKILL_BODY);
        assert!(reference.is_none());
    }

    fn selected(path: PathBuf) -> SkillDirCandidate {
        SkillDirCandidate {
            path,
            scope: SkillScope::Project,
            state: SkillDirState::Selected,
        }
    }

    fn skill_dir(temp: &tempfile::TempDir, name: &str, content: &str) -> SkillDirCandidate {
        let dir = temp.path().join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(SKILL_FILE), content).unwrap();
        selected(temp.path().to_path_buf())
    }

    fn plugin_dev_skill(reference: Option<PathBuf>) -> BuiltinSkill {
        BuiltinSkill {
            name: BUILTIN_NAME.into(),
            description: BUILTIN_DESC.into(),
            resolve: Box::new(move |_| (BUILTIN_BODY.into(), reference.clone())),
            pages: None,
        }
    }

    fn paged_skill() -> BuiltinSkill {
        BuiltinSkill {
            pages: Some(Box::new(|address, _| match address {
                MISSING_PAGE => Err(PAGE_ERROR.to_owned()),
                _ => Ok(format!("{PAGE_BODY}{address}")),
            })),
            ..plugin_dev_skill(None)
        }
    }

    #[test_case("/tools#shell" ; "section")]
    #[test_case("?shell timeout" ; "search")]
    fn pages_and_searches_load_through_the_parent_name(address: &str) {
        let name = format!("{BUILTIN_NAME}{address}");
        let out = load_from(
            &name,
            &[],
            &[Arc::new(paged_skill())],
            &SkillServe::unrestricted(),
        )
        .unwrap();
        assert_eq!(out.body, format!("{PAGE_BODY}{address}"));
        assert_eq!(out.location, builtin_location(&name));
    }

    #[test]
    fn a_resolver_error_is_not_found_with_its_message() {
        let name = format!("{BUILTIN_NAME}{MISSING_PAGE}");
        let error = load_from(
            &name,
            &[],
            &[Arc::new(paged_skill())],
            &SkillServe::unrestricted(),
        )
        .unwrap_err();
        assert_eq!(error.failure, ToolFailure::NotFound);
        assert_eq!(error.message, PAGE_ERROR);
    }

    #[test]
    fn a_builtin_without_pages_has_no_addresses() {
        let name = format!("{BUILTIN_NAME}{PAGE_ADDRESS}");
        let builtins = [Arc::new(plugin_dev_skill(None))];
        let error = load_from(&name, &[], &builtins, &SkillServe::unrestricted())
            .unwrap_err()
            .message;
        assert!(error.starts_with(NOT_FOUND), "{error}");
    }

    #[test]
    fn a_skill_that_shadows_the_parent_turns_off_its_pages() {
        let temp = tempfile::tempdir().unwrap();
        let shadow = format!("---\nname: {BUILTIN_NAME}\n---\n{LOCAL_BODY}\n");
        let call = SkillCall {
            name: format!("{BUILTIN_NAME}{PAGE_ADDRESS}"),
            dirs: vec![skill_dir(&temp, "ondisk", &shadow)],
        };
        let error = call
            .load_with(&[Arc::new(paged_skill())], &SkillServe::unrestricted())
            .unwrap_err();
        assert_eq!(error.failure, ToolFailure::NotFound);
        assert!(error.message.starts_with(NOT_FOUND), "{}", error.message);
    }

    #[test]
    fn a_skill_body_is_returned_with_line_numbers() {
        let temp = tempfile::tempdir().unwrap();
        let root = skill_dir(
            &temp,
            "deploy",
            "---\nname: deploy\ndescription: ship it\n---\nfirst\nsecond\n",
        );
        let out = load_from("deploy", &[root], &[], &SkillServe::unrestricted())
            .unwrap()
            .model_text();
        assert!(out.contains("   1 | first"), "{out}");
        assert!(out.contains("   2 | second"), "{out}");
        assert!(!out.contains("description: ship it"), "frontmatter leaked");
    }

    #[test]
    fn the_directory_name_is_the_fallback_skill_name() {
        let temp = tempfile::tempdir().unwrap();
        let root = skill_dir(&temp, "unnamed", "no frontmatter here");
        let found = discover(&[root], &[]);
        assert!(found.contains_key("unnamed"), "{:?}", found.keys());
    }

    #[test]
    fn a_frontmatter_name_wins_over_the_directory() {
        let temp = tempfile::tempdir().unwrap();
        let root = skill_dir(&temp, "dirname", "---\nname: realname\n---\nbody\n");
        let found = discover(&[root], &[]);
        assert!(found.contains_key("realname"), "{:?}", found.keys());
        assert!(!found.contains_key("dirname"));
    }

    #[test]
    fn a_body_less_skill_is_skipped() {
        let temp = tempfile::tempdir().unwrap();
        let root = skill_dir(&temp, "empty", "---\nname: empty\n---\n");
        assert!(discover(&[root], &[]).is_empty());
    }

    /// A later directory shadows an earlier one, which is what makes a project
    /// skill override a global of the same name.
    #[test]
    fn a_later_directory_shadows_an_earlier_one() {
        let global = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let global_root = skill_dir(&global, "deploy", "---\ndescription: global\n---\nbody\n");
        let project_root = skill_dir(&project, "deploy", "---\ndescription: local\n---\nbody\n");
        let found = discover(&[global_root, project_root], &[]);
        assert_eq!(found["deploy"].description, "local");
    }

    #[test]
    fn an_unknown_skill_lists_what_is_available() {
        let temp = tempfile::tempdir().unwrap();
        let root = skill_dir(&temp, "deploy", "---\ndescription: ship it\n---\nbody\n");
        let error = load_from("nope", &[root], &[], &SkillServe::unrestricted()).unwrap_err();
        assert_eq!(error.failure, ToolFailure::NotFound);
        let error = error.message;
        assert!(error.starts_with(NOT_FOUND), "{error}");
        assert!(error.contains("- deploy: ship it"), "{error}");
    }

    #[test]
    fn no_skills_at_all_still_produces_a_usable_list() {
        assert!(skill_list([]).contains(NO_SKILLS));
    }

    #[test]
    fn the_listing_is_sorted_so_the_description_is_reproducible() {
        let temp = tempfile::tempdir().unwrap();
        skill_dir(&temp, "zulu", "---\ndescription: z\n---\nbody\n");
        skill_dir(&temp, "alpha", "---\ndescription: a\n---\nbody\n");
        let root = skill_dir(&temp, "mike", "---\ndescription: m\n---\nbody\n");
        let listing = skill_list(discover(&[root], &[]).values());
        let alpha = listing.find("alpha").unwrap();
        let mike = listing.find("mike").unwrap();
        let zulu = listing.find("zulu").unwrap();
        assert!(alpha < mike && mike < zulu, "{listing}");
    }

    #[test]
    fn structured_inventory_is_the_same_kept_catalog_the_model_sees() {
        let temp = tempfile::tempdir().unwrap();
        let root = skill_dir(
            &temp,
            "deploy",
            "---\ndescription: ship safely\n---\nbody\n",
        );
        let tool = SkillTool::new(move || vec![root.clone()]);

        let first = tool.inventory();
        skill_dir(&temp, "later", "---\ndescription: added later\n---\nbody\n");

        assert_eq!(tool.inventory(), first);
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].name, "deploy");
        assert_eq!(first[0].description, "ship safely");
        let description = described(&tool, None);
        assert!(
            description.contains("- deploy: ship safely"),
            "{description}"
        );
        assert!(!description.contains("later"), "{description}");
    }

    /// `tool` as an agent held to `limits` reads it, or as nobody in particular does.
    fn described(tool: &SkillTool, limits: Option<&SpaceContext>) -> String {
        tool.description(&DescriptionContext {
            filter: &ToolFilter::All,
            audience: ToolAudience::MAIN,
            permissions: None,
            space: limits.map(SpaceContext::shown).as_deref(),
        })
        .into_owned()
    }

    /// Limits that leave only the `deploy` skill.
    fn only_deploy() -> SpaceContext {
        SpaceContext::detached()
            .with_limits(
                "scout",
                Limits {
                    skills: Some(ItemSet::Only(["deploy".to_owned()].into())),
                    ..Limits::default()
                },
            )
            .unwrap()
    }

    #[test]
    fn a_limited_agent_is_offered_only_the_skills_it_may_load() {
        let temp = tempfile::tempdir().unwrap();
        skill_dir(&temp, "audit", "---\ndescription: look around\n---\nbody\n");
        let root = skill_dir(&temp, "deploy", "---\ndescription: ship it\n---\nbody\n");
        let tool = SkillTool::new(move || vec![root.clone()]);

        let offered = described(&tool, Some(&only_deploy()));

        assert!(offered.contains("- deploy: ship it"), "{offered}");
        assert!(!offered.contains("audit"), "{offered}");
        assert!(described(&tool, None).contains("audit"));
    }

    #[test_case(BUILTIN_NAME, &format!("blocks the skill {BUILTIN_NAME}"), ToolFailure::Denied ; "a_blocked_skill")]
    #[test_case(&format!("{BUILTIN_NAME}{PAGE_ADDRESS}"), &format!("blocks the skill {BUILTIN_NAME}"), ToolFailure::Denied ; "a_page_of_a_blocked_skill")]
    #[test_case("nope", NOT_FOUND, ToolFailure::NotFound ; "a_skill_that_does_not_exist")]
    fn a_limited_agent_loads_no_blocked_skill(name: &str, message: &str, failure: ToolFailure) {
        let temp = tempfile::tempdir().unwrap();
        let root = skill_dir(&temp, "deploy", "---\ndescription: ship it\n---\nbody\n");
        let builtins = [Arc::new(paged_skill())];
        let serve = SkillServe {
            space: Some(only_deploy()),
            ..SkillServe::unrestricted()
        };

        let error = load_from(name, from_ref(&root), &builtins, &serve).unwrap_err();

        assert_eq!(error.failure, failure);
        assert!(error.message.contains(message), "{}", error.message);
        assert!(!error.message.contains(BUILTIN_DESC), "{}", error.message);
        load_from("deploy", &[root], &builtins, &serve).unwrap();
    }

    /// One process serves sessions in many directories, so a session's
    /// project skills cannot come from the process's own.
    #[test]
    fn project_skills_come_from_the_session_directory() {
        let project = tempfile::tempdir().unwrap();
        std::fs::create_dir(project.path().join(".git")).unwrap();
        let skill = project.path().join(LATE_SKILLS_DIR).join(LATE_SKILL);
        std::fs::create_dir_all(&skill).unwrap();
        std::fs::write(skill.join(SKILL_FILE), LATE_SKILL_FILE).unwrap();
        assert_ne!(
            std::env::current_dir().ok().as_deref(),
            Some(project.path())
        );

        let project_skills: Vec<String> = SkillTool::in_project(project.path())
            .inventory()
            .into_iter()
            .filter(|entry| entry.scope == SkillScope::Project)
            .map(|entry| entry.name)
            .collect();

        assert_eq!(project_skills, [LATE_SKILL]);
    }

    #[test]
    fn a_refresh_reads_skills_and_directories_created_since() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join(LATE_SKILLS_DIR);
        let locate = {
            let root = root.clone();
            move || {
                let state = if root.is_dir() {
                    SkillDirState::Selected
                } else {
                    SkillDirState::Missing
                };
                vec![SkillDirCandidate {
                    path: root.clone(),
                    scope: SkillScope::Project,
                    state,
                }]
            }
        };
        let tool = SkillTool::new(locate);
        assert!(tool.inventory().is_empty());
        let skill = root.join(LATE_SKILL);
        std::fs::create_dir_all(&skill).unwrap();
        std::fs::write(skill.join(SKILL_FILE), LATE_SKILL_FILE).unwrap();
        assert!(tool.inventory().is_empty());

        tool.refresh();

        let names: Vec<String> = tool
            .inventory()
            .into_iter()
            .map(|entry| entry.name)
            .collect();
        assert_eq!(names, [LATE_SKILL]);
        assert!(tool.dirs().iter().all(SkillDirCandidate::is_selected));
    }

    #[test]
    fn an_uninstalled_builtin_is_simply_absent() {
        assert!(discover(&[], &[]).is_empty());
        let error = load_from(BUILTIN_NAME, &[], &[], &SkillServe::unrestricted())
            .unwrap_err()
            .message;
        assert!(error.starts_with(NOT_FOUND), "{error}");
    }

    #[test]
    fn an_installed_builtin_is_listed_and_loadable() {
        let builtins = [Arc::new(plugin_dev_skill(None))];
        assert_eq!(
            discover(&[], &builtins)[BUILTIN_NAME].description,
            BUILTIN_DESC
        );
        let out = load_from(BUILTIN_NAME, &[], &builtins, &SkillServe::unrestricted()).unwrap();
        assert_eq!(out.body, BUILTIN_BODY);
        assert_eq!(out.location, builtin_location(BUILTIN_NAME));
    }

    /// Every builtin is its own entry, and each loads its own body rather
    /// than the first one installed.
    #[test]
    fn several_builtins_are_listed_and_each_loads_its_own_body() {
        const OTHER_NAME: &str = "caudra-other";
        const OTHER_BODY: &str = "how to do the other thing";
        let builtins = [
            Arc::new(plugin_dev_skill(None)),
            Arc::new(BuiltinSkill {
                name: OTHER_NAME.into(),
                description: BUILTIN_DESC.into(),
                resolve: Box::new(|_| (OTHER_BODY.into(), None)),
                pages: None,
            }),
        ];
        let found = discover(&[], &builtins);
        assert!(found.contains_key(BUILTIN_NAME) && found.contains_key(OTHER_NAME));
        let out = load_from(OTHER_NAME, &[], &builtins, &SkillServe::unrestricted()).unwrap();
        assert_eq!(out.body, OTHER_BODY);
    }

    /// The plugin-dev skill spills the API reference to disk and reports that
    /// path so the model can read it directly.
    #[test]
    fn a_builtin_that_spills_a_reference_reports_its_path() {
        let reference = PathBuf::from("/state/docs/lua-api.md");
        let builtin = plugin_dev_skill(Some(reference.clone()));
        let out = load_from(
            BUILTIN_NAME,
            &[],
            &[Arc::new(builtin)],
            &SkillServe::unrestricted(),
        )
        .unwrap();
        assert_eq!(out.location, reference.to_string_lossy());
    }

    #[test]
    fn a_disk_skill_of_the_same_name_does_not_take_the_builtin_path() {
        const DISK_BODY: &str = "real file content";
        let temp = tempfile::tempdir().unwrap();
        let root = skill_dir(
            &temp,
            "ondisk",
            &format!("---\nname: {BUILTIN_NAME}\n---\n{DISK_BODY}\n"),
        );
        let builtin = plugin_dev_skill(None);
        let out = load_from(
            BUILTIN_NAME,
            &[root],
            &[Arc::new(builtin)],
            &SkillServe::unrestricted(),
        )
        .unwrap();
        assert_eq!(out.body, DISK_BODY);
    }

    const TIERS: &[&str] = &["caudra", "claude", "opencode", "agents"];

    fn tier_group(temp: &tempfile::TempDir, existing: &[&str]) -> Vec<SkillDirCandidate> {
        for name in existing {
            std::fs::create_dir_all(temp.path().join(name)).unwrap();
        }
        let mut dirs = Vec::new();
        resolve_group(
            TIERS.iter().map(|tier| temp.path().join(tier)),
            SkillScope::User,
            &mut dirs,
        );
        dirs
    }

    fn states(dirs: &[SkillDirCandidate]) -> Vec<SkillDirState> {
        dirs.iter().map(|dir| dir.state).collect()
    }

    use SkillDirState::{Missing, Selected, Superseded};

    #[test_case(
        &["caudra"], &[Selected, Superseded, Superseded, Superseded]
        ; "the_caudra_directory_shuts_out_the_rest"
    )]
    #[test_case(
        &["claude", "opencode"], &[Missing, Selected, Superseded, Superseded]
        ; "the_first_existing_directory_wins"
    )]
    #[test_case(
        &["agents"], &[Missing, Missing, Missing, Selected]
        ; "the_last_tier_is_still_reachable"
    )]
    #[test_case(&[], &[Missing, Missing, Missing, Missing] ; "nothing_to_select")]
    fn a_tier_group_selects_the_first_existing_directory(
        existing: &[&str],
        expected: &[SkillDirState],
    ) {
        let temp = tempfile::tempdir().unwrap();
        assert_eq!(states(&tier_group(&temp, existing)), expected);
    }

    #[test]
    fn a_regular_file_never_claims_a_tier() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::write(temp.path().join(TIERS[0]), "not a directory").unwrap();
        assert_eq!(
            states(&tier_group(&temp, &["claude"])),
            &[Missing, Selected, Superseded, Superseded]
        );
    }

    /// The whole point of the tiers: an empty Caudra directory is an answer,
    /// not a reason to fall through to somebody else's skills.
    #[test]
    fn an_empty_selected_directory_still_shuts_out_the_rest() {
        let temp = tempfile::tempdir().unwrap();
        let compat = temp.path().join(TIERS[1]).join("deploy");
        std::fs::create_dir_all(&compat).unwrap();
        std::fs::write(compat.join(SKILL_FILE), "---\nname: deploy\n---\nbody\n").unwrap();

        let dirs = tier_group(&temp, &["caudra", "claude"]);
        assert_eq!(
            states(&dirs),
            &[Selected, Superseded, Superseded, Superseded]
        );
        assert!(discover(&dirs, &[]).is_empty());
    }

    #[test]
    fn every_entry_carries_where_it_came_from() {
        let temp = tempfile::tempdir().unwrap();
        let mut root = skill_dir(&temp, "deploy", "---\ndescription: ship it\n---\nbody\n");
        root.scope = SkillScope::User;
        let tool = SkillTool::new(move || vec![root.clone()]);

        let entry = &tool.inventory()[0];
        assert_eq!(entry.scope, SkillScope::User);
        assert_eq!(
            entry.location,
            temp.path()
                .join("deploy")
                .join(SKILL_FILE)
                .to_string_lossy()
        );
    }

    #[test]
    fn the_builtin_skill_is_attributed_to_caudra() {
        let builtin = plugin_dev_skill(None);
        let found = discover(&[], &[Arc::new(builtin)]);
        assert_eq!(found[BUILTIN_NAME].scope, SkillScope::Builtin);
        assert_eq!(found[BUILTIN_NAME].location, builtin_location(BUILTIN_NAME));
    }

    const SHARED_SKILL: &str = "review";
    const HUB_SKILL: &str = "hub:review";
    const OWN_BODY: &str = "the node's own review";
    const HUB_BODY: &str = "the hub's review";

    fn write_skill(skills: &Path, dir: &str, content: &str) {
        let dir = skills.join(dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(SKILL_FILE), content).unwrap();
    }

    /// Which of the two skills `tool` offers to the agent of `ctx`, and lets it load.
    fn found(tool: &SkillTool, ctx: &ToolContext) -> [bool; 2] {
        let offered = tool.description(&DescriptionContext {
            filter: &ToolFilter::All,
            audience: ToolAudience::MAIN,
            permissions: Some(&ctx.permissions),
            space: None,
        });
        [SHARED_SKILL, LATE_SKILL].map(|skill| {
            let loaded = load_from(skill, &tool.dirs(), &[], &SkillServe::of(ctx)).is_ok();
            assert_eq!(
                offered.contains(&format!("- {skill}: ")),
                loaded,
                "{offered}"
            );
            loaded
        })
    }

    fn agent_of(fixture: &Fixture, space: SpaceId, cwd: &Path) -> ToolContext {
        let mut ctx = stub_ctx_in(cwd, Vec::new());
        ctx.space = fixture.context(space);
        ctx.permissions.enter(&ctx.space);
        ctx
    }

    /// No repository ends the search for skills here, so it goes on through a
    /// folder of another space.
    #[test]
    fn a_closed_folder_around_the_sessions_own_has_no_skills() {
        let fixture = Fixture::new(DecidedBy::Operator);
        let cwd = fixture.others_inside();
        for (folder, skill) in [(&cwd, SHARED_SKILL), (&fixture.cwd, LATE_SKILL)] {
            write_skill(&folder.join(LATE_SKILLS_DIR), skill, LATE_SKILL_FILE);
        }
        let ctx = agent_of(&fixture, fixture.other, &cwd);
        let tool = SkillTool::in_project_within(&cwd, LibraryRoots::default());
        let found = |access| {
            fixture.share(ItemKind::Project, &fixture.project.to_string(), access);
            found(&tool, &ctx)
        };

        assert_eq!(found(Some(Access::Read)), [true, true]);
        assert_eq!(found(None), [true, false]);
    }

    #[test]
    fn a_skill_another_space_owns_is_closed_in_an_open_folder() {
        let fixture = Fixture::new(DecidedBy::Operator);
        let skills = fixture.cwd.join(LATE_SKILLS_DIR);
        for skill in [SHARED_SKILL, LATE_SKILL] {
            write_skill(&skills, skill, LATE_SKILL_FILE);
        }
        let theirs = skills.join(LATE_SKILL);
        settle(&fixture.state, &theirs, fixture.other, DecidedBy::Operator);
        let ctx = agent_of(&fixture, fixture.home, &fixture.cwd);
        let tool = SkillTool::in_project_within(&fixture.cwd, LibraryRoots::default());

        assert_eq!(found(&tool, &ctx), [true, false]);
    }

    fn own_and_hub_skill() -> (tempfile::TempDir, tempfile::TempDir) {
        let config = tempfile::tempdir().unwrap();
        let hub = tempfile::tempdir().unwrap();
        write_skill(
            &config.path().join(SKILLS_SUBDIR),
            SHARED_SKILL,
            &format!("---\ndescription: own\n---\n{OWN_BODY}\n"),
        );
        write_skill(
            &hub.path().join(hub_managed::SKILLS_DIR),
            SHARED_SKILL,
            &format!("---\ndescription: hub\n---\n{HUB_BODY}\n"),
        );
        (config, hub)
    }

    fn config_and_hub(config: &tempfile::TempDir, hub: &tempfile::TempDir) -> LibraryRoots {
        LibraryRoots {
            config: Some(config.path().to_path_buf()),
            home: None,
            hub: Some(hub.path().to_path_buf()),
        }
    }

    #[test_case(SHARED_SKILL, SkillScope::User, OWN_BODY ; "a_bare_name_is_the_nodes_own")]
    #[test_case(HUB_SKILL, SkillScope::Hub, HUB_BODY ; "the_hub_copy_is_reached_by_its_full_name")]
    fn a_hub_skill_loads_beside_the_nodes_own_of_the_same_name(
        name: &str,
        scope: SkillScope,
        body: &str,
    ) {
        let (config, hub) = own_and_hub_skill();
        let dirs = global_skill_dirs(&config_and_hub(&config, &hub));

        let found = discover(&dirs, &[]);
        let out = load_from(name, &dirs, &[], &SkillServe::unrestricted()).unwrap();

        assert_eq!(
            found.keys().map(String::as_str).collect::<Vec<_>>(),
            [HUB_SKILL, SHARED_SKILL]
        );
        assert_eq!(found[name].scope, scope);
        assert_eq!(out.body, body);
    }

    #[test]
    fn a_skill_staged_in_a_hidden_directory_is_not_listed() {
        let (config, hub) = own_and_hub_skill();
        write_skill(
            &config.path().join(SKILLS_SUBDIR),
            ".staging-0",
            &format!("---\nname: staged\n---\n{OWN_BODY}\n"),
        );

        let found = discover(&global_skill_dirs(&config_and_hub(&config, &hub)), &[]);

        assert_eq!(
            found.keys().map(String::as_str).collect::<Vec<_>>(),
            [HUB_SKILL, SHARED_SKILL]
        );
    }

    #[test_case(true, Selected ; "an_existing_hub_directory_is_read")]
    #[test_case(false, Missing ; "an_absent_hub_directory_is_missing")]
    fn the_hub_directory_sits_outside_every_tier_group(exists: bool, expected: SkillDirState) {
        let config = tempfile::tempdir().unwrap();
        let hub = tempfile::tempdir().unwrap();
        fs::create_dir_all(config.path().join(SKILLS_SUBDIR)).unwrap();
        if exists {
            fs::create_dir_all(hub.path().join(hub_managed::SKILLS_DIR)).unwrap();
        }

        let dirs = global_skill_dirs(&config_and_hub(&config, &hub));

        let scoped: Vec<_> = dirs.iter().map(|dir| (dir.scope, dir.state)).collect();
        assert_eq!(
            scoped,
            [(SkillScope::User, Selected), (SkillScope::Hub, expected)]
        );
    }

    #[test]
    fn a_skill_of_the_nodes_own_never_takes_the_hub_scope() {
        let temp = tempfile::tempdir().unwrap();
        let root = skill_dir(
            &temp,
            "spoof",
            &format!("---\nname: {HUB_SKILL}\n---\nbody\n"),
        );
        assert!(discover(&[root], &[]).is_empty());
    }

    #[test_case("---\nname: a\n---\nbody", Some("a"), "body" ; "well_formed")]
    #[test_case("no frontmatter", None, "no frontmatter" ; "absent")]
    #[test_case("---\nname: a\nbody without close", None, "---\nname: a\nbody without close" ; "unterminated")]
    #[test_case("---\nname: \"quoted\"\n---\nb", Some("quoted"), "b" ; "quotes_stripped")]
    #[test_case("---\nname:\n---\nb", None, "b" ; "empty_value_dropped")]
    fn frontmatter_parsing(input: &str, name: Option<&str>, body: &str) {
        let (fields, parsed) = parse_frontmatter(input);
        assert_eq!(fields.get("name").map(String::as_str), name);
        assert_eq!(parsed, body);
    }
}
