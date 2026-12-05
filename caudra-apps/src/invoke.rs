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

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use caudra_storage::StateDir;
use caudra_storage::apps::{
    AppBinding, AppError, FinishOutcome, Installation, Principal, RunEnd, RunFinish, RunRecord,
    RunStart, StateRefusal,
};
use caudra_storage::id::{AppId, AppRunId};
use caudra_storage::sessions::SessionDatabase;
use serde::Serialize;
use serde_json::{Value, json};
use workcell_js_runtime::{canonical_json, sha256_hex};

use crate::bindings::stand_ins;
use crate::bundle::{Bundle, BundleError};
use crate::engine::{
    AppLimits, Call, Effect, EngineError, ErrorKind, Execution, Program, ToolError, execute,
};
use crate::host::{AppHost, WithoutSecrets};
use crate::meta::{AppMeta, ToolSpec, parse_app};
use crate::state::{Committed, Memory, Stored};
use crate::store::{Published, Revision, RevisionStore, StoreError};
use crate::validate::{Report, validate};

const APPS_DIR: &str = "apps";
/// Compiled revisions kept in memory.
const MAX_PROGRAMS: usize = 64;
/// Parsed revision headers kept in memory.
const MAX_METAS: usize = 256;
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
        })
    }

    pub fn store(&self) -> &RevisionStore {
        &self.store
    }

    pub fn limits(&self) -> &AppLimits {
        &self.limits
    }

    /// Every installed app that has an active revision, by name.
    pub fn installed(&self) -> Result<Vec<Installed>, InvokeError> {
        let names: Vec<String> = self
            .database()
            .app_installations()?
            .into_iter()
            .map(|installation| installation.name)
            .collect();
        let mut installed = Vec::with_capacity(names.len());
        for name in names {
            if let Some(app) = self.active(&name)? {
                installed.push(app);
            }
        }
        Ok(installed)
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

    /// Validates `bundle`, installs the app on its first publish, and makes the bundle its
    /// active revision if the active one is still `expected`, its roles bound as `bindings`
    /// says. The bindings are written, for the new revision, before the active revision
    /// changes: a crash between the two leaves the old revision active, and it keeps only the
    /// bindings it would grant the same way. A revision may move the app's state version
    /// forward but never back. What is published is exactly what was validated. Blocks.
    pub fn publish(
        &self,
        bundle: &Bundle,
        expected: Option<&str>,
        bindings: &[AppBinding],
    ) -> Result<Published, InvokeError> {
        let report = validate(bundle)?;
        let Some(meta) = report.meta.as_ref().filter(|_| report.is_ok()) else {
            return Err(InvokeError::Invalid(render(&report)));
        };
        let installation = self.install(&meta.name)?;
        let published = self.store.publish(bundle, expected, |revision| {
            self.admit_state_version(&meta.name, revision)?;
            self.bind_all(installation.id, revision, bindings)
        })?;
        self.database()
            .raise_app_state_version(installation.id, meta.state_version.into())?;
        Ok(published)
    }

    /// Switches the app back to `digest` from its history if the active revision is still
    /// `expected`, its roles bound as `bindings` says, written as a publish writes them, unless
    /// `digest` expects an older state version than the installed state has.
    pub fn rollback(
        &self,
        name: &str,
        digest: &str,
        expected: &str,
        bindings: &[AppBinding],
    ) -> Result<Published, InvokeError> {
        let installation = self.installation(name)?;
        let published = self.store.rollback(name, digest, expected, |revision| {
            self.admit_state_version(name, revision)?;
            self.bind_all(installation.id, revision, bindings)
        })?;
        let revision = self.store.revision(name, Some(digest))?;
        self.database()
            .raise_app_state_version(installation.id, revision.state_version.into())?;
        Ok(published)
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
        let installation = self.installation(name)?;
        let revision = self
            .store
            .active(name)?
            .ok_or_else(|| StoreError::NotPublished(name.to_owned()))?;
        if revision.digest != expected_revision {
            return Err(InvokeError::RevisionChanged {
                name: name.to_owned(),
                expected: expected_revision.to_owned(),
                active: revision.digest,
            });
        }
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
        let bindings = self.bindings_for(&revision, program.meta(), installation.id)?;
        let execution = execute(Call {
            program: &program,
            tool: spec,
            input,
            committed: self.stored(installation.id),
            host,
            limits: &self.limits,
            bindings: &bindings,
        });
        self.finish(run, revision.digest, state_version, execution)
    }

    /// The bindings a call on `revision` may use. A binding made for another revision, as a
    /// publish interrupted between writing the bindings and switching the revision leaves, counts
    /// only for a role `meta` declares with the binding's service and exactly the writes it
    /// grants; any other role counts as unbound, so its calls are refused.
    fn bindings_for(
        &self,
        revision: &Revision,
        meta: &AppMeta,
        app: AppId,
    ) -> Result<Vec<AppBinding>, InvokeError> {
        let mut bindings = self.database().app_bindings(app)?;
        bindings.retain(|binding| {
            binding.revision == revision.digest
                || meta.uses.role(&binding.role).is_some_and(|declared| {
                    declared.service == binding.service
                        && declared
                            .write
                            .iter()
                            .map(|method| method.as_str())
                            .eq(binding.methods.iter().map(String::as_str))
                })
        });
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
            bindings: &stand_ins(&program.meta().uses.connections),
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

    /// The state version a call on `revision` runs against. The database decides: a revision
    /// ahead of the installed state raises it, as a publish interrupted before it could would
    /// have, and a revision behind it is refused.
    fn settle_state_version(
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

    fn finish(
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
    fn program(&self, revision: &Revision) -> Result<Arc<Program>, InvokeError> {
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

    fn installation(&self, name: &str) -> Result<Installation, InvokeError> {
        self.database()
            .app_installation(name)?
            .ok_or_else(|| InvokeError::NotInstalled(name.to_owned()))
    }

    fn stored(&self, app: AppId) -> Box<dyn Committed> {
        Box::new(Stored {
            database: Arc::clone(&self.database),
            app,
        })
    }

    fn database(&self) -> MutexGuard<'_, SessionDatabase> {
        lock(&self.database)
    }
}

fn tool_spec<'a>(meta: &'a AppMeta, tool: &str) -> Result<&'a ToolSpec, InvokeError> {
    meta.tool(tool).ok_or_else(|| InvokeError::UnknownTool {
        app: meta.name.clone(),
        tool: tool.to_owned(),
    })
}

fn render(report: &Report) -> String {
    report
        .diagnostics
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n")
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
