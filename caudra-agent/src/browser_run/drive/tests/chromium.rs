//! Runs that drive a real headless Chromium on a loopback form: the one discovery finds, such as
//! Playwright's under `~/.cache/ms-playwright`. Each test prints why it skipped when none is
//! installed.

use std::io::{BufRead, BufReader, Write as _};
use std::net::TcpListener;
use std::path::Path;
use std::thread;
use std::time::Instant;

use caudra_browser::agent;
use caudra_browser::discover::{Places, discover};
use caudra_browser::tabs::Files;
use caudra_browser::{Launch, Profile, Sandbox, Supervisor, TabNames};
use caudra_config::browser::BrowserWebgl;
use caudra_config::{WebUserAgent, proxy_route};
use caudra_decision::HttpDecisionClient;
use tempfile::TempDir;
use tokio::runtime::{Handle, Runtime};

use super::*;
use crate::engine_run::Sleep;

const PROJECT: &str = "p1";
const PROFILE: &str = "run";
/// Hosts such as containers forbid the namespaces Chromium's sandbox needs.
const ALLOW_UNSANDBOXED: bool = true;
const NAME_KEY: &str = "name";
const NAME: &str = "Ada Lovelace";
const PLAN_KEY: &str = "plan";
const PLAN: &str = "Weekly digest";
/// The tab a run toward [`GOAL`] opens.
const GOAL_TAB: &str = "tab_sign-up-newsletter";
/// A newsletter form that thanks the subscriber in place once it is sent.
const FORM_PAGE: &str = r#"<!doctype html><title>Newsletter</title>
<h1>Join the newsletter</h1>
<form onsubmit="event.preventDefault(); const f = this.elements; document.body.innerHTML = '<h1>Thanks for subscribing</h1><p>' + [f.name.value, f.email.value, f.plan.value, f.terms.checked].join(' | ') + '</p>'">
<p><label>Name <input name="name"></label></p>
<p><label>Email <input name="email" type="email"></label></p>
<p><label>Plan <select name="plan"><option value="">Choose a plan</option><option value="weekly">Weekly digest</option><option value="daily">Daily news</option></select></label></p>
<p><label><input name="terms" type="checkbox"> I accept the terms</label></p>
<p><button>Subscribe</button></p>
</form>"#;
const LIVE_ENDPOINT: &str = "http://100.64.0.2:8080/v1";
const LIVE_MODEL: &str = "qwen4-35b-a3b-decision-1";
const LIVE_GOAL: &str =
    "Subscribe to the weekly digest with the name and email in inputs, accepting the terms";

/// The project's browser, reached as a session would reach the server's.
struct Lab {
    supervisor: Arc<Supervisor>,
    runtime: Handle,
}

impl BrowserReach for Lab {
    fn call(&self, call: AgentCall) -> Reply {
        let supervisor = Arc::clone(&self.supervisor);
        let answering = self.runtime.spawn(async move {
            agent::run(&supervisor, PROJECT, call.session.as_deref(), call.request)
                .await
                .map_err(AgentError::from)
        });
        Box::pin(async move {
            AgentReply::from(
                answering
                    .await
                    .unwrap_or_else(|error| Err(error.to_string().into())),
            )
        })
    }

    fn unavailable(&self) -> Option<String> {
        None
    }
}

fn supervisor(state: &Path) -> Option<Arc<Supervisor>> {
    let executable = match discover(&Places::of_this_machine(None, state.join("cache"))) {
        Ok(found) => found,
        Err(error) => {
            eprintln!("skipped: {error}");
            return None;
        }
    };
    let files = state.join("files");
    Some(Supervisor::new(Launch {
        executable,
        profile: Profile {
            name: PROFILE.to_owned(),
            dir: state.join("profiles").join(PROFILE),
            lock: state.join("locks").join(PROFILE),
        },
        extensions: Arc::new(|| Ok(Some(Vec::new()))),
        files: Files {
            downloads: files.join("downloads"),
            uploads: files.join("uploads"),
            incognito: files.join("incognito"),
            shown: state.join("project-downloads"),
            captures: files.join("captures"),
        },
        log: state.join("browser.log"),
        sandbox: Sandbox::of_this_machine(ALLOW_UNSANDBOXED),
        names: TabNames::default(),
        user_agent: WebUserAgent::Auto,
        webgl: BrowserWebgl::Auto,
    }))
}

/// Serves [`FORM_PAGE`] on loopback, each connection on a thread of its own.
fn serve_form() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let site = format!("http://{}/", listener.local_addr().unwrap());
    thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            thread::spawn(move || {
                let mut request = String::new();
                BufReader::new(&stream)
                    .read_line(&mut request)
                    .unwrap_or_default();
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{FORM_PAGE}",
                    FORM_PAGE.len()
                );
            });
        }
    });
    site
}

/// The id of the element the state lists with `label`.
fn id_of<'a>(page: &'a str, label: &str) -> &'a str {
    let quoted = format!("\"{label}");
    page.lines()
        .find(|row| row.starts_with('e') && row.contains(&quoted))
        .and_then(|row| row.split_whitespace().next())
        .unwrap_or(ask::NONE)
}

/// Fills the email, then sends the form, reading the ids from the state as an engine would.
fn filling_by_label() -> Box<Answers> {
    Box::new(|request| {
        let page = state(request);
        let picks = if page.contains(THANKS) {
            vec![(ask::OPERATION, ask::DONE, SURE)]
        } else if !page.contains(EMAIL) {
            vec![
                (ask::OPERATION, "type", SURE),
                ("type_target", id_of(page, "Email"), SURE),
                (ask::TYPE_VALUE, "i1", SURE),
            ]
        } else {
            vec![
                (ask::OPERATION, "click", SURE),
                ("click_target", id_of(page, "Subscribe"), SURE),
            ]
        };
        let met = if page.contains(THANKS) { SURE } else { 0.0 };
        Ok(reply(request, &picks, met))
    })
}

fn driver(lab: Lab, decisions: Decisions, directory: &Path) -> Driver {
    Driver {
        reach: Arc::new(lab),
        directory: directory.to_path_buf(),
        decisions: Some(decisions),
        composer: Arc::new(Writer::default()),
        progress: Box::new(|line| eprintln!("{line}")),
        configured: BrowserDriver::Auto,
        session: None,
        space: SpaceContext::detached(),
        clock: Arc::new(Sleep),
    }
}

#[test]
fn a_run_fills_and_sends_a_form_in_chromium() {
    let state_dir = TempDir::new().unwrap();
    let Some(supervisor) = supervisor(state_dir.path()) else {
        return;
    };
    let runtime = Runtime::new().unwrap();
    let lab = Lab {
        supervisor: Arc::clone(&supervisor),
        runtime: runtime.handle().clone(),
    };
    let engine = Scripted {
        sees: true,
        answers: filling_by_label(),
        requests: Arc::default(),
    };
    let driver = driver(lab, decisions(state_dir.path(), engine), state_dir.path());
    let spec = RunSpec {
        url: Some(serve_form()),
        ..spec(&[(EMAIL_KEY, EMAIL)])
    };

    let result = runtime.block_on(driver.call(spec, false)).unwrap();

    assert_eq!(result["status"], "done", "{result}");
    assert_eq!(ops(&result), ["type", "click", "done"]);
    assert_eq!(result["tab"], GOAL_TAB);
    let shown = runtime
        .block_on(agent::run(
            &supervisor,
            PROJECT,
            Some(SESSION),
            AgentRequest::Evaluate {
                tab: None,
                expression: "document.body.innerText".to_owned(),
                frame: None,
            },
        ))
        .unwrap();
    assert!(shown["value"].as_str().unwrap().contains(EMAIL), "{shown}");
    runtime.block_on(supervisor.stop());
}

/// What one live decision asked and answered, and how long it took.
struct Timed {
    inner: HttpDecisionClient,
    log: Arc<Mutex<Vec<String>>>,
}

#[async_trait]
impl DecisionEngine for Timed {
    fn capabilities(&self) -> Capabilities {
        self.inner.capabilities()
    }

    async fn decide(
        &self,
        request: &DecisionRequest,
        deadline: Instant,
    ) -> Result<DecisionResponse, DecisionError> {
        let started = Instant::now();
        let answered = self.inner.decide(request, deadline).await;
        let mut line = format!(
            "{:>5} ms, {} images, {} chars of state:",
            started.elapsed().as_millis(),
            request.images.len(),
            state(request).chars().count()
        );
        match &answered {
            Ok(response) => {
                for (name, answer) in &response.answers {
                    match answer {
                        Answer::Choice(choice) => {
                            let mut likely: Vec<_> = choice.probabilities.iter().collect();
                            likely.sort_by(|left, right| right.1.total_cmp(left.1));
                            let shown: Vec<String> = likely
                                .iter()
                                .take(3)
                                .map(|(key, p)| format!("{key}@{p:.2}"))
                                .collect();
                            line.push_str(&format!("\n    {name}: {}", shown.join(" ")));
                        }
                        Answer::Noul(noul) => line.push_str(&format!(" {name}={:.3}", noul.noul)),
                        Answer::Score(_) => {}
                    }
                }
            }
            Err(error) => line.push_str(&format!(" error {error}")),
        }
        let mut log = self.log.lock().unwrap();
        if log.is_empty() {
            log.push(state(request).to_owned());
        }
        log.push(line);
        answered
    }
}

/// Fills and sends the form with the calibration engine, printing each decision. Needs the
/// engine reachable at [`LIVE_ENDPOINT`] and a Chromium.
#[test]
#[ignore = "needs the calibration decision engine on the network"]
fn calibrate_against_the_live_engine() {
    let state_dir = TempDir::new().unwrap();
    let Some(supervisor) = supervisor(state_dir.path()) else {
        return;
    };
    let runtime = Runtime::new().unwrap();
    let lab = Lab {
        supervisor: Arc::clone(&supervisor),
        runtime: runtime.handle().clone(),
    };
    let mut endpoint = DecisionEndpoint::new(
        "calibration",
        DecisionProtocol::OpenAI,
        LIVE_ENDPOINT.parse().unwrap(),
    );
    endpoint.model = LIVE_MODEL.to_owned();
    endpoint.allow_http = true;
    let client = HttpDecisionClient::openai(
        endpoint.endpoint().as_str(),
        None,
        &proxy_route(&endpoint.endpoint()),
    )
    .unwrap()
    .with_images(true);
    let log = Arc::new(Mutex::new(Vec::new()));
    let mut config = DecisionsConfig {
        endpoint: Some(endpoint),
        log: false,
        features: DecisionFeatures::OFF,
        ..DecisionsConfig::default()
    };
    config.features.browser = FeatureMode::Enforce;
    let timed = Timed {
        inner: client,
        log: Arc::clone(&log),
    };
    let decisions =
        Decisions::with_engine(config, &StateDir::from_path(state_dir.path().into()), timed)
            .unwrap();
    let driver = driver(lab, decisions, state_dir.path());
    let spec = RunSpec {
        goal: Some(LIVE_GOAL.to_owned()),
        url: Some(serve_form()),
        inputs: [(NAME_KEY, NAME), (EMAIL_KEY, EMAIL), (PLAN_KEY, PLAN)]
            .into_iter()
            .map(|(key, value)| (key.to_owned(), value.to_owned()))
            .collect(),
        max_steps: Some(12),
        ..RunSpec::default()
    };

    let started = Instant::now();
    let result = runtime.block_on(driver.call(spec, false)).unwrap();
    let elapsed = started.elapsed();

    for line in log.lock().unwrap().iter() {
        eprintln!("{line}");
    }
    eprintln!(
        "{}\n{} s",
        serde_json::to_string_pretty(&result).unwrap(),
        elapsed.as_secs_f64()
    );
    let shown = runtime
        .block_on(agent::run(
            &supervisor,
            PROJECT,
            Some(SESSION),
            AgentRequest::Evaluate {
                tab: None,
                expression: "document.body.innerText".to_owned(),
                frame: None,
            },
        ))
        .unwrap();
    eprintln!("page: {shown}");
    runtime.block_on(supervisor.stop());
    assert_eq!(result["status"], "done");
    let page = shown["value"].as_str().unwrap();
    assert!(
        page.contains(&format!("{NAME} | {EMAIL} | weekly | true")),
        "{page}"
    );
}
