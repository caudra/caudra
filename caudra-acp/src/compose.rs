//! `_caudra/changeRequest/compose`: the title and description of a change request, which the
//! session's model writes from what git says of the branches in the session's directory. Like
//! `_caudra/btw/ask` it is a side request: nothing enters the transcript, and what it spent is
//! the session's. `$/cancel_request` stops it.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agent_client_protocol_schema::v1::{Error as AcpError, SessionId};
use caudra_agent::agent::compose::{self, ComposeInput, ComposeOutcome, Composed};
use caudra_agent::session::control::{
    ClientSpend, ControlCapabilities, SessionCommand, SessionControl, UnsupportedControl,
};
use caudra_agent::worktree::git::{Git, GitError};
use caudra_agent::{CancelToken, CancelTrigger};
use caudra_providers::model::Model;
use caudra_providers::provider::{Provider, from_model_async};
use caudra_providers::{AgentError, Timeouts};
use caudra_storage::usage_ledger::LedgerPurpose;
use caudra_terminal_host::bounded_process::ProcessGroups;
use serde::Deserialize;
use serde_json::Value;
use tracing::warn;

use crate::dispatch::ext_response;
use crate::errors::{
    agent_failure, invalid_request, invalid_target, parse_params, request_cancelled,
};
use crate::locked;
use crate::outbound::Caller;
use crate::server::Server;

pub(crate) const CHANGE_REQUEST_COMPOSE: &str = "_caudra/changeRequest/compose";
pub(crate) const COMPOSE_FEATURE: &str = "changeRequestCompose";
pub(crate) const INVALID_BRANCH: &str = "That branch name cannot be used";
pub(crate) const INVALID_NOUN: &str = "Name the kind of change request, such as pull request";
pub(crate) const TEMPLATE_TOO_LARGE: &str = "The template is over 64 KiB";
pub(crate) const NOT_ON_THIS_MACHINE: &str =
    "Only a session that runs on this machine can generate the text";
pub(crate) const NO_SUCH_BRANCH: &str = "There is no branch here named";
pub(crate) const NO_COMMITS: &str = "The head branch has no commits that the base branch lacks";
pub(crate) const GIT_FAILED: &str = "Git could not read the changes";
pub(crate) const UNREADABLE: &str = "The model did not answer with a title and description";
pub(crate) const SPEND_UNRECORDED: &str =
    "This session cannot record what generating the text would spend";
const MAX_BRANCH_BYTES: usize = 256;
const MAX_NOUN_CHARS: usize = 64;
const MAX_TEMPLATE_BYTES: usize = 64 * 1024;
const OPTION_PREFIX: char = '-';
const ORIGIN: &str = "origin";
const REMOTES_PREFIX: &str = "refs/remotes";
const LOG_FORMAT: &str = "--format=%s%n%n%b%n";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Compose {
    session_id: SessionId,
    base: String,
    head: String,
    #[serde(default)]
    template: Option<String>,
    noun: String,
}

impl Compose {
    fn validated(&self) -> Result<(), AcpError> {
        for branch in [&self.base, &self.head] {
            let usable = !branch.is_empty()
                && branch.len() <= MAX_BRANCH_BYTES
                && !branch.starts_with(OPTION_PREFIX)
                && !branch.chars().any(|c| c.is_control() || c.is_whitespace());
            if !usable {
                return Err(invalid_target(INVALID_BRANCH));
            }
        }
        let noun = self.noun.trim();
        if noun.is_empty()
            || noun.chars().count() > MAX_NOUN_CHARS
            || noun.chars().any(char::is_control)
        {
            return Err(invalid_target(INVALID_NOUN));
        }
        if self
            .template
            .as_ref()
            .is_some_and(|template| template.len() > MAX_TEMPLATE_BYTES)
        {
            return Err(invalid_target(TEMPLATE_TOO_LARGE));
        }
        Ok(())
    }
}

/// The requests composing in a session, which `$/cancel_request` stops by the caller that
/// asked, and the session's stop stops all of.
#[derive(Clone, Default)]
pub(crate) struct Composing(Arc<Mutex<Vec<Run>>>);

/// One request composing: what cancels its model request, and the git it runs.
struct Run {
    caller: Caller,
    trigger: CancelTrigger,
    groups: ProcessGroups,
}

impl Run {
    fn stop(self) {
        self.trigger.cancel();
        self.groups.stop_within(Duration::ZERO);
    }
}

impl Composing {
    fn start(&self, caller: Caller) -> (CancelToken, ProcessGroups) {
        let (trigger, cancel) = CancelToken::new();
        let groups = ProcessGroups::default();
        locked(&self.0).push(Run {
            caller,
            trigger,
            groups: groups.clone(),
        });
        (cancel, groups)
    }

    fn take(&self, caller: &Caller) -> Option<Run> {
        let mut composing = locked(&self.0);
        let index = composing.iter().position(|run| run.caller == *caller)?;
        Some(composing.swap_remove(index))
    }

    /// Stops what `caller` asked for, if it is still composing.
    pub(crate) fn cancel(&self, caller: &Caller) -> bool {
        self.take(caller).map(Run::stop).is_some()
    }

    /// Stops every request still composing, as the session stops.
    pub(crate) fn stop_all(&self) {
        let runs: Vec<Run> = locked(&self.0).drain(..).collect();
        runs.into_iter().for_each(Run::stop);
    }
}

/// What a compose reads and runs on, taken from the session as it stood when asked.
struct Job {
    cwd: PathBuf,
    model: Model,
    timeouts: Timeouts,
    request: Compose,
}

impl Job {
    async fn run(
        self,
        control: &dyn SessionControl,
        cancel: &CancelToken,
        groups: ProcessGroups,
    ) -> Result<Composed, AcpError> {
        let Self {
            cwd,
            mut model,
            timeouts,
            request,
        } = self;
        let input = smol::unblock(move || changes(&cwd, request, &groups)).await;
        if cancel.is_cancelled() {
            return Err(request_cancelled());
        }
        let input = input?;
        let provider = from_model_async(&mut model, timeouts)
            .await
            .map_err(|error| agent_failure(&error.to_string()))?;
        composed(&*provider, &model, &input, cancel, control).await
    }
}

impl Server {
    pub(crate) fn compose_change_request(&self, caller: Caller, raw: &Value) {
        let prepared = parse_params::<Compose>(raw).and_then(|request| {
            request.validated()?;
            let state = self.attached(&request.session_id, caller.connection)?;
            if state.remote {
                return Err(invalid_request(NOT_ON_THIS_MACHINE));
            }
            recording_spend(&state.owner.control().capabilities())?;
            Ok((state, request))
        });
        let (state, request) = match prepared {
            Ok(prepared) => prepared,
            Err(error) => return self.respond(caller, Err(error)),
        };
        let job = Job {
            cwd: state.cwd.clone(),
            model: state.model.clone(),
            timeouts: self.params.timeouts,
            request,
        };
        let (cancel, groups) = state.composing.start(caller.clone());
        let (composing, outbound, control) = (
            state.composing.clone(),
            state.outbound.clone(),
            state.owner.detached_control(),
        );
        state.owner.dispatch(async move {
            let result = job
                .run(&*control, &cancel, groups)
                .await
                .and_then(|composed| ext_response(&composed));
            composing.take(&caller);
            outbound.reply(caller, result);
        });
    }
}

/// Refuses to spend what the session could not record: the request would go unbilled.
fn recording_spend(capabilities: &ControlCapabilities) -> Result<(), AcpError> {
    if capabilities.supports(&UnsupportedControl::ClientSpend) {
        Ok(())
    } else {
        Err(invalid_request(SPEND_UNRECORDED))
    }
}

/// What git says in `cwd` of the changes `head` proposes for `base`, each command in a
/// process group of its own in `groups`, which a cancel or the session's stop kills.
fn changes(cwd: &Path, request: Compose, groups: &ProcessGroups) -> Result<ComposeInput, AcpError> {
    let git = Git::apart(cwd, Some(groups));
    let base = resolved(&git, &request.base)?;
    let head = resolved(&git, &request.head)?;
    let commits = git
        .read(
            "log",
            &[
                "log",
                "--no-color",
                "--no-merges",
                LOG_FORMAT,
                &format!("{base}..{head}"),
            ],
        )
        .map_err(git_failure)?;
    if commits.trim().is_empty() {
        return Err(invalid_request(NO_COMMITS));
    }
    let proposed = format!("{base}...{head}");
    let diff = |extra: &str| {
        git.read(
            "diff",
            &[
                "diff",
                "--no-color",
                "--no-ext-diff",
                "--no-textconv",
                extra,
                &proposed,
            ],
        )
        .map_err(git_failure)
    };
    Ok(ComposeInput {
        noun: request.noun.trim().to_owned(),
        stat: diff("--stat")?,
        patch: diff("--patch")?,
        commits,
        base: request.base,
        head: request.head,
        template: request.template,
    })
}

/// The commit `name` is: a branch or revision here, else a remote's branch, `origin` first,
/// as a base the remote knows and this clone never checked out.
fn resolved(git: &Git<'_>, name: &str) -> Result<String, AcpError> {
    match git.commit(name) {
        Ok(commit) => return Ok(commit),
        Err(error) if error.is_bad_input() => {}
        Err(error) => return Err(git_failure(error)),
    }
    let remotes = git.read("remote", &["remote"]).map_err(git_failure)?;
    let mut remotes: Vec<&str> = remotes.lines().collect();
    remotes.sort_by_key(|remote| *remote != ORIGIN);
    for remote in remotes {
        match git.commit(&format!("{REMOTES_PREFIX}/{remote}/{name}")) {
            Ok(commit) => return Ok(commit),
            Err(error) if error.is_bad_input() => {}
            Err(error) => return Err(git_failure(error)),
        }
    }
    Err(invalid_target(&format!("{NO_SUCH_BRANCH} {name}")))
}

fn git_failure(error: GitError) -> AcpError {
    invalid_request(&format!("{GIT_FAILED}: {error}"))
}

/// Bills what the request spent to the session, then reads its answer. A request that failed or
/// was cancelled bills nothing: providers report usage only with an answer, so neither a failed
/// attempt the request retried nor one that never answered has any to bill.
async fn composed(
    provider: &dyn Provider,
    model: &Model,
    input: &ComposeInput,
    cancel: &CancelToken,
    control: &dyn SessionControl,
) -> Result<Composed, AcpError> {
    let outcome = compose::compose(provider, model, input, cancel)
        .await
        .map_err(|error| match error {
            AgentError::Cancelled => request_cancelled(),
            error => agent_failure(&error.to_string()),
        })?;
    bill(control, &outcome);
    outcome.composed.ok_or_else(|| invalid_request(UNREADABLE))
}

fn bill(control: &dyn SessionControl, outcome: &ComposeOutcome) {
    let model = &outcome.model;
    let spend = ClientSpend {
        provider: model.provider.to_string(),
        account: None,
        model: model.id.clone(),
        purpose: LedgerPurpose::ChangeRequest,
        usage: outcome.usage,
        cost: model.billed_cost(&outcome.usage, false),
        billing: model.billing,
    };
    if let Err(error) = control.request(SessionCommand::ClientSpend(Box::new(spend)).into()) {
        warn!(%error, "change request text went unbilled");
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::process::Command;

    use agent_client_protocol_schema::v1::Error as AcpError;
    use caudra_agent::session::control::{SessionController, SessionRequest};
    use caudra_providers::provider::BoxFuture;
    use caudra_providers::{
        CacheKey, ContentBlock, Message, ModelInfo, ProviderEvent, RequestOptions, Role,
        StreamResponse, TokenUsage,
    };
    use flume::Sender;
    use serde_json::json;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;
    use crate::asks::ClientProfile;
    use crate::methods::{META_FEATURES, session_meta};
    use crate::test_support::{PROMPT_ID, SECOND_PROMPT_ID, SELECTED_SPEC, TestServer, caller};
    use crate::translate::META_NAMESPACE;

    const NOUN: &str = "pull request";
    const MAIN: &str = "main";
    const FEATURE: &str = "feature/backoff";
    const REMOTE_ONLY: &str = "trunk";
    const MISSING: &str = "nowhere";
    const FILE: &str = "upload.rs";
    const SUBJECT: &str = "Add retry backoff";
    const ADDED_LINE: &str = "let delay = backoff.next();";
    const TITLE: &str = "Add retry backoff to the uploader";
    const BODY: &str = "## Summary\n- Backs off from one second to thirty";
    const INPUT_TOKENS: u64 = 900;
    const CANCEL_REQUEST: &str = "$/cancel_request";

    fn git(dir: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args([
                "-c",
                "user.name=Caudra",
                "-c",
                "user.email=caudra@example.com",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "git {args:?}: {output:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    /// `main` with one commit, `feature/backoff` one commit ahead of it, and `trunk` known
    /// only as `origin/trunk`.
    fn repository() -> TempDir {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        git(root, &["init", "--quiet", "--initial-branch", MAIN]);
        fs::write(root.join(FILE), "fn upload() {}\n").unwrap();
        git(root, &["add", FILE]);
        git(root, &["commit", "--quiet", "-m", "Start the uploader"]);
        let start = git(root, &["rev-parse", "HEAD"]);
        git(
            root,
            &["remote", "add", ORIGIN, "https://example.com/uploader.git"],
        );
        git(
            root,
            &[
                "update-ref",
                &format!("{REMOTES_PREFIX}/{ORIGIN}/{REMOTE_ONLY}"),
                &start,
            ],
        );
        git(root, &["switch", "--quiet", "-c", FEATURE]);
        fs::write(
            root.join(FILE),
            format!("fn upload() {{\n    {ADDED_LINE}\n}}\n"),
        )
        .unwrap();
        git(root, &["commit", "--quiet", "-am", SUBJECT]);
        dir
    }

    fn request(base: &str, head: &str) -> Compose {
        Compose {
            session_id: SessionId::new("compose"),
            base: base.into(),
            head: head.into(),
            template: None,
            noun: format!("  {NOUN} "),
        }
    }

    #[test_case(MAIN ; "a_local_base")]
    #[test_case(REMOTE_ONLY ; "a_base_only_a_remote_has")]
    fn git_reads_the_commits_stat_and_patch_the_head_proposes(base: &str) {
        let repository = repository();

        let input = changes(
            repository.path(),
            request(base, FEATURE),
            &ProcessGroups::default(),
        )
        .unwrap();

        assert_eq!(input.noun, NOUN);
        assert_eq!((input.base.as_str(), input.head.as_str()), (base, FEATURE));
        assert!(input.commits.starts_with(SUBJECT), "{}", input.commits);
        assert!(input.stat.contains(FILE), "{}", input.stat);
        assert!(
            input.patch.contains(&format!("+    {ADDED_LINE}")),
            "{}",
            input.patch
        );
    }

    #[test_case(FEATURE, MAIN, NO_COMMITS.to_owned() ; "nothing_ahead")]
    #[test_case(MISSING, FEATURE, format!("{NO_SUCH_BRANCH} {MISSING}") ; "a_missing_branch")]
    fn git_refuses_what_it_cannot_describe(base: &str, head: &str, sentence: String) {
        let repository = repository();

        let refused = changes(
            repository.path(),
            request(base, head),
            &ProcessGroups::default(),
        )
        .unwrap_err();

        assert_eq!(refused.message, sentence);
    }

    /// Answers every request with its text.
    struct Answering(String);

    impl Provider for Answering {
        fn stream_message<'a>(
            &'a self,
            _: &'a Model,
            _: &'a [Message],
            _: &'a str,
            _: &'a Value,
            _: &'a Sender<ProviderEvent>,
            _: RequestOptions,
            _: Option<&'a CacheKey>,
        ) -> BoxFuture<'a, Result<StreamResponse, AgentError>> {
            Box::pin(async move {
                Ok(StreamResponse {
                    message: Message {
                        role: Role::Assistant,
                        content: vec![ContentBlock::Text {
                            text: self.0.clone(),
                        }],
                        ..Default::default()
                    },
                    usage: TokenUsage {
                        input: INPUT_TOKENS,
                        ..Default::default()
                    },
                    ..Default::default()
                })
            })
        }

        fn list_models(&self) -> BoxFuture<'_, Result<Vec<ModelInfo>, AgentError>> {
            Box::pin(async { Ok(Vec::new()) })
        }
    }

    fn composing(answer: String) -> (Result<Composed, AcpError>, Vec<ClientSpend>) {
        let (control, requests) =
            SessionController::channel(ControlCapabilities::matching(|_| true));
        let input = ComposeInput {
            noun: NOUN.into(),
            base: MAIN.into(),
            head: FEATURE.into(),
            commits: SUBJECT.into(),
            stat: FILE.into(),
            patch: ADDED_LINE.into(),
            template: None,
        };
        let model = Model::from_spec(SELECTED_SPEC).unwrap();
        let result = smol::block_on(composed(
            &Answering(answer),
            &model,
            &input,
            &CancelToken::none(),
            &control,
        ));
        let spent = requests
            .drain()
            .filter_map(|request| match request {
                SessionRequest::Command(SessionCommand::ClientSpend(spend)) => Some(*spend),
                _ => None,
            })
            .collect();
        (result, spent)
    }

    #[test]
    fn the_model_writes_the_text_and_the_session_is_billed() {
        let (result, spent) = composing(json!({"title": TITLE, "body": BODY}).to_string());

        assert_eq!(
            result.unwrap(),
            Composed {
                title: TITLE.into(),
                body: BODY.into(),
            }
        );
        let [spend] = spent.as_slice() else {
            panic!("one spend, not {spent:?}");
        };
        assert_eq!(spend.purpose, LedgerPurpose::ChangeRequest);
        assert_eq!(spend.usage.input, INPUT_TOKENS);
    }

    #[test]
    fn an_unreadable_answer_is_refused_and_still_billed() {
        let (result, spent) = composing(TITLE.into());

        assert_eq!(result.unwrap_err().message, UNREADABLE);
        assert_eq!(spent.len(), 1);
    }

    fn compose_message(test: &mut TestServer, params: Value) -> Value {
        let mut params = params;
        params["sessionId"] = json!(test.sid);
        test.server.handle_message(json!({
            "jsonrpc": "2.0", "id": PROMPT_ID, "method": CHANGE_REQUEST_COMPOSE, "params": params,
        }));
        test.awaited_message()
    }

    #[test_case(json!({"base": "-x", "head": FEATURE, "noun": NOUN}), INVALID_BRANCH ; "option_like_base")]
    #[test_case(json!({"base": MAIN, "head": "a b", "noun": NOUN}), INVALID_BRANCH ; "spaced_head")]
    #[test_case(json!({"base": MAIN, "head": "", "noun": NOUN}), INVALID_BRANCH ; "empty_head")]
    #[test_case(json!({"base": MAIN, "head": FEATURE, "noun": " "}), INVALID_NOUN ; "blank_noun")]
    #[test_case(json!({"base": MAIN, "head": FEATURE, "noun": "x".repeat(MAX_NOUN_CHARS + 1)}), INVALID_NOUN ; "long_noun")]
    #[test_case(json!({"base": MAIN, "head": FEATURE, "noun": NOUN, "template": "x".repeat(MAX_TEMPLATE_BYTES + 1)}), TEMPLATE_TOO_LARGE ; "large_template")]
    fn a_request_the_server_cannot_compose_is_refused(params: Value, sentence: &str) {
        let mut test = TestServer::with_session();

        assert_eq!(
            compose_message(&mut test, params)["error"]["message"],
            json!(sentence)
        );
    }

    #[test]
    fn a_session_in_a_remote_environment_is_refused() {
        let mut test = TestServer::with_session();
        test.session_mut().remote = true;

        let refused = compose_message(
            &mut test,
            json!({"base": MAIN, "head": FEATURE, "noun": NOUN}),
        );

        assert_eq!(refused["error"]["message"], json!(NOT_ON_THIS_MACHINE));
    }

    #[test_case(false => true ; "on_this_machine")]
    #[test_case(true => false ; "in_a_remote_environment")]
    fn the_feature_shows_where_compose_can_run(remote: bool) -> bool {
        let mut test = TestServer::with_session();
        test.session_mut().remote = remote;

        let meta = session_meta(test.session(), None, &ClientProfile::default());

        meta[META_NAMESPACE][META_FEATURES]
            .as_array()
            .unwrap()
            .contains(&json!(COMPOSE_FEATURE))
    }

    #[test_case(true => true ; "recorded")]
    #[test_case(false => false ; "unrecorded")]
    fn compose_runs_only_where_its_spend_is_recorded(recorded: bool) -> bool {
        let capabilities = ControlCapabilities::matching(|capability| {
            recorded || *capability != UnsupportedControl::ClientSpend
        });

        match recording_spend(&capabilities) {
            Ok(()) => true,
            Err(refused) => {
                assert_eq!(refused.message, SPEND_UNRECORDED);
                false
            }
        }
    }

    /// The git a compose runs once it stopped never starts.
    fn git_stopped(groups: &ProcessGroups) -> bool {
        let repository = repository();
        Git::apart(repository.path(), Some(groups))
            .head()
            .is_err_and(|error| error.is_stopped())
    }

    #[test]
    fn a_cancelled_request_stops_composing_and_its_git() {
        let mut test = TestServer::with_session();
        let (cancel, groups) = test.session().composing.start(caller(PROMPT_ID));

        test.server.handle_message(json!({
            "jsonrpc": "2.0", "method": CANCEL_REQUEST, "params": {"requestId": PROMPT_ID},
        }));

        assert!(cancel.is_cancelled());
        assert!(git_stopped(&groups));
        assert!(locked(&test.session().composing.0).is_empty());
    }

    #[test]
    fn a_stopping_session_stops_every_request_composing() {
        let composing = Composing::default();
        let started = [
            composing.start(caller(PROMPT_ID)),
            composing.start(caller(SECOND_PROMPT_ID)),
        ];

        composing.stop_all();

        for (cancel, groups) in started {
            assert!(cancel.is_cancelled());
            assert!(git_stopped(&groups));
        }
        assert!(locked(&composing.0).is_empty());
    }
}
