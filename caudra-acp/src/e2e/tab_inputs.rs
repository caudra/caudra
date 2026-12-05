//! What a tab hands the host in place of what the host resolves is what the session opened for
//! it runs with: change stores, how its automations start, automation and
//! autopilot limits, the resolver of its directories, the model it runs on, and the plan it
//! plans in.

use std::fs;
use std::mem;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use agent_client_protocol_schema::v1::ErrorCode;
use arc_swap::ArcSwap;
use caudra_agent::automation::catalog::{Frontend, UNAVAILABLE_IN_SDK};
use caudra_agent::headless::TabRuntime;
use caudra_agent::session::changes::{ChangeServiceFactory, ChangeStores, fetch_index, holder_of};
use caudra_agent::session::turn::ModelSlot;
use caudra_agent::{AgentMode, StoredSession};
use caudra_automation::request::{AutomationRequest, AutomationResponse, ProfileArming};
use caudra_automation::snapshot::{ArmOrigin, AutomationSnapshot, Availability};
use caudra_config::{AutomationsConfig, AutopilotConfig, Feature, FeatureFlags, SnapshotsConfig};
use caudra_providers::model::Model;
use caudra_providers::provider::Provider;
use caudra_storage::sessions::{PermissionMode, SessionLease};
use caudra_storage::{StateDir, paths};
use caudra_workcell::WorkcellHost;
use serde_json::json;
use tempfile::TempDir;
use test_case::test_case;

use super::native::{PROJECT, PROMPT, REPLY, open_tab, queue, texts_until_reply};
use super::{Host, Reply, isolated, params};
use crate::server::{CONNECTION_BUDGET_BYTES, Open, TabAutomations, TabParams};
use crate::test_support::{SELECTED_SPEC, TestCredentials};
use crate::{AcpParams, AcpRuntime, AcpRuntimeResolver, locked};

const TAB_TURNS_PER_HOUR: u32 = 7;
const TAB_AUTOPILOT_MINUTES: u32 = 11;
const HOST_REFUSES: &str = "this host opens its tabs' sessions only";
const UNREAD_AUTOMATIONS: &str = "the tab reads the automations the session started";
const UNLISTED_SCRIPT: &str = "the session's automations list the script";
const AUTOMATIONS_DIR: &str = "automations";
const TUI_ONLY_SCRIPT: &str = "on-prompt";
const TUI_ONLY_FILE: &str = "on-prompt.ts";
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

        let opened = smol::block_on(host.host.open_native(Open::New { cwd }, tab));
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

        let _attachment = open_tab(&host, Open::New { cwd: cwd.clone() }, tab);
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

        let attachment = open_tab(&host, Open::New { cwd: cwd.clone() }, tab);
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

/// `params` whose sessions have automations switched on.
fn automating(mut params: AcpParams) -> AcpParams {
    let resolve = Arc::clone(&params.runtime_resolver);
    params.runtime_resolver = Arc::new(move |cwd| {
        let mut runtime = resolve(cwd)?;
        runtime.config.features = FeatureFlags::NONE.with(Feature::Automations);
        Ok(runtime)
    });
    params
}

/// A session's automations run under the limits its tab hands the host, and the tab reads the
/// same automations the session started.
#[test]
fn a_tab_session_runs_its_automations_under_the_tabs_limits() {
    isolated(|| {
        let host = Host::start_with(CONNECTION_BUDGET_BYTES, |models| {
            automating(params(SELECTED_SPEC, models))
        });
        let client = host.connect();
        let (cwd, _script) = client.project(PROJECT);
        let tab = TabParams {
            automations: Some(AutomationsConfig {
                turns_per_hour: TAB_TURNS_PER_HOUR,
                ..AutomationsConfig::default()
            }),
            ..TabParams::default()
        };

        let attachment = open_tab(&host, Open::New { cwd }, tab);
        let controls = smol::block_on(
            attachment
                .control
                .automation_control(AutomationRequest::Resume),
        );
        let read = attachment.reads.runtimes.automations();
        let read_controls = read.map(|automations| {
            smol::block_on(automations.handle().request(AutomationRequest::Resume))
        });
        host.shutdown();

        for controls in [controls, read_controls.expect(UNREAD_AUTOMATIONS)] {
            let Ok(AutomationResponse::Controls(view)) = controls else {
                panic!("{controls:?}");
            };
            assert_eq!(view.turns_per_hour, TAB_TURNS_PER_HOUR);
        }
    });
}

/// Writes the script only a TUI serves into `config_dir`'s automations.
fn tui_only_script(config_dir: &Path) -> PathBuf {
    let dir = config_dir.join(AUTOMATIONS_DIR);
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join(TUI_ONLY_FILE);
    fs::write(&path, TUI_ONLY_SOURCE).unwrap();
    path
}

/// The TUI-only script as the automations of the session opened for `tab` list it.
fn listed_script(tab: TabParams) -> AutomationSnapshot {
    let host = Host::start_with(CONNECTION_BUDGET_BYTES, |models| {
        automating(params(SELECTED_SPEC, models))
    });
    let client = host.connect();
    let (cwd, _script) = client.project(PROJECT);
    let attachment = open_tab(&host, Open::New { cwd }, tab);
    let automations = attachment
        .reads
        .runtimes
        .automations()
        .expect(UNREAD_AUTOMATIONS);
    smol::block_on(automations.handle().booted());
    let listed = automations
        .handle()
        .state()
        .find(TUI_ONLY_SCRIPT)
        .cloned()
        .expect(UNLISTED_SCRIPT);
    host.shutdown();
    listed
}

fn refused_in_sdk(availability: &Availability) -> bool {
    matches!(availability, Availability::Invalid { reason } if reason.ends_with(UNAVAILABLE_IN_SDK))
}

/// A tab's session loads its scripts from the config directory the tab hands over, and serves
/// a trigger only a TUI shows when the tab runs as one.
#[test_case(Frontend::Tui, false; "a_tui_tab")]
#[test_case(Frontend::Sdk, true; "an_sdk_tab")]
fn a_tab_session_serves_the_scripts_its_frontend_does(frontend: Frontend, refused: bool) {
    isolated(|| {
        let config = TempDir::new().unwrap();
        let path = tui_only_script(config.path());
        let tab = TabParams {
            automation_launch: TabAutomations {
                frontend,
                user_config_dir: Some(config.path().to_path_buf()),
                ..TabAutomations::default()
            },
            ..TabParams::default()
        };

        let listed = listed_script(tab);

        assert_eq!(
            (listed.path, refused_in_sdk(&listed.availability)),
            (path, refused),
            "{:?}",
            listed.availability
        );
    });
}

/// A session opened without a tab's automation launch runs its scripts as an ACP client's:
/// from the user's own config directory, refusing a trigger only a TUI shows.
#[test]
fn a_default_session_refuses_a_script_only_a_tui_serves() {
    isolated(|| {
        let path = tui_only_script(&paths::config_dir().unwrap());

        let listed = listed_script(TabParams::default());

        assert_eq!(listed.path, path);
        assert!(
            refused_in_sdk(&listed.availability),
            "{:?}",
            listed.availability
        );
    });
}

/// A tab's session arms at launch what the tab's command line asked for.
#[test_case(true; "armed_by_the_tab")]
#[test_case(false; "left_unarmed")]
fn a_tab_session_arms_what_its_tab_launched(launched: bool) {
    isolated(|| {
        let config = TempDir::new().unwrap();
        tui_only_script(config.path());
        let tab = TabParams {
            automation_launch: TabAutomations {
                frontend: Frontend::Tui,
                armings: launched
                    .then(|| ProfileArming {
                        name: TUI_ONLY_SCRIPT.to_owned(),
                        args: None,
                    })
                    .into_iter()
                    .collect(),
                user_config_dir: Some(config.path().to_path_buf()),
            },
            ..TabParams::default()
        };

        let listed = listed_script(tab);

        assert_eq!(listed.armed, launched.then_some(ArmOrigin::Cli));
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

        let attachment = open_tab(&host, Open::New { cwd }, tab);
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
/// which needs no credential of the host's, and refuses to attach one it would pick the model for.
#[test_case(true; "the_tabs_model")]
#[test_case(false; "the_stored_model")]
fn a_signed_out_host_attaches_a_session_on_the_model_its_tab_hands_over(handed: bool) {
    isolated(|| {
        let host = Host::tabs_on(|models| AcpParams {
            credentials: TestCredentials::new(false),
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
