//! Drives a real headless Chromium: the one discovery finds, such as Playwright's under
//! `~/.cache/ms-playwright`. Each test prints why it skipped when none is installed.

#![cfg(target_os = "linux")]

use std::fs;
use std::future::Future;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use caudra_browser::agent::{self, ActKind, AgentRequest, SCHEME_REFUSED, STALE_REF};
use caudra_browser::discover::{Places, discover};
use caudra_browser::tabs::{CAPTURE_DEADLINE, Files};
use caudra_browser::viewer::{self, Outgoing};
use caudra_browser::wire::{
    ClientMessage, MouseButton, MouseEvent, Owner, ServerMessage, ViewerKind, decode_frame,
};
use caudra_browser::{BrowserError, CdpError, Launch, Supervisor};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::sync::mpsc;
use tokio::time;

const DEADLINE: Duration = Duration::from_secs(30);
const POLL: Duration = Duration::from_millis(50);
const LAB: &str = "/lab";
const SECOND: &str = "/second";
const LAB_TITLE: &str = "Lab";
const CLICKED: &str = "clicked";
const CONSOLE_LINE: &str = "lab ready";
const TYPED: &str = "Ada";
const DIALOG_TEXT: &str = "paused";
const PNG_MAGIC: &[u8] = b"\x89PNG";
const LAB_PAGE: &str = r#"<!doctype html><title>Lab</title>
<style>@keyframes pulse { to { opacity: 0.5 } } button { animation: pulse 0.3s infinite alternate }</style>
<button style="position:fixed;inset:0;width:100%;height:100%" onclick="document.title='clicked'">Go</button>
<input aria-label="Name" style="position:fixed;bottom:0">
<script>console.log('lab ready')</script>"#;
const SECOND_PAGE: &str = "<!doctype html><title>Second</title><p>second page</p>";
const HIDDEN: &str = "hidden";
const VISIBLE: &str = "visible";
const VISIBILITY: &str = "document.visibilityState";
const CLIP_SIDE: u32 = 200;
const PING: f64 = 7.0;
const PONG: &str = r#"{"type":"pong","t":7.0}"#;
const ANSWER_WITHIN: Duration = Duration::from_secs(1);
const SLACK: Duration = Duration::from_secs(1);
/// Holds the favicon fetch until the test calls `releaseIcon()`.
const HELD_ICON_PAGE: &str = r#"<!doctype html><title>Before</title><link rel="icon" href="https://icon.invalid/icon">
<script>window.fetch = () => new Promise(answer => { window.releaseIcon = () => answer(new Response(new Blob(['icon'], { type: 'image/png' }))); });</script>"#;
const ICON_REQUESTED: &str = "typeof releaseIcon == 'function'";
const RENAME: &str = "document.title = 'After'";
const RENAMED: &str = "After";
const RELEASE_ICON: &str = "releaseIcon()";

struct Lab {
    supervisor: Arc<Supervisor>,
    profile: PathBuf,
    site: String,
    _state: TempDir,
}

/// A browser on a fresh profile and a loopback site, or `None` with the reason printed.
fn lab() -> Option<Lab> {
    let state = TempDir::new().unwrap();
    let found = match discover(&Places::of_this_machine(None, state.path().join("cache"))) {
        Ok(found) => found,
        Err(error) => {
            eprintln!("skipped: {error}");
            return None;
        }
    };
    let profile = state.path().join("profile");
    let supervisor = Supervisor::new(Launch {
        executable: found,
        profile: profile.clone(),
        files: Files {
            downloads: state.path().join("downloads"),
            uploads: state.path().join("uploads"),
        },
        log: state.path().join("chromium.log"),
    });
    Some(Lab {
        supervisor,
        profile,
        site: serve_site(),
        _state: state,
    })
}

/// Answers each connection on a thread of its own: Chromium opens sockets it may never use, and
/// one left waiting would hold up every request after it.
fn serve_site() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let site = format!("http://{}", listener.local_addr().unwrap());
    thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            thread::spawn(move || {
                let mut request = String::new();
                BufReader::new(&stream)
                    .read_line(&mut request)
                    .unwrap_or_default();
                let body = match request.contains(SECOND) {
                    true => SECOND_PAGE,
                    false => LAB_PAGE,
                };
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            });
        }
    });
    site
}

async fn run(lab: &Lab, request: AgentRequest) -> Result<Value, BrowserError> {
    agent::run(&lab.supervisor, request).await
}

/// Retries `check` until it yields a value or [`DEADLINE`] passes.
async fn eventually<T, F: Future<Output = Option<T>>>(mut check: impl FnMut() -> F) -> T {
    time::timeout(DEADLINE, async {
        loop {
            if let Some(value) = check().await {
                return value;
            }
            time::sleep(POLL).await;
        }
    })
    .await
    .expect("condition never held")
}

async fn evaluate(lab: &Lab, tab: &str, expression: &str) -> Value {
    let reply = run(
        lab,
        AgentRequest::Evaluate {
            tab: Some(tab.to_owned()),
            expression: expression.to_owned(),
        },
    )
    .await
    .unwrap();
    reply["value"].clone()
}

async fn open(lab: &Lab, path: &str) -> String {
    let opened = run(
        lab,
        AgentRequest::Open {
            url: format!("{}{path}", lab.site),
        },
    )
    .await
    .unwrap();
    opened["tab"].as_str().unwrap().to_owned()
}

fn ref_of(snapshot: &Value, name: &str) -> String {
    let text = snapshot["snapshot"].as_str().unwrap();
    let line = text
        .lines()
        .find(|line| line.contains(&format!("\"{name}\"")))
        .unwrap_or_else(|| panic!("no {name} in {text}"));
    let start = line.find("@e").unwrap();
    line[start..]
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '@')
        .next()
        .unwrap()
        .to_owned()
}

#[tokio::test(flavor = "multi_thread")]
async fn the_agent_reads_and_drives_a_page() {
    let Some(lab) = lab() else { return };
    let opened = run(
        &lab,
        AgentRequest::Open {
            url: format!("{}{LAB}", lab.site),
        },
    )
    .await
    .unwrap();
    let tab = opened["tab"].as_str().unwrap().to_owned();
    assert_eq!(
        (opened["title"].as_str(), opened["loaded"].as_bool()),
        (Some(LAB_TITLE), Some(true))
    );
    assert_eq!(
        lab.supervisor.current().unwrap().owner(&tab),
        Some(Owner::Agent)
    );

    let console = eventually(|| async {
        let console = run(&lab, AgentRequest::Console { tab: None })
            .await
            .unwrap();
        console["entries"]
            .as_array()
            .is_some_and(|entries| entries.iter().any(|entry| entry["text"] == CONSOLE_LINE))
            .then_some(console)
    })
    .await;
    assert_eq!(console["untrusted"], true);
    let network = run(&lab, AgentRequest::Network { tab: None })
        .await
        .unwrap();
    let document = &network["requests"][0];
    assert_eq!(
        (document["url"].as_str(), document["status"].as_u64()),
        (Some(format!("{}{LAB}", lab.site).as_str()), Some(200))
    );

    let snapshot = run(&lab, AgentRequest::Snapshot { tab: None })
        .await
        .unwrap();
    assert_eq!(snapshot["untrusted"], true);
    let button = ref_of(&snapshot, "Go");
    let field = ref_of(&snapshot, "Name");
    let again = run(&lab, AgentRequest::Snapshot { tab: None })
        .await
        .unwrap();
    assert_eq!(ref_of(&again, "Go"), button);

    let act = |reference: &str, kind, value: Option<&str>| AgentRequest::Act {
        tab: None,
        reference: reference.to_owned(),
        kind,
        value: value.map(str::to_owned),
    };
    run(&lab, act(&field, ActKind::Fill, Some(TYPED)))
        .await
        .unwrap();
    assert_eq!(
        evaluate(&lab, &tab, "document.querySelector('input').value").await,
        TYPED
    );
    run(&lab, act(&button, ActKind::Click, None)).await.unwrap();
    assert_eq!(evaluate(&lab, &tab, "document.title").await, CLICKED);

    let paused = run(
        &lab,
        AgentRequest::Evaluate {
            tab: None,
            expression: format!("alert('{DIALOG_TEXT}')"),
        },
    )
    .await
    .unwrap();
    assert_eq!(paused["dialog"]["message"], DIALOG_TEXT);
    let answer = AgentRequest::Dialog {
        tab: None,
        accept: true,
        text: None,
    };
    run(&lab, answer).await.unwrap();
    assert_eq!(evaluate(&lab, &tab, "1 + 1").await, 2);

    let shot = run(&lab, AgentRequest::Screenshot { tab: None })
        .await
        .unwrap();
    let png = STANDARD.decode(shot["png"].as_str().unwrap()).unwrap();
    assert!(png.starts_with(PNG_MAGIC));

    run(
        &lab,
        AgentRequest::Navigate {
            tab: None,
            url: format!("{}{SECOND}", lab.site),
        },
    )
    .await
    .unwrap();
    let stale = run(&lab, act(&button, ActKind::Click, None))
        .await
        .unwrap_err();
    assert!(stale.to_string().contains(STALE_REF), "{stale}");
    let refused = run(
        &lab,
        AgentRequest::Open {
            url: "file:///etc/passwd".to_owned(),
        },
    )
    .await;
    assert_eq!(
        refused,
        Err(BrowserError::Refused(SCHEME_REFUSED.to_owned()))
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_viewer_streams_frames_and_its_input_takes_the_tab() {
    let Some(lab) = lab() else { return };
    let tab = open(&lab, LAB).await;
    let browser = lab.supervisor.current().unwrap();
    browser.release(&tab);
    let (to_viewer, incoming) = mpsc::channel(16);
    let (out, mut outgoing) = mpsc::unbounded_channel();
    tokio::spawn(viewer::run(Arc::clone(&lab.supervisor), incoming, out));
    to_viewer
        .send(ClientMessage::Attach {
            id: Some(tab.clone()),
        })
        .await
        .unwrap();

    let mut hello = None;
    let mut frames = 0;
    time::timeout(DEADLINE, async {
        while frames < 3 {
            match outgoing.recv().await.unwrap() {
                Outgoing::Text(text) => {
                    if let ServerMessage::Hello { kind, .. } = serde_json::from_str(&text).unwrap()
                    {
                        hello = Some(kind);
                    }
                }
                Outgoing::Frame(bytes) => {
                    let (header, jpeg) = decode_frame(&bytes).unwrap();
                    assert!(jpeg.starts_with(&[0xFF, 0xD8]));
                    to_viewer
                        .send(ClientMessage::Ack { seq: header.seq })
                        .await
                        .unwrap();
                    frames += 1;
                }
            }
        }
    })
    .await
    .expect("fewer than 3 frames");
    assert_eq!(hello, Some(ViewerKind::Screencast));

    for event in [MouseEvent::Pressed, MouseEvent::Released] {
        let click = ClientMessage::Mouse {
            event,
            x: 100.0,
            y: 100.0,
            button: MouseButton::Left,
            buttons: 1,
            click_count: 1,
            modifiers: 0,
        };
        to_viewer.send(click).await.unwrap();
    }
    eventually(|| async { (browser.owner(&tab) == Some(Owner::User)).then_some(()) }).await;
    let refused = run(
        &lab,
        AgentRequest::Evaluate {
            tab: Some(tab.clone()),
            expression: "1".to_owned(),
        },
    )
    .await;
    assert_eq!(refused, Err(BrowserError::UserControls));

    eventually(|| async {
        let summaries = browser.summaries();
        let title = summaries
            .iter()
            .find(|summary| summary.id == tab)?
            .title
            .clone();
        (title == CLICKED).then_some(())
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn only_watched_windows_render() {
    let Some(lab) = lab() else { return };
    let watched = open(&lab, LAB).await;
    let other = open(&lab, SECOND).await;
    let browser = lab.supervisor.current().unwrap();
    let state = |tab: String| {
        let lab = &lab;
        async move { evaluate(lab, &tab, VISIBILITY).await }
    };
    eventually(|| async { (state(watched.clone()).await == HIDDEN).then_some(()) }).await;

    let viewer = browser.attach(&watched).await.unwrap();
    assert_eq!(state(watched.clone()).await, VISIBLE);
    assert_eq!(state(other.clone()).await, HIDDEN);

    drop(viewer);
    eventually(|| async { (state(watched.clone()).await == HIDDEN).then_some(()) }).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_crashed_browser_starts_again_with_its_tabs() {
    let Some(lab) = lab() else { return };
    open(&lab, LAB).await;
    let url = format!("{}{SECOND}", lab.site);
    open(&lab, SECOND).await;
    let mut events = lab.supervisor.subscribe();
    let crashed = lab.supervisor.current().unwrap();

    kill_browser(&lab.profile);
    time::timeout(DEADLINE, async {
        while !matches!(
            *events.recv().await.unwrap(),
            ServerMessage::Restarted { .. }
        ) {}
    })
    .await
    .expect("the browser never restarted");

    let restarted = lab.supervisor.current().unwrap();
    assert!(crashed.is_closed());
    eventually(|| async {
        restarted
            .summaries()
            .iter()
            .any(|tab| tab.url == url && tab.owner == Owner::Agent)
            .then_some(())
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_slow_favicon_never_brings_back_an_old_title() {
    let Some(lab) = lab() else { return };
    let opened = run(
        &lab,
        AgentRequest::Open {
            url: format!("data:text/html;base64,{}", STANDARD.encode(HELD_ICON_PAGE)),
        },
    )
    .await
    .unwrap();
    let tab = opened["tab"].as_str().unwrap().to_owned();
    let browser = lab.supervisor.current().unwrap();
    let summary = || {
        browser
            .summaries()
            .into_iter()
            .find(|summary| summary.id == tab)
            .unwrap()
    };
    eventually(|| async { (evaluate(&lab, &tab, ICON_REQUESTED).await == true).then_some(()) })
        .await;

    evaluate(&lab, &tab, RENAME).await;
    eventually(|| async { (summary().title == RENAMED).then_some(()) }).await;
    evaluate(&lab, &tab, RELEASE_ICON).await;
    eventually(|| async { summary().favicon.is_some().then_some(()) }).await;
    assert_eq!(summary().title, RENAMED);
}

/// Chromium never answers a capture, clipped ones above all, that a navigation overtakes.
#[tokio::test(flavor = "multi_thread")]
async fn a_capture_a_navigation_overtakes_holds_up_neither_viewer_nor_agent() {
    let Some(lab) = lab() else { return };
    let tab = open(&lab, LAB).await;
    let browser = lab.supervisor.current().unwrap();
    let (to_viewer, incoming) = mpsc::channel(16);
    let (out, mut outgoing) = mpsc::unbounded_channel();
    tokio::spawn(viewer::run(Arc::clone(&lab.supervisor), incoming, out));
    to_viewer
        .send(ClientMessage::Attach {
            id: Some(tab.clone()),
        })
        .await
        .unwrap();
    let watcher = browser.attach(&tab).await.unwrap();

    let capture = tokio::spawn(watcher.capture(
        json!({ "format": "png", "clip": { "x": 0, "y": 0, "width": CLIP_SIDE, "height": CLIP_SIDE, "scale": 1 } }),
    ));
    browser
        .navigate(&tab, &format!("{}{SECOND}", lab.site))
        .await
        .unwrap();
    to_viewer
        .send(ClientMessage::Ping { t: PING })
        .await
        .unwrap();
    time::timeout(ANSWER_WITHIN, async {
        while outgoing.recv().await.unwrap() != Outgoing::Text(PONG.to_owned()) {}
    })
    .await
    .expect("the viewer stopped answering");
    let captured = time::timeout(CAPTURE_DEADLINE + SLACK, capture)
        .await
        .expect("the capture outlived its deadline")
        .unwrap();
    assert!(
        matches!(
            captured,
            Ok(_) | Err(BrowserError::Navigated | BrowserError::Cdp(CdpError::Timeout(_)))
        ),
        "{captured:?}"
    );

    let (shot, navigated) = tokio::join!(
        run(
            &lab,
            AgentRequest::Screenshot {
                tab: Some(tab.clone())
            }
        ),
        run(
            &lab,
            AgentRequest::Navigate {
                tab: Some(tab.clone()),
                url: format!("{}{LAB}", lab.site),
            }
        ),
    );
    navigated.unwrap();
    let png = STANDARD
        .decode(shot.unwrap()["png"].as_str().unwrap())
        .unwrap();
    assert!(png.starts_with(PNG_MAGIC));
}

/// Kills the browser process started on `profile`, the way a crash would.
fn kill_browser(profile: &Path) {
    let flag = format!("--user-data-dir={}", profile.display());
    let ours = std::process::id().to_string();
    let pid = fs::read_dir("/proc")
        .unwrap()
        .flatten()
        .map(|entry| entry.path())
        .find(|process| {
            let stat = fs::read_to_string(process.join("stat")).unwrap_or_default();
            let parent = stat
                .rsplit_once(')')
                .and_then(|(_, rest)| rest.split_whitespace().nth(1));
            let command = fs::read(process.join("cmdline")).unwrap_or_default();
            parent == Some(ours.as_str())
                && command
                    .split(|byte| *byte == 0)
                    .any(|argument| argument == flag.as_bytes())
        })
        .and_then(|process| process.file_name()?.to_str().map(str::to_owned))
        .expect("no browser process on this profile");
    assert!(
        Command::new("kill")
            .args(["-KILL", &pid])
            .status()
            .unwrap()
            .success()
    );
}
