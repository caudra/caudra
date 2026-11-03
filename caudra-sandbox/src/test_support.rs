//! A fake lifecycle daemon and the fixtures that drive a controller against it.

use caudra_config::sandbox::{
    LeaseSeconds, ProviderKind, SandboxDraft, SandboxName, SandboxOrigin, SandboxProvider,
    SavedSandboxes, persistence::SandboxStore,
};
use caudra_storage::{
    StateDir,
    sandbox_auth::{SandboxCredentialRef, save_sandbox_api_key},
    workspace_binding::StoredWorkspaceBinding,
};
use caudra_workspace::{
    AuthenticatedPrincipalId, AuthorityIdentity, CwdHandle, ProjectIdentity, ProjectKey,
    SessionBindingId, SessionWorkspaceBinding, SourceTrustAnchor,
};
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

use crate::{Controller, InstanceRecord, generate_api_key};

pub const OWNER: &str = "owner-test";
pub const INSTANCE: &str = "instance-test";
pub const EXECUTION: &str = "execution-test";
pub const GENERATION: &str = "generation-test";
pub const NOW: &str = "2026-09-20T12:00:00Z";
pub const LATER: &str = "2026-09-20T13:00:00Z";
pub const DIGEST: &str = "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
pub const REQUEST_DIGEST: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
pub const NAME: &str = "saved";
pub const PROFILE: &str = "dev";
pub const CHANGED_EXECUTION: &str = "execution-resumed";
pub const LEASE_CAP: LeaseSeconds = LeaseSeconds::new(3600);

pub struct Server {
    address: SocketAddr,
    stopped: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl Server {
    pub fn new(
        mut handler: impl FnMut(&str, &str, &Value, &str) -> Option<(u16, Value)> + Send + 'static,
    ) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let stopped = Arc::new(AtomicBool::new(false));
        let stop = stopped.clone();
        let worker = thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                if stop.load(Ordering::Acquire) {
                    break;
                }
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut headers = String::new();
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    if line == "\r\n" || line.is_empty() {
                        break;
                    }
                    headers.push_str(&line);
                }
                let length = headers
                    .lines()
                    .find_map(|line| {
                        line.to_ascii_lowercase()
                            .strip_prefix("content-length: ")
                            .and_then(|n| n.parse::<usize>().ok())
                    })
                    .unwrap_or(0);
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                let body = if body.is_empty() {
                    Value::Null
                } else {
                    serde_json::from_slice(&body).unwrap()
                };
                let mut parts = headers.lines().next().unwrap().split_whitespace();
                if let Some((status, value)) = handler(
                    parts.next().unwrap(),
                    parts.next().unwrap(),
                    &body,
                    &headers,
                ) {
                    let body = serde_json::to_vec(&value).unwrap();
                    write!(stream, "HTTP/1.1 {status} response\r\nContent-Type: application/json\r\nCache-Control: no-store\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len()).unwrap();
                    let _ = stream.write_all(&body);
                }
            }
        });
        Self {
            address,
            stopped,
            worker: Some(worker),
        }
    }
    pub fn origin(&self) -> SandboxOrigin {
        SandboxOrigin::parse(&format!("http://{}", self.address)).unwrap()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Release);
        let _ = TcpStream::connect(self.address);
        if let Some(worker) = self.worker.take() {
            worker.join().unwrap();
        }
    }
}

pub fn name() -> SandboxName {
    SandboxName::parse(NAME).unwrap()
}
pub fn template() -> Value {
    json!({"schemaVersion":1,"id":"base","architecture":"x86_64","machine":"q35",
        "minimum":{"cpuCount":1,"memoryMB":512,"diskSizeMB":1024},"defaults":{"cpuCount":2,"memoryMB":1024,"diskSizeMB":1024},
        "networkTopology":"slirp-unrestricted","workcell":{"version":"test","sha256":"","protocolVersion":"2026-07-28","transferProtocol":"workcell-reviewed-v1","remoteWorkspace":true,"workspaceSnapshots":true,"reviewedTransfer":true},
        "build":{"recipe":"import","recipeSHA256":"","sourceRevision":""},"revision":DIGEST,"imageSHA256":DIGEST,"warmStart":false,
        "image":{"format":"qcow2","fileSizeBytes":1024,"virtualSizeBytes":1073741824_u64,"clusterSize":65536,"backingPolicy":"standalone"}})
}
pub fn discovery(owner: &str) -> Value {
    json!({"apiVersion":"1","ownerID":owner,"serverTime":NOW,"authentication":"api_key_namespace","templateID":"base","networkTopology":"slirp-unrestricted",
        "capabilities":{"idempotentCreate":true,"operationLookup":true,"conditionalMutations":true,"explicitCredentials":true,"persistentDisk":true,"memoryPause":false,"egressPolicy":false,"cancelCreate":true,"templateCatalog":true,"conditionalTemplateCreate":true,"warmStart":false,"localTemplateAdmin":true,"httpTemplateAdmin":false},
        "limits":{"maxLeaseSeconds":LEASE_CAP,"runtimeAdmission":4,"operationJournalEntries":4096,"listPageSize":100,"resources":{"cpuCount":4,"memoryMB":4096,"diskSizeMB":8192},"newKeyMaxAgeSeconds":300,"newKeyFutureSkewSeconds":30},
        "retention":{"pausedDiskMaxAgeSeconds":0,"operationHistorySeconds":86400,"historyStartsAfter":"instance_removed"},"idempotencyKey":"uuidv7","recovery":"query_operation_never_replay_unknown","credentialScope":"sandbox_lifetime","proxyOrigin":"client_configured"})
}
pub fn instance() -> Value {
    json!({"ownerID":OWNER,"sandboxID":INSTANCE,"executionID":EXECUTION,"revision":1,"state":"running","workspaceGeneration":GENERATION,
        "expectedWorkcell":{"serverID":INSTANCE,"workspaceID":INSTANCE,"workspaceGeneration":GENERATION,"projectID":INSTANCE,"principalID":OWNER},
        "template":{"id":"base","revision":DIGEST,"imageIdentity":DIGEST},"resources":{"cpuCount":2,"memoryMB":1024,"diskSizeMB":1024},"networkTopology":"slirp-unrestricted","persistent":true,"pauseUnclean":false,"leaseDeadline":LATER,
        "retention":{"pausedDiskMaxAgeSeconds":0,"deadline":null},"egress":{"enforced":false,"revision":"unrestricted","effectiveRevision":"unrestricted","policy":null}})
}
pub fn credentials(instance: Value) -> Value {
    json!({"instance":instance,"trafficAccessToken":"b".repeat(64),"mcpPath":format!("/sandboxes/{INSTANCE}/mcp"),"filesPath":"/files","credentialScope":"sandbox_lifetime"})
}
pub fn operation(key: &str, instance: Value) -> Value {
    json!({"operationID":key,"ownerID":OWNER,"sandboxID":INSTANCE,"executionID":EXECUTION,"requestDigest":REQUEST_DIGEST,"status":"succeeded","cancelRequested":false,"createdAt":NOW,"updatedAt":NOW,"historyDeadline":null,"instance":instance})
}
pub fn provider(server: &Server) -> SandboxProvider {
    SandboxProvider {
        kind: ProviderKind::E2bLibvirt,
        api_endpoint: server.origin(),
        proxy_endpoint: server.origin(),
        credential_ref: SandboxCredentialRef::new("lifecycle").unwrap(),
    }
}
pub fn create_ready(controller: &Controller, saved: &SavedSandboxes) -> InstanceRecord {
    smol::block_on(controller.create(saved, &SandboxName::parse(PROFILE).unwrap(), name())).unwrap()
}

pub fn regular(method: &str, path: &str, headers: &str) -> Option<(u16, Value)> {
    if path.ends_with("/discover") {
        Some((200, discovery(OWNER)))
    } else if path.starts_with("/daemon/v1/templates/") {
        Some((200, template()))
    } else if path.ends_with("/credentials") {
        Some((200, credentials(instance())))
    } else if method == "POST" {
        let key = headers
            .lines()
            .find_map(|line| {
                line.to_ascii_lowercase()
                    .strip_prefix("idempotency-key: ")
                    .map(str::to_owned)
            })
            .unwrap();
        Some((200, operation(&key, instance())))
    } else if path.contains("/operations/") {
        Some((200, operation(path.rsplit('/').next().unwrap(), instance())))
    } else {
        Some((200, instance()))
    }
}

pub fn binding(record: &InstanceRecord, part: &str) -> StoredWorkspaceBinding {
    let value = |key, original: &str| {
        if part == key {
            "mismatch".to_owned()
        } else {
            original.to_owned()
        }
    };
    let anchor = if part == "origin" {
        "https://different.test"
    } else {
        record.provider.proxy_endpoint.as_str()
    };
    let authority = AuthorityIdentity::new(
        SourceTrustAnchor::new(anchor).unwrap(),
        value("server", INSTANCE),
        value("workspace", INSTANCE),
        value("generation", GENERATION),
        value("namespace", "1"),
    )
    .unwrap();
    let principal =
        AuthenticatedPrincipalId::new(authority.clone(), value("principal", OWNER)).unwrap();
    let project = ProjectIdentity::new(
        authority.clone(),
        ProjectKey::new(value("project", INSTANCE)).unwrap(),
    );
    StoredWorkspaceBinding::new(
        SessionWorkspaceBinding::new(
            SessionBindingId::new("binding").unwrap(),
            authority,
            principal,
            project,
        )
        .unwrap(),
        CwdHandle::new("cwd").unwrap(),
        None,
    )
    .unwrap()
}

/// A state directory under `root` with the lifecycle key saved, and a saved
/// configuration whose `dev` profile launches on `server`.
pub fn setup_in(root: &Path, server: &Server) -> (Controller, SavedSandboxes) {
    let state = StateDir::from_path(root.join("state"));
    let provider = provider(server);
    save_sandbox_api_key(
        &state,
        &provider.credential_ref,
        &generate_api_key().unwrap(),
    )
    .unwrap();
    let draft: SandboxDraft = serde_json::from_value(json!({"providers":{"daemon":provider},"networks":{"net":{"enforcement":"off"}},"transfers":{"transfer":{}},
        "profiles":{PROFILE:{"provider":"daemon","template":"base","cpus":2,"memory_mib":1024,"disk_gib":1,"cwd":".","network":"net","transfer":"transfer","persistent":true,"running_ttl_seconds":300,"on_exit":"detach"}}})).unwrap();
    let store = SandboxStore::from_config_dir(&root.join("config")).unwrap();
    let loaded = store.load().unwrap();
    let saved = store.save(&loaded, &draft).unwrap();
    (Controller::new(&state).unwrap(), saved.saved().clone())
}

/// A ready sandbox whose Workcell binding is recorded, as one sessions attached to.
pub fn create_bound(controller: &Controller, saved: &SavedSandboxes) -> InstanceRecord {
    let record = create_ready(controller, saved);
    let mut bound = record.clone();
    bound.workcell_binding = Some(binding(&record, ""));
    controller.store().replace(&record, &bound).unwrap();
    bound
}

/// [`regular`], with a pause and a resume that both succeed.
pub fn restartable(method: &str, path: &str, headers: &str) -> Option<(u16, Value)> {
    let mut response = instance();
    if path.ends_with("/pause") {
        response["revision"] = json!(2);
        response["state"] = json!("paused");
        response["leaseDeadline"] = Value::Null;
    } else if path.ends_with("/resume") {
        response["revision"] = json!(3);
        response["executionID"] = json!(CHANGED_EXECUTION);
    } else {
        return regular(method, path, headers);
    }
    Some((200, response))
}
