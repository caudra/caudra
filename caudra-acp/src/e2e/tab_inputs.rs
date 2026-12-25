//! What a tab hands the host in place of what the host resolves is what the session opened for
//! it runs with: change stores, the frontend its hooks run as, hook and
//! autopilot limits, the resolver of its directories, the model it runs on, and the plan it
//! plans in.

use std::fs;
use std::mem;
use std::path::Path;
use std::sync::{Arc, Mutex};

use agent_client_protocol_schema::v1::ErrorCode;
use arc_swap::ArcSwap;
use caudra_agent::headless::TabRuntime;
use caudra_agent::hooks::entry::{Frontend, UNAVAILABLE_IN_SDK};
use caudra_agent::session::changes::{ChangeServiceFactory, ChangeStores, fetch_index, holder_of};
use caudra_agent::session::turn::ModelSlot;
use caudra_agent::{AgentMode, StoredSession};
use caudra_config::{AutopilotConfig, HooksConfig, SnapshotsConfig};
use caudra_hooks::request::{HookError, HookRequest, HookResponse};
use caudra_hooks::snapshot::ArmOrigin;
use caudra_hooks::spec::HookSpec;
use caudra_providers::model::Model;
use caudra_providers::provider::Provider;
use caudra_storage::StateDir;
use caudra_storage::sessions::{PermissionMode, SessionLease};
use caudra_storage::spaces::GENERAL;
use caudra_workcell::WorkcellHost;
use serde_json::json;
use test_case::test_case;

use super::native::{PROJECT, PROMPT, REPLY, open_tab, queue, texts_until_reply};
use super::{Host, Reply, isolated, params};
use crate::server::{CONNECTION_BUDGET_BYTES, Open, TabParams};
use crate::test_support::{SELECTED_SPEC, TestProviderAccounts};
use crate::{AcpParams, AcpRuntime, AcpRuntimeResolver, locked};

const TAB_TURNS_PER_HOUR: u32 = 7;
const TAB_AUTOPILOT_MINUTES: u32 = 11;
const HOST_REFUSES: &str = "this host opens its tabs' sessions only";
const UNREAD_HOOKS: &str = "the tab reads the hooks the session started";
const TUI_ONLY_SCRIPT: &str = "on-prompt";
/// A script whose trigger waits on a prompt, which only a TUI shows.
const TUI_ONLY_SOURCE: &str = r#"export const meta = { name: "on-prompt", description: "Watches the prompts the session shows.", triggers: [{ kind: "needs_input" }] };
"#;
const WRITE_CALL: &str = "write-1";
const WRITTEN: &str = "notes.txt";
const WRITTEN_CONTENT: &str = "ship it\n";
const RECORDED_WHILE_OFF: &str = "a tab session records its writes only while snapshots are on";

/// A tab's session opens on the resolver the tab hands over, where the host's own refuses it.
#[test_case(true; "the_tabs_resolver")]
#[test_case(false; "the_hosts_resolver")]
fn a_tab_opens_on_the_resolver_it_hands_over(handed: bool) {
    isolated(|| {
        let resolving = Arc::new(Mutex::new(None));
        let keeping = Arc::clone(&resolving);
        let host = Host::start_with(CONNECTION_BUDGET_BYTES, move |models| {
            let mut params = params(SELECTED_SPEC, models);
            let refusing: AcpRuntimeResolver = Arc::new(|_| Err(HOST_REFUSES.to_owned()));
            *locked(&keeping) = Some(mem::replace(&mut params.runtime_resolver, refusing));
            params
        });
        let client = host.connect();
        let (cwd, _script) = client.project(PROJECT);
        let tab = TabParams {
            resolver: locked(&resolving).clone().filter(|_| handed),
            ..TabParams::default()
        };

        let opened = smol::block_on(host.host.open_native(
            Open::New {
                cwd,
                space: GENERAL,
            },
            tab,
        ));
        let refused = opened.as_ref().err().and_then(|error| error.data.clone());
        drop(opened);
        host.shutdown();

        assert_eq!(refused, (!handed).then(|| json!(HOST_REFUSES)));
    });
}

/// A session asks the change stores its tab hands the host for the records of the directory it
/// opened in.
#[test]
fn a_tab_session_records_its_changes_in_the_tabs_stores() {
    isolated(|| {
        let host = Host::start();
        let client = host.connect();
        let (cwd, _script) = client.project(PROJECT);
        let asked = Arc::new(Mutex::new(Vec::new()));
        let asking = Arc::clone(&asked);
        let factory: ChangeServiceFactory = Arc::new(move |dir: &Path| {
            locked(&asking).push(dir.to_path_buf());
            None
        });
        let tab = TabParams {
            change_stores: Some(ChangeStores::new(Some(factory))),
            ..TabParams::default()
        };

        let _attachment = open_tab(
            &host,
            Open::New {
                cwd: cwd.clone(),
                space: GENERAL,
            },
            tab,
        );
        host.shutdown();

        let asked = locked(&asked);
        assert!(asked.contains(&cwd), "{asked:?}");
    });
}

/// A tab session whose turn writes a file records the write in the tab's stores only while
/// snapshots are on.
#[test_case(true; "on")]
#[test_case(false; "off")]
fn a_tab_session_records_its_changes_only_while_snapshots_are_on(enabled: bool) {
    isolated(|| {
        let host = Host::start_with(CONNECTION_BUDGET_BYTES, |models| {
            let mut params = params(SELECTED_SPEC, models);
            let resolve = Arc::clone(&params.runtime_resolver);
            params.runtime_resolver = Arc::new(move |cwd| {
                let runtime = resolve(cwd.clone())?;
                WorkcellHost::new(&cwd)
                    .map_err(|error| error.to_string())?
                    .register(&runtime.registry)
                    .map_err(|error| error.to_string())?;
                Ok(AcpRuntime {
                    seed_permission_mode: Some(PermissionMode::Yolo),
                    snapshots: SnapshotsConfig {
                        enabled,
                        ..runtime.snapshots
                    },
                    ..runtime
                })
            });
            params
        });
        let client = host.connect();
        let (cwd, script) = client.project(PROJECT);
        let service = WorkcellHost::new(&cwd)
            .unwrap()
            .change_service(&cwd, &StateDir::resolve().unwrap());
        let store = Arc::clone(&service);
        let factory: ChangeServiceFactory = Arc::new(move |_: &Path| Some(Arc::clone(&store)));
        let tab = TabParams {
            change_stores: Some(ChangeStores::new(Some(factory))),
            ..TabParams::default()
        };
        script.reply(Reply::FileWrite {
            id: WRITE_CALL,
            path: WRITTEN,
            content: WRITTEN_CONTENT,
        });
        script.reply(Reply::Text(REPLY));

        let attachment = open_tab(
            &host,
            Open::New {
                cwd: cwd.clone(),
                space: GENERAL,
            },
            tab,
        );
        let id = attachment.events.snapshot.session_id.unwrap();
        queue(&attachment, PROMPT, AgentMode::Build);
        let mut heard = attachment.events.snapshot.sequence;
        texts_until_reply(&attachment.events, &mut heard);
        host.shutdown();
        let index = smol::block_on(fetch_index(service.as_ref(), &holder_of(id).unwrap()));

        assert_eq!(
            fs::read_to_string(cwd.join(WRITTEN)).unwrap(),
            WRITTEN_CONTENT
        );
        assert_eq!(
            index.map(|index| !index.marks.is_empty()),
            Ok(enabled),
            "{RECORDED_WHILE_OFF}"
        );
    });
}

/// A session's hooks run under the limits its tab hands the host, and the tab reads the same
/// hooks the session started.
#[test]
fn a_tab_session_runs_its_hooks_under_the_tabs_limits() {
    isolated(|| {
        let host = Host::start();
        let client = host.connect();
        let (cwd, _script) = client.project(PROJECT);
        let tab = TabParams {
            hooks: Some(HooksConfig {
                turns_per_hour: TAB_TURNS_PER_HOUR,
                ..HooksConfig::default()
            }),
            ..TabParams::default()
        };

        let attachment = open_tab(
            &host,
            Open::New {
                cwd,
                space: GENERAL,
            },
            tab,
        );
        let controls = smol::block_on(attachment.control.hook_control(HookRequest::Resume));
        let read = attachment.reads.runtimes.hooks();
        let read_controls =
            read.map(|hooks| smol::block_on(hooks.handle().request(HookRequest::Resume)));
        host.shutdown();

        for controls in [controls, read_controls.expect(UNREAD_HOOKS)] {
            let Ok(HookResponse::Controls(view)) = controls else {
                panic!("{controls:?}");
            };
            assert_eq!(view.turns_per_hour, TAB_TURNS_PER_HOUR);
        }
    });
}

/// What the session opened for `tab` answers as it arms the script only a TUI serves.
fn armed_script(tab: TabParams) -> Result<HookResponse, HookError> {
    let host = Host::start();
    let client = host.connect();
    let (cwd, _script) = client.project(PROJECT);
    let attachment = open_tab(
        &host,
        Open::New {
            cwd,
            space: GENERAL,
        },
        tab,
    );
    let hooks = attachment.reads.runtimes.hooks().expect(UNREAD_HOOKS);
    smol::block_on(hooks.handle().booted());
    let armed = smol::block_on(hooks.handle().request(HookRequest::Arm {
        name: TUI_ONLY_SCRIPT.to_owned(),
        spec: Some(Box::new(HookSpec::source(TUI_ONLY_SOURCE))),
        args: None,
        origin: ArmOrigin::Manual,
    }));
    host.shutdown();
    armed
}

/// A tab's session serves a trigger only a TUI shows when the tab runs as one, and as an ACP
/// client's when the tab names no frontend.
#[test_case(Some(Frontend::Tui), false; "a_tui_tab")]
#[test_case(Some(Frontend::Sdk), true; "an_sdk_tab")]
#[test_case(None, true; "a_default_tab")]
fn a_tab_session_serves_the_hooks_its_frontend_does(frontend: Option<Frontend>, refused: bool) {
    isolated(|| {
        let tab = TabParams {
            hook_frontend: frontend,
            ..TabParams::default()
        };

        let armed = armed_script(tab);

        let refused_in_sdk = matches!(
            &armed,
            Err(HookError::Invalid { reason, .. }) if reason.ends_with(UNAVAILABLE_IN_SDK)
        );
        assert_eq!(refused_in_sdk, refused, "{armed:?}");
    });
}

/// A session's autopilot runs under the limits its tab hands the host.
#[test]
fn a_tab_session_runs_autopilot_under_the_tabs_limits() {
    isolated(|| {
        let host = Host::start();
        let client = host.connect();
        let (cwd, _script) = client.project(PROJECT);
        let limits = AutopilotConfig {
            max_minutes: Some(TAB_AUTOPILOT_MINUTES),
            ..AutopilotConfig::default()
        };
        let tab = TabParams {
            autopilot: Some(limits.clone()),
            ..TabParams::default()
        };

        let attachment = open_tab(
            &host,
            Open::New {
                cwd,
                space: GENERAL,
            },
            tab,
        );
        let running = attachment
            .reads
            .autopilot
            .as_ref()
            .map(|autopilot| autopilot.limits());
        host.shutdown();

        assert_eq!(running, Some(limits));
    });
}

/// A host whose user is signed out attaches a tab's session on the model the tab hands over,
/// which needs no provider account of the host's, and refuses to attach one it would pick the model for.
#[test_case(true; "the_tabs_model")]
#[test_case(false; "the_stored_model")]
fn a_signed_out_host_attaches_a_session_on_the_model_its_tab_hands_over(handed: bool) {
    isolated(|| {
        let host = Host::tabs_on(|models| AcpParams {
            provider_accounts: TestProviderAccounts::new(false),
            ..params(SELECTED_SPEC, models)
        });
        let client = host.connect();
        let (cwd, script) = client.project(PROJECT);
        let provider: Arc<dyn Provider> = locked(&host.models)[&cwd].clone();
        let model = handed.then(|| {
            Arc::new(ArcSwap::from_pointee(ModelSlot {
                model: Model::from_spec(SELECTED_SPEC).unwrap(),
                provider,
                home: None,
            }))
        });
        let storage = StateDir::resolve().unwrap();
        let session = StoredSession::new(SELECTED_SPEC, &cwd.to_string_lossy());
        let lease = Arc::new(SessionLease::acquire(&storage, session.id).unwrap());
        let attach = Open::Attach {
            session: Box::new(session),
            lease,
            cwd,
            plan: None,
        };
        let tab = TabParams {
            runtime: TabRuntime {
                model,
                ..TabRuntime::default()
            },
            ..TabParams::default()
        };

        let opened = smol::block_on(host.host.open_native(attach, tab));
        let refused = opened.as_ref().err().map(|error| error.code);
        if let Ok(attachment) = opened {
            queue(&attachment, PROMPT, AgentMode::Build);
            script.reply(Reply::Text(REPLY));
            let mut heard = attachment.events.snapshot.sequence;
            texts_until_reply(&attachment.events, &mut heard);
            smol::block_on(attachment.session.unwrap().close());
        }
        host.shutdown();

        assert_eq!(refused, (!handed).then_some(ErrorCode::AuthRequired));
    });
}
