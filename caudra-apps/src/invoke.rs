//! The one way an app's tool runs, whoever calls it: chat, the web UI or a trigger.
//!
//! A call resolves the installation and its active revision, validates the input against the
//! tool's schema, records the run as started, runs the tool in its own isolate over an overlay of
//! the committed state, and finishes the run with its state writes in one transaction. No
//! transaction spans the isolate or a request upstream. A run left started (a crash, a kill) is
//! an unknown outcome that nothing retries; its writes never applied.
//!
//! Input that fails the schema is refused before the run starts, so it leaves no ledger row:
//! nothing ran.

use std::cell::Cell;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use caudra_storage::StateDir;
use caudra_storage::apps::{
    AppBinding, AppError, FinishOutcome, Installation, OccurrenceCursor, OccurrenceRecord,
    Principal, RunEnd, RunFinish, RunRecord, RunStart, SessionUser, SourceUse, StateRefusal,
};
use caudra_storage::id::{AppId, AppRunId, SpaceId};
use caudra_storage::sessions::SessionDatabase;
use caudra_storage::spaces::GENERAL;
use serde::Serialize;
use serde_json::{Value, json};
use workcell_js_runtime::{canonical_json, sha256_hex};

use crate::bindings::{MCP_SERVICE, SESSION_SERVICE, granted_tool, stand_ins};
use crate::bundle::{Bundle, BundleError};
use crate::engine::{
    AppLimits, Call, Effect, EngineError, ErrorKind, Execution, Program, ToolError, execute,
};
use crate::host::{AppHost, WithoutSecrets};
use crate::meta::{AppMeta, ToolSpec, parse_app};
use crate::state::{Committed, Memory, Stored};
use crate::store::{Published, Revision, RevisionStore, StoreError};
use crate::triggers::{Scheduled, scheduled};
use crate::ui::{self, UI_ENTRY, UiLimits, UiModules};
use crate::validate::{Diagnostic, validate};

const APPS_DIR: &str = "apps";
/// Compiled revisions kept in memory.
const MAX_PROGRAMS: usize = 64;
/// Parsed revision headers kept in memory.
const MAX_METAS: usize = 256;
/// Compiled revision UIs kept in memory.
const MAX_UIS: usize = 16;
const MAX_SCHEMA_ERRORS: usize = 8;
/// The most runs one page of [`Apps::runs`] returns.
pub const MAX_RUNS_PAGE: usize = 500;

/// Who asked for a call, as the ledger records it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Caller<'a> {
    pub principal: Principal,
    /// The session id, device id or trigger name.
    pub id: Option<&'a str>,
}

/// A call that returned.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Invocation {
    pub run: AppRunId,
    /// The digest of the revision that ran.
    pub revision: String,
    pub result: Value,
    pub effects: Vec<Effect>,
    pub logs: Vec<String>,
}

/// An installed app with a published revision, as its active revision describes it.
#[derive(Debug, Clone)]
pub struct Installed {
    pub revision: Revision,
    pub meta: Arc<AppMeta>,
}

/// Where an installed app stands: its active revision, and the clock its committed state moves.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AppClock {
    pub name: String,
    pub revision: String,
    pub state_clock: u64,
    /// Moves as its runs, trigger occurrences, bindings or pauses change.
    pub activity_clock: u64,
}

/// What a call of a tool from the web UI runs with, read once so the call uses exactly what the
/// user was shown and approved: the revision, the connections its roles are bound to, and the
/// fingerprint an approval of the tool holds for.
#[derive(Debug, Clone)]
pub struct UiAuthority {
    installation: AppId,
    revision: Revision,
    /// The connections the call may use, as [`Apps::invoke_ui`] passes them.
    pub bindings: Vec<AppBinding>,
    /// SHA-256 over the tool as the revision declares it, what the app uses, the code of
    /// `app.ts` and the bindings: a change to any of them takes an approval back.
    pub fingerprint: String,
}

impl UiAuthority {
    /// What the user approves by confirming one call of `tool` of the app `name` with `input`
    /// under this authority, which the confirmation names back.
    pub fn approval(&self, name: &str, tool: &str, input: &Value) -> String {
        let approval = json!({
            "app": name,
            "revision": self.revision.digest,
            "tool": tool,
            "input": sha256_hex(&[canonical_json(input).as_bytes()]),
            "authority": self.fingerprint,
        });
        sha256_hex(&[canonical_json(&approval).as_bytes()])
    }
}

/// The state a draft's trial reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrialState {
    /// None: the trial starts from an empty state.
    Empty,
    /// The committed state of the installed app the draft names, or none when it is not
    /// installed.
    Installed,
}

/// A draft's read-only call, which leaves no trace.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Trial {
    pub result: Result<Value, ToolError>,
    pub effects: Vec<Effect>,
    pub logs: Vec<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum InvokeError {
    #[error("app {0} is not installed")]
    NotInstalled(String),
    #[error("app {app} has no tool {tool}")]
    UnknownTool { app: String, tool: String },
    #[error("app {app} has no trigger {trigger}")]
    UnknownTrigger { app: String, trigger: String },
    #[error("the input is {bytes} bytes; the limit is {limit}")]
    InputTooLarge { bytes: usize, limit: usize },
    #[error("the input does not match the tool's input schema: {}", .0.join("; "))]
    InvalidInput(Vec<String>),
    #[error(
        "the revision expects state version {revision} but the installed state is at {installed}"
    )]
    StateVersion { installed: u64, revision: u32 },
    #[error("app {name} is active at revision {active}, not at the approved {expected}")]
    RevisionChanged {
        name: String,
        expected: String,
        active: String,
    },
    #[error("app {0}'s roles were bound otherwise since the change was planned: plan it again")]
    BindingsChanged(String),
    #[error("run {run} may still be running: it has not passed its wall-time limit")]
    NotStalled { run: AppRunId },
    #[error("only a read_only tool may be tried, and {0} is not one")]
    NotReadOnly(String),
    #[error("run {run} failed: {error}")]
    Failed { run: AppRunId, error: ToolError },
    /// Storage refused the run's writes; none applied and the run finished as failed.
    #[error("run {run} wrote nothing: {refusal}")]
    State {
        run: AppRunId,
        refusal: StateRefusal,
    },
    #[error("the draft is not valid:\n{0}")]
    Invalid(String),
    #[error(transparent)]
    Program(#[from] EngineError),
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error(transparent)]
    Bundle(#[from] BundleError),
    #[error(transparent)]
    Storage(#[from] AppError),
}

/// The invocation service over one state directory.
pub struct Apps {
    store: RevisionStore,
    database: Arc<Mutex<SessionDatabase>>,
    limits: AppLimits,
    programs: Mutex<HashMap<String, Arc<Program>>>,
    metas: Mutex<HashMap<String, Arc<AppMeta>>>,
    uis: Mutex<HashMap<String, Arc<UiModules>>>,
    schedules: Mutex<HashMap<String, Arc<[Scheduled]>>>,
}

impl Apps {
    /// Revisions live under the state directory's `apps/`; installations, state and runs in
    /// `database`, which other users of the database share.
    pub fn new(
        state_dir: &StateDir,
        database: Arc<Mutex<SessionDatabase>>,
        limits: AppLimits,
    ) -> Result<Self, InvokeError> {
        Ok(Self {
            store: RevisionStore::open(&state_dir.persistent_path().join(APPS_DIR))?,
            database,
            limits,
            programs: Mutex::default(),
            metas: Mutex::default(),
            uis: Mutex::default(),
            schedules: Mutex::default(),
        })
    }

    pub fn store(&self) -> &RevisionStore {
        &self.store
    }

    pub fn limits(&self) -> &AppLimits {
        &self.limits
    }

    /// Every installed app that has an active revision and a `visible` name, by name. Of the
    /// others nothing is read, so an unreadable one fails nobody who may not see it.
    pub fn installed(&self, visible: impl Fn(&str) -> bool) -> Result<Vec<Installed>, InvokeError> {
        let names: Vec<String> = self
            .database()
            .app_installations()?
            .into_iter()
            .map(|installation| installation.name)
            .filter(|name| visible(name))
            .collect();
        let mut installed = Vec::with_capacity(names.len());
        for name in names {
            if let Some(app) = self.active(&name)? {
                installed.push(app);
            }
        }
        Ok(installed)
    }

    /// Whether the name is taken, by an app that may have no active revision yet.
    pub fn is_installed(&self, name: &str) -> Result<bool, InvokeError> {
        Ok(self.database().app_installation(name)?.is_some())
    }

    /// The app's active revision and its header, `None` before its first publish.
    pub fn active(&self, name: &str) -> Result<Option<Installed>, InvokeError> {
        let Some(revision) = self.store.active(name)? else {
            return Ok(None);
        };
        let meta = self.meta(&revision)?;
        Ok(Some(Installed { revision, meta }))
    }

    /// The header of a published revision, parsed once per process.
    pub fn meta(&self, revision: &Revision) -> Result<Arc<AppMeta>, InvokeError> {
        if let Some(meta) = lock(&self.metas).get(&revision.digest) {
            return Ok(Arc::clone(meta));
        }
        let bundle = self.store.bundle(revision)?;
        let meta = Arc::new(parse_app(bundle.source()?).map_err(StoreError::from)?.meta);
        let mut metas = lock(&self.metas);
        if metas.len() >= MAX_METAS {
            metas.clear();
        }
        metas.insert(revision.digest.clone(), Arc::clone(&meta));
        Ok(meta)
    }

    /// The schedule triggers of a published revision, parsed once per process.
    pub(crate) fn schedules(&self, revision: &Revision) -> Result<Arc<[Scheduled]>, InvokeError> {
        if let Some(schedules) = lock(&self.schedules).get(&revision.digest) {
            return Ok(Arc::clone(schedules));
        }
        let schedules: Arc<[Scheduled]> = scheduled(self.meta(revision)?.as_ref()).into();
        let mut cached = lock(&self.schedules);
        if cached.len() >= MAX_METAS {
            cached.clear();
        }
        cached.insert(revision.digest.clone(), Arc::clone(&schedules));
        Ok(schedules)
    }

    /// Validates `bundle`, installs the app on its first publish, and makes the bundle its
    /// active revision if the active one is still `expected`, its roles bound as `bindings`
    /// says. The bindings and the compiled UI are written, for the new revision, before the
    /// active revision changes: a crash between the two leaves the old revision active, and it
    /// keeps only the bindings it would grant the same way. A revision may move the app's state
    /// version forward but never back. What is published is exactly what was validated. The
    /// first publish of a name installs it afresh in General while holding the active file,
    /// dropping what an uninstall a crash interrupted left of an earlier installation. Blocks.
    pub fn publish(
        &self,
        bundle: &Bundle,
        expected: Option<&str>,
        bindings: &[AppBinding],
    ) -> Result<Published, InvokeError> {
        self.publish_checked(GENERAL, bundle, expected, bindings, None)
    }

    /// As [`publish`](Self::publish), installing a new app in `space`, only while the app's
    /// roles are still bound as `read`, the bindings the change was planned from: a role bound
    /// otherwise since is not overwritten.
    pub fn publish_over(
        &self,
        space: SpaceId,
        bundle: &Bundle,
        expected: Option<&str>,
        bindings: &[AppBinding],
        read: &[AppBinding],
    ) -> Result<Published, InvokeError> {
        self.publish_checked(space, bundle, expected, bindings, Some(read))
    }

    fn publish_checked(
        &self,
        space: SpaceId,
        bundle: &Bundle,
        expected: Option<&str>,
        bindings: &[AppBinding],
        read: Option<&[AppBinding]>,
    ) -> Result<Published, InvokeError> {
        let report = validate(bundle)?;
        let Some(meta) = report.meta.as_ref().filter(|_| report.is_ok()) else {
            return Err(InvokeError::Invalid(render(&report.diagnostics)));
        };
        if !report.ui.is_empty() {
            self.store
                .save_ui_build(&meta.name, &bundle.digest(), &ui::abi()?, &report.ui)?;
        }
        let installed = Cell::new(None);
        let published = self.store.publish(bundle, expected, |revision| {
            if let Some(read) = read {
                self.still_bound(&meta.name, read)?;
            }
            let installation = match expected {
                None => self.database().reinstall_app(&meta.name, space)?,
                Some(_) => self.install(&meta.name)?.id,
            };
            self.admit_state_version(&meta.name, revision)?;
            self.bind_all(installation, revision, bindings)?;
            installed.set(Some(installation));
            Ok::<_, InvokeError>(())
        })?;
        let installation = installed
            .get()
            .ok_or_else(|| InvokeError::NotInstalled(meta.name.clone()))?;
        let database = self.database();
        database.raise_app_state_version(installation, meta.state_version.into())?;
        database.retain_app_trigger_pauses(installation, &trigger_names(meta))?;
        Ok(published)
    }

    /// Switches the app back to `digest` from its history if the active revision is still
    /// `expected` and its roles still bound as `read`, the bindings the rollback was planned
    /// from, its roles bound as `bindings` says, written as a publish writes them, unless
    /// `digest` expects an older state version than the installed state has.
    pub fn rollback(
        &self,
        name: &str,
        digest: &str,
        expected: &str,
        bindings: &[AppBinding],
        read: &[AppBinding],
    ) -> Result<Published, InvokeError> {
        let installation = self.installation(name)?;
        let published = self.store.rollback(name, digest, expected, |revision| {
            self.still_bound(name, read)?;
            self.admit_state_version(name, revision)?;
            self.bind_all(installation.id, revision, bindings)
        })?;
        let revision = self.store.revision(name, Some(digest))?;
        let meta = self.meta(&revision)?;
        let database = self.database();
        database.raise_app_state_version(installation.id, revision.state_version.into())?;
        database.retain_app_trigger_pauses(installation.id, &trigger_names(&meta))?;
        Ok(published)
    }

    /// Removes the app, if its active revision is still `expected`: its revisions first, so
    /// nothing runs it any more, then the installation read before, with its state, runs,
    /// bindings, occurrences and pauses. A crash between the two leaves an installation no
    /// revision names, which nothing lists or runs, the next publish of the name replaces, and
    /// an uninstall sent again removes. An installation a publish made since stays.
    pub fn uninstall(&self, name: &str, expected: &str) -> Result<(), InvokeError> {
        let installation = self.installation(name)?;
        match self.store.remove(name, expected) {
            Err(StoreError::Conflict { found: None, .. }) | Ok(()) => {}
            Err(error) => return Err(error.into()),
        }
        match self.database().uninstall_app(installation.id) {
            Ok(()) | Err(AppError::NotInstalled(_)) => Ok(()),
            Err(error) => Err(error.into()),
        }
    }

    /// Refuses unless the app's roles are bound as `read`.
    fn still_bound(&self, name: &str, read: &[AppBinding]) -> Result<(), InvokeError> {
        match self.bindings(name)? == read {
            true => Ok(()),
            false => Err(InvokeError::BindingsChanged(name.to_owned())),
        }
    }

    /// Replaces every binding of the app with `bindings`, each for `revision`.
    fn bind_all(
        &self,
        app: AppId,
        revision: &Revision,
        bindings: &[AppBinding],
    ) -> Result<(), InvokeError> {
        let tagged: Vec<AppBinding> = bindings
            .iter()
            .map(|binding| AppBinding {
                revision: revision.digest.clone(),
                ..binding.clone()
            })
            .collect();
        Ok(self.database().set_app_bindings(app, &tagged)?)
    }

    /// The installed app's roles and the connections they are bound to.
    pub fn bindings(&self, name: &str) -> Result<Vec<AppBinding>, InvokeError> {
        let database = self.database();
        match database.app_installation(name)? {
            Some(installation) => Ok(database.app_bindings(installation.id)?),
            None => Ok(Vec::new()),
        }
    }

    /// Binds one role of the installed app, in place of its binding, if the app is still active
    /// at `binding.revision`, the revision the binding was made for and the prompt showed.
    pub fn bind(&self, name: &str, binding: &AppBinding) -> Result<(), InvokeError> {
        let installation = self.installation(name)?;
        let active = self
            .store
            .active(name)?
            .ok_or_else(|| StoreError::NotPublished(name.to_owned()))?;
        if active.digest != binding.revision {
            return Err(InvokeError::RevisionChanged {
                name: name.to_owned(),
                expected: binding.revision.clone(),
                active: active.digest,
            });
        }
        Ok(self.database().bind_app_role(installation.id, binding)?)
    }

    /// Every installed app with an active revision, as other processes left it too: the active
    /// revision is read from disk and the state clock from the database on every call. Blocks.
    pub fn clocks(&self) -> Result<Vec<AppClock>, InvokeError> {
        let installations = self.database().app_installations()?;
        let mut clocks = Vec::with_capacity(installations.len());
        for installation in installations {
            if let Some(revision) = self.store.active(&installation.name)? {
                clocks.push(AppClock {
                    name: installation.name,
                    revision: revision.digest,
                    state_clock: installation.state_clock,
                    activity_clock: installation.activity_clock,
                });
            }
        }
        Ok(clocks)
    }

    /// Whether `revision` has a UI.
    pub fn has_ui(&self, revision: &Revision) -> Result<bool, InvokeError> {
        Ok(self.store.holds(revision, UI_ENTRY)?)
    }

    /// The compiled UI modules of the app's published `revision`, `None` when it has no UI.
    /// Modules a compiler of another ABI built are compiled again and kept. Blocks.
    pub fn ui(
        &self,
        name: &str,
        revision: &Revision,
    ) -> Result<Option<Arc<UiModules>>, InvokeError> {
        if let Some(modules) = lock(&self.uis).get(&revision.digest) {
            return Ok(Some(Arc::clone(modules)));
        }
        if !self.has_ui(revision)? {
            return Ok(None);
        }
        let abi = ui::abi()?;
        let modules = match self.store.ui_build(name, &revision.digest, &abi)? {
            Some(modules) => modules,
            None => {
                let bundle = self.store.bundle(revision)?;
                let modules = ui::compile(&bundle, &UiLimits::default())?
                    .map_err(|refusals| InvokeError::Invalid(render(&refusals)))?;
                self.store
                    .save_ui_build(name, &revision.digest, &abi, &modules)?;
                modules
            }
        };
        let modules = Arc::new(modules);
        let mut uis = lock(&self.uis);
        if uis.len() >= MAX_UIS {
            uis.clear();
        }
        uis.insert(revision.digest.clone(), Arc::clone(&modules));
        Ok(Some(modules))
    }

    /// What a web UI call of `tool` of the app at `revision`, which must be active, runs with.
    /// Blocks.
    pub fn ui_authority(
        &self,
        name: &str,
        tool: &str,
        revision: &str,
    ) -> Result<UiAuthority, InvokeError> {
        let installation = self.installation(name)?;
        let active = self.active_revision(name, revision)?;
        let program = self.program(&active)?;
        let spec = tool_spec(program.meta(), tool)?;
        let bindings = self.bindings_for(&active, program.meta(), installation.id)?;
        let granted: Vec<Value> = bindings
            .iter()
            .map(|binding| {
                json!([
                    binding.role,
                    binding.service,
                    binding.connection,
                    binding.identity,
                    binding.methods
                ])
            })
            .collect();
        let authority = json!({
            "tool": spec,
            "uses": program.meta().uses,
            "code": program.source_digest(),
            "bindings": granted,
        });
        Ok(UiAuthority {
            installation: installation.id,
            revision: active,
            bindings,
            fingerprint: sha256_hex(&[canonical_json(&authority).as_bytes()]),
        })
    }

    /// Whether the user approved the web UI calling `tool` without asking for exactly
    /// `authority`: any change to the tool, the app's `uses`, its code or its bindings since
    /// takes the approval back.
    pub fn ui_tool_approved(
        &self,
        tool: &str,
        authority: &UiAuthority,
    ) -> Result<bool, InvokeError> {
        let approved = self
            .database()
            .app_ui_approval(authority.installation, tool)?;
        Ok(approved.is_some_and(|approved| approved == authority.fingerprint))
    }

    /// Remembers that the user approved the web UI calling `tool` without asking, as long as
    /// its authority stays `authority`.
    pub fn approve_ui_tool(&self, tool: &str, authority: &UiAuthority) -> Result<(), InvokeError> {
        Ok(self.database().approve_app_ui_tool(
            authority.installation,
            tool,
            &authority.fingerprint,
        )?)
    }

    /// Calls `tool` of the installed app `name` on its active revision, which must still be
    /// `expected_revision`, the one the caller approved. Blocks the calling thread for the
    /// whole call.
    pub fn invoke(
        &self,
        name: &str,
        tool: &str,
        input: Value,
        expected_revision: &str,
        caller: Caller<'_>,
        host: &dyn AppHost,
    ) -> Result<Invocation, InvokeError> {
        self.run(name, tool, input, expected_revision, None, caller, host)
    }

    /// [`Self::invoke`] from the web UI with exactly the connections of `authority`, which the
    /// user was shown, rather than the bindings as they stand now. Blocks.
    pub fn invoke_ui(
        &self,
        name: &str,
        tool: &str,
        input: Value,
        authority: &UiAuthority,
        caller: Caller<'_>,
        host: &dyn AppHost,
    ) -> Result<Invocation, InvokeError> {
        self.run(
            name,
            tool,
            input,
            &authority.revision.digest,
            Some(&authority.bindings),
            caller,
            host,
        )
    }

    #[expect(clippy::too_many_arguments)]
    fn run(
        &self,
        name: &str,
        tool: &str,
        input: Value,
        expected_revision: &str,
        bindings: Option<&[AppBinding]>,
        caller: Caller<'_>,
        host: &dyn AppHost,
    ) -> Result<Invocation, InvokeError> {
        let installation = self.installation(name)?;
        let revision = self.active_revision(name, expected_revision)?;
        let state_version = self.settle_state_version(&installation, &revision)?;
        let program = self.program(&revision)?;
        let spec = tool_spec(program.meta(), tool)?;
        self.check_input(&program, spec, &input)?;
        let input_digest = sha256_hex(&[canonical_json(&input).as_bytes()]);
        let run = self.database().begin_app_run(RunStart {
            installation: installation.id,
            revision: &revision.digest,
            tool,
            principal: caller.principal,
            principal_id: caller.id,
            input_digest: Some(&input_digest),
        })?;
        let read;
        let bindings = match bindings {
            Some(bindings) => bindings,
            None => {
                read = self.bindings_for(&revision, program.meta(), installation.id)?;
                &read
            }
        };
        let execution = execute(Call {
            program: &program,
            tool: spec,
            input,
            committed: self.stored(installation.id),
            host,
            limits: &self.limits,
            bindings,
            handler: false,
        });
        self.finish(run, revision.digest, state_version, execution)
    }

    /// The app's active revision, refused when it is not `expected`.
    fn active_revision(&self, name: &str, expected: &str) -> Result<Revision, InvokeError> {
        let active = self
            .store
            .active(name)?
            .ok_or_else(|| StoreError::NotPublished(name.to_owned()))?;
        if active.digest != expected {
            return Err(InvokeError::RevisionChanged {
                name: name.to_owned(),
                expected: expected.to_owned(),
                active: active.digest,
            });
        }
        Ok(active)
    }

    /// The bindings a call on `revision` may use. A binding made for another revision, as a
    /// publish interrupted between writing the bindings and switching the revision leaves, counts
    /// only for a role `meta` declares with the binding's service and exactly the writes it
    /// grants, or a messaging name `meta` still lists; any other role counts as unbound, so its
    /// calls are refused.
    pub(crate) fn bindings_for(
        &self,
        revision: &Revision,
        meta: &AppMeta,
        app: AppId,
    ) -> Result<Vec<AppBinding>, InvokeError> {
        let mut bindings = self.database().app_bindings(app)?;
        bindings.retain(|binding| holds(binding, revision, meta));
        Ok(bindings)
    }

    /// Calls a read-only `tool` of `bundle` against the state `state` names. Nothing is
    /// recorded, and the draft never receives a secret or reaches a connection: unpublished code
    /// was never approved to use either. Blocks.
    pub fn try_draft(
        &self,
        bundle: &Bundle,
        tool: &str,
        input: Value,
        state: TrialState,
        host: &dyn AppHost,
    ) -> Result<Trial, InvokeError> {
        let program = Program::compile(bundle.source()?)?;
        let spec = tool_spec(program.meta(), tool)?;
        if !spec.read_only {
            return Err(InvokeError::NotReadOnly(tool.to_owned()));
        }
        self.check_input(&program, spec, &input)?;
        let installation = match state {
            TrialState::Empty => None,
            TrialState::Installed => self.database().app_installation(&program.meta().name)?,
        };
        let committed: Box<dyn Committed> = match installation {
            Some(installation) => self.stored(installation.id),
            None => Box::new(Memory::default()),
        };
        let execution = execute(Call {
            program: &program,
            tool: spec,
            input,
            committed,
            host: &WithoutSecrets(host),
            limits: &self.limits,
            bindings: &stand_ins(&program.meta().uses),
            handler: false,
        });
        Ok(Trial {
            result: execution.end,
            effects: execution.effects,
            logs: execution.logs,
        })
    }

    /// Up to `limit` of the app's runs, at most [`MAX_RUNS_PAGE`], newest first, before the run
    /// `before` when given.
    pub fn runs(
        &self,
        name: &str,
        before: Option<AppRunId>,
        limit: usize,
    ) -> Result<Vec<RunRecord>, InvokeError> {
        let installation = self.installation(name)?;
        Ok(self
            .database()
            .app_runs(installation.id, before, limit.min(MAX_RUNS_PAGE))?)
    }

    /// The app's run `run`, `None` when it has none such.
    pub fn run_record(&self, name: &str, run: AppRunId) -> Result<Option<RunRecord>, InvokeError> {
        let installation = self.installation(name)?;
        Ok(self.database().app_run(installation.id, run)?)
    }

    /// Up to `limit` of the occurrences of the app's `trigger`, at most [`MAX_RUNS_PAGE`], the
    /// latest first, before the place `before` names when given.
    pub fn occurrences(
        &self,
        name: &str,
        trigger: &str,
        before: Option<OccurrenceCursor>,
        limit: usize,
    ) -> Result<Vec<OccurrenceRecord>, InvokeError> {
        let installation = self.installation(name)?;
        Ok(self.database().app_occurrences(
            installation.id,
            Some(trigger),
            before,
            limit.min(MAX_RUNS_PAGE),
        )?)
    }

    /// Records that `session` checked out or published the installed app, as `kind` says.
    pub fn record_session_use(
        &self,
        name: &str,
        session: &str,
        kind: SourceUse,
    ) -> Result<(), InvokeError> {
        let installation = self.installation(name)?;
        self.database()
            .record_app_session_use(installation.id, session, kind)?;
        Ok(())
    }

    /// Up to `limit` sessions, at most [`MAX_RUNS_PAGE`], that called the app's tools, checked
    /// it out or published it, the one that did so last first.
    pub fn session_users(&self, name: &str, limit: usize) -> Result<Vec<SessionUser>, InvokeError> {
        let installation = self.installation(name)?;
        Ok(self
            .database()
            .app_session_users(installation.id, limit.min(MAX_RUNS_PAGE))?)
    }

    /// The state version a call on `revision` runs against. The database decides: a revision
    /// ahead of the installed state raises it, as a publish interrupted before it could would
    /// have, and a revision behind it is refused.
    pub(crate) fn settle_state_version(
        &self,
        installation: &Installation,
        revision: &Revision,
    ) -> Result<u64, InvokeError> {
        let wanted = u64::from(revision.state_version);
        let installed = match wanted > installation.state_version {
            true => self
                .database()
                .raise_app_state_version(installation.id, wanted)?,
            false => installation.state_version,
        };
        if installed != wanted {
            return Err(InvokeError::StateVersion {
                installed,
                revision: revision.state_version,
            });
        }
        Ok(installed)
    }

    /// Refuses a revision that expects an older state version than the installed app has.
    fn admit_state_version(&self, name: &str, revision: &Revision) -> Result<(), InvokeError> {
        let Some(installation) = self.database().app_installation(name)? else {
            return Ok(());
        };
        if u64::from(revision.state_version) < installation.state_version {
            return Err(InvokeError::StateVersion {
                installed: installation.state_version,
                revision: revision.state_version,
            });
        }
        Ok(())
    }

    pub(crate) fn finish(
        &self,
        run: AppRunId,
        revision: String,
        state_version: u64,
        execution: Execution,
    ) -> Result<Invocation, InvokeError> {
        let Execution {
            end,
            effects,
            logs,
            writes,
        } = execution;
        let effects_json = serde_json::to_string(&effects).ok();
        let (status, outcome) = match &end {
            Ok(result) => (
                RunEnd::Completed,
                json!({
                    "result_bytes": result.to_string().len(),
                    "logs": logs,
                }),
            ),
            Err(error) => (
                match error.kind {
                    ErrorKind::Capability | ErrorKind::ReadOnly => RunEnd::Refused,
                    _ => RunEnd::Failed,
                },
                json!({ "error": error, "logs": logs }),
            ),
        };
        let finished = self.database().finish_app_run(
            run,
            RunFinish {
                status,
                effects: effects_json,
                outcome: Some(outcome.to_string()),
                writes,
                state_version,
            },
            self.limits.state_bytes,
        )?;
        match (finished, end) {
            (FinishOutcome::Refused(refusal), _) => Err(InvokeError::State { run, refusal }),
            (FinishOutcome::Applied, Err(error)) => Err(InvokeError::Failed { run, error }),
            (FinishOutcome::Applied, Ok(result)) => Ok(Invocation {
                run,
                revision,
                result,
                effects,
                logs,
            }),
        }
    }

    fn check_input(
        &self,
        program: &Program,
        tool: &ToolSpec,
        input: &Value,
    ) -> Result<(), InvokeError> {
        let bytes = input.to_string().len();
        if bytes > self.limits.max_input_bytes {
            return Err(InvokeError::InputTooLarge {
                bytes,
                limit: self.limits.max_input_bytes,
            });
        }
        let errors = program.input_errors(&tool.name, input, MAX_SCHEMA_ERRORS);
        if !errors.is_empty() {
            return Err(InvokeError::InvalidInput(errors));
        }
        Ok(())
    }

    /// The compiled revision, read and checked against its digest, compiled once per process.
    pub(crate) fn program(&self, revision: &Revision) -> Result<Arc<Program>, InvokeError> {
        if let Some(program) = lock(&self.programs).get(&revision.digest) {
            return Ok(Arc::clone(program));
        }
        let bundle = self.store.bundle(revision)?;
        let program = Arc::new(Program::compile(bundle.source()?)?);
        let mut programs = lock(&self.programs);
        if programs.len() >= MAX_PROGRAMS {
            programs.clear();
        }
        programs.insert(revision.digest.clone(), Arc::clone(&program));
        Ok(program)
    }

    fn install(&self, name: &str) -> Result<Installation, InvokeError> {
        let database = self.database();
        if let Some(installation) = database.app_installation(name)? {
            return Ok(installation);
        }
        match database.install_app(name) {
            Ok(_) | Err(AppError::NameTaken(_)) => {}
            Err(error) => return Err(error.into()),
        }
        database
            .app_installation(name)?
            .ok_or_else(|| InvokeError::NotInstalled(name.to_owned()))
    }

    pub(crate) fn installation(&self, name: &str) -> Result<Installation, InvokeError> {
        self.database()
            .app_installation(name)?
            .ok_or_else(|| InvokeError::NotInstalled(name.to_owned()))
    }

    pub(crate) fn stored(&self, app: AppId) -> Box<dyn Committed> {
        Box::new(Stored {
            database: Arc::clone(&self.database),
            app,
        })
    }

    pub(crate) fn database(&self) -> MutexGuard<'_, SessionDatabase> {
        lock(&self.database)
    }
}

fn tool_spec<'a>(meta: &'a AppMeta, tool: &str) -> Result<&'a ToolSpec, InvokeError> {
    meta.tool(tool).ok_or_else(|| InvokeError::UnknownTool {
        app: meta.name.clone(),
        tool: tool.to_owned(),
    })
}

/// Whether `binding` counts for a call on `revision`, as [`Apps::bindings_for`] keeps it.
pub fn holds(binding: &AppBinding, revision: &Revision, meta: &AppMeta) -> bool {
    binding.revision == revision.digest
        || (binding.service == SESSION_SERVICE
            && meta.uses.message_targets().contains(&binding.role))
        || (binding.service == MCP_SERVICE
            && meta.uses.mcp_role(&binding.role).is_some_and(|declared| {
                declared.tools.iter().all(|tool| {
                    binding
                        .methods
                        .iter()
                        .any(|granted| granted_tool(granted).0 == tool)
                })
            }))
        || meta.uses.role(&binding.role).is_some_and(|declared| {
            declared.service == binding.service
                && declared
                    .write
                    .iter()
                    .map(|method| method.as_str())
                    .eq(binding.methods.iter().map(String::as_str))
        })
}

pub(crate) fn trigger_names(meta: &AppMeta) -> Vec<&str> {
    meta.triggers
        .iter()
        .map(|trigger| trigger.name.as_str())
        .collect()
}

fn render(diagnostics: &[Diagnostic]) -> String {
    diagnostics
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n")
}

pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::{AppBinding, MCP_SERVICE, Revision, holds};
    use crate::meta::parse_app;

    const ROLE: &str = "tracker";
    const LIST: &str = "list_issues";
    const CREATE_WRITE: &str = "create_issue*";

    #[test_case(&[LIST], &[LIST] => true ; "same_tools")]
    #[test_case(&[LIST], &[LIST, CREATE_WRITE] => true ; "fewer_tools")]
    #[test_case(&[LIST, "create_issue"], &[LIST, CREATE_WRITE] => true ; "write_mark_ignored")]
    #[test_case(&[LIST, "create_issue"], &[LIST] => false ; "an_ungranted_tool")]
    fn an_mcp_binding_holds_for_another_revision_that_reaches_no_further(
        declared: &[&str],
        granted: &[&str],
    ) -> bool {
        let tools = declared
            .iter()
            .map(|tool| format!("\"{tool}\""))
            .collect::<Vec<_>>()
            .join(", ");
        let source = format!(
            "export const meta = {{ name: \"issues\", description: \"Issues\", tools: {{ run: {{ description: \"Run\", input: {{ type: \"object\" }} }} }}, uses: {{ mcp: {{ {ROLE}: {{ tools: [{tools}] }} }} }} }};\nexport async function run() {{}}\n"
        );
        let meta = parse_app(&source).unwrap().meta;
        let binding = AppBinding {
            role: ROLE.to_owned(),
            service: MCP_SERVICE.to_owned(),
            connection: ROLE.to_owned(),
            label: ROLE.to_owned(),
            identity: String::new(),
            methods: granted.iter().map(|tool| (*tool).to_owned()).collect(),
            revision: "earlier".to_owned(),
            granted_at: 0,
        };
        let revision = Revision {
            digest: "later".to_owned(),
            tree: String::new(),
            published_at: 0,
            state_version: 0,
        };
        holds(&binding, &revision, &meta)
    }
}
