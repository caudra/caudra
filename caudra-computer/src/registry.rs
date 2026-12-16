//! Caudra's computers: its records in `caudra.db` joined with the VMs the backend runs. A record
//! is the source of truth for who made a computer and how; the backend says whether it runs.

use std::collections::HashMap;
use std::io;
use std::net::{Ipv4Addr, TcpListener};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use caudra_config::ComputersConfig;
use caudra_config::computers::ComputerNetwork;
use caudra_storage::auth::now_millis;
use caudra_storage::computers::{ComputerRecord, ComputerStore, ComputerStoreError};
use caudra_storage::id::ComputerId;
use microsandbox_image::Reference;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::sync::{Mutex as AsyncMutex, RwLock as AsyncRwLock};

use crate::backend::{
    BackendError, Command, ComputerBackend, ComputerState, CreateSpec, ExecRun, ExecSpec, FileRead,
    FileSlice, GuestFile, LogTail, ProcessSpec, PtyJob, PtySpec, PublishedPort, collect,
};
use crate::catalog::{Catalog, CatalogError, ImageCapabilities};
use crate::desktop::DesktopTarget;
use crate::desktop::secret::{self, SecretError};
use crate::name::{self, NameError};

/// `created_by` for a computer a person made rather than a session.
pub const USER_CREATOR: &str = "user";
/// `created_by` for a computer an agent made outside any session.
pub const AGENT_CREATOR: &str = "agent";
pub const MAX_CPUS: u32 = 64;
pub const MAX_MEMORY_MIB: u32 = 256 * 1024;
pub const MAX_DISK_GIB: u32 = 4096;
/// Long enough for a registry host, a repository path, a tag and a digest.
pub const MAX_IMAGE_REF_BYTES: usize = 512;
pub const MAX_PROJECT_BYTES: usize = 4096;
const HOME_ROOT: &str = "/home";
const NO_IMAGE: &str = "a computer needs an image: a catalog id or an image reference";
const NO_MEMORY_OR_DISK: &str = "a computer needs some memory and some disk";
/// Where a desktop image's start script finds its VNC password, and the variable naming it.
pub const VNC_PASSWORD_GUEST_PATH: &str = "/etc/caudra-vnc-password";
pub const VNC_PASSWORD_FILE_ENV: &str = "VNC_PASSWORD_FILE";
const BOOT_SHELL: &str = "/bin/sh";
const SHELL_SCRIPT_FLAG: &str = "-c";
/// Starts the command its arguments name in a session of its own and returns at once, so the
/// command outlives the exec that started it.
const DETACH_SCRIPT: &str = r#"setsid -f "$@" </dev/null >/dev/null 2>&1"#;
const DETACH_ARGV0: &str = "caudra-desktop";
const ROOT_USER: &str = "root";
const GUEST_ROOT: &str = "/";
const DESKTOP_BOOT_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, Error)]
pub enum RegistryError {
    #[error(transparent)]
    Name(#[from] NameError),
    #[error(transparent)]
    Store(#[from] ComputerStoreError),
    #[error(transparent)]
    Backend(#[from] BackendError),
    #[error(transparent)]
    Catalog(#[from] CatalogError),
    #[error("the settings of computer `{name}` are unreadable: {source}")]
    Settings {
        name: String,
        #[source]
        source: serde_json::Error,
    },
    #[error("{0}")]
    Invalid(String),
    #[error(
        "{max} computers are running, the most `[computers] max_running` allows; stop one first"
    )]
    TooManyRunning { max: u32 },
    #[error("computer `{0}` is running; stop it first")]
    Running(String),
    #[error("computer `{0}` has no VM anymore; remove it and create it again")]
    Missing(String),
    #[error("a computer storage task stopped: {0}")]
    Task(String),
    #[error("computer `{0}` was removed and another took its name")]
    Replaced(String),
    #[error("computer `{0}`'s image has no desktop; use exec and terminals on it")]
    NoDesktop(String),
    #[error(
        "computer `{0}` was created before its desktop could be reached; remove it and create it again"
    )]
    DesktopUnpublished(String),
    #[error(transparent)]
    Secret(#[from] SecretError),
    #[error("no loopback port is free for the computer's desktop: {0}")]
    DesktopPort(#[source] io::Error),
}

/// What a new computer asks for. Unset fields take the `[computers]` defaults.
#[derive(Debug, Clone, Default)]
pub struct CreateRequest {
    pub name: String,
    /// A catalog id or an OCI reference.
    pub image: String,
    pub cpus: Option<u32>,
    pub memory_mib: Option<u32>,
    pub disk_gib: Option<u32>,
    pub network: Option<ComputerNetwork>,
    pub project: Option<String>,
    /// [`USER_CREATOR`], [`AGENT_CREATOR`] or a session id.
    pub created_by: String,
}

/// The settings JSON of a computer's record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComputerSettings {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_id: Option<String>,
    pub cpus: u32,
    pub memory_mib: u32,
    pub disk_gib: u32,
    pub network: ComputerNetwork,
    #[serde(default)]
    pub capabilities: ImageCapabilities,
    /// The image's own command, which starts a desktop image's desktop at each boot, since the
    /// backend boots a computer without it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub desktop_command: Vec<String>,
}

impl ComputerSettings {
    /// The home of the image's user, where its commands and terminals start.
    pub fn home(&self) -> Option<String> {
        let user = self.capabilities.user.as_deref()?;
        Some(format!("{HOME_ROOT}/{user}"))
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Computer {
    pub record: ComputerRecord,
    pub settings: ComputerSettings,
    /// `None` when the backend no longer has the computer's VM.
    pub state: Option<ComputerState>,
}

pub struct Opened {
    pub computers: Computers,
    /// Computers whose VM the backend no longer has. Their records stay until removed.
    pub missing: Vec<String>,
}

pub struct Computers {
    store: Arc<Mutex<ComputerStore>>,
    backend: Arc<dyn ComputerBackend>,
    config: ComputersConfig,
    catalog: Catalog,
    /// Held through each create, start, stop and remove, so `max_running` holds and none of
    /// them finds another half done.
    lifecycle: AsyncMutex<()>,
    /// Held to write through each remove, and to read from the check of which computer a name
    /// names until the call on it started, so no call lands in another computer that took the
    /// name in between.
    removal: AsyncRwLock<()>,
}

impl Computers {
    /// Joins the records with the backend and reports the computers whose VM is gone. VMs the
    /// backend has without a record are not Caudra's and stay out of every listing.
    pub async fn open(
        store: ComputerStore,
        backend: Arc<dyn ComputerBackend>,
        config: ComputersConfig,
    ) -> Result<Opened, RegistryError> {
        let computers = Self {
            store: Arc::new(Mutex::new(store)),
            backend,
            catalog: Catalog::new(&config.images)?,
            config,
            lifecycle: AsyncMutex::default(),
            removal: AsyncRwLock::default(),
        };
        let missing: Vec<String> = computers
            .list()
            .await?
            .into_iter()
            .filter(|computer| computer.state.is_none())
            .map(|computer| computer.record.name)
            .collect();
        for name in &missing {
            tracing::warn!(computer = %name, "the backend no longer has this computer's VM");
        }
        Ok(Opened { computers, missing })
    }

    pub fn catalog(&self) -> &Catalog {
        &self.catalog
    }

    pub fn backend(&self) -> &Arc<dyn ComputerBackend> {
        &self.backend
    }

    /// Records the computer, then creates and boots it, forgetting the record if that fails.
    pub async fn create(&self, request: CreateRequest) -> Result<Computer, RegistryError> {
        name::validate(&request.name)?;
        if request
            .project
            .as_ref()
            .is_some_and(|project| project.len() > MAX_PROJECT_BYTES)
        {
            return Err(RegistryError::Invalid(format!(
                "a computer's project has at most {MAX_PROJECT_BYTES} bytes"
            )));
        }
        let image = self.catalog.resolve(&request.image);
        validate_image(&image.reference)?;
        let settings = ComputerSettings {
            image_id: image.catalog_id,
            cpus: request.cpus.unwrap_or(self.config.cpus),
            memory_mib: request.memory_mib.unwrap_or(self.config.memory_mib),
            disk_gib: request.disk_gib.unwrap_or(self.config.disk_gib),
            network: request.network.unwrap_or(self.config.network),
            capabilities: ImageCapabilities::default(),
            desktop_command: Vec::new(),
        };
        let mut spec = create_spec(&request.name, &image.reference, &settings)?;
        let _lifecycle = self.lifecycle.lock().await;
        self.ensure_capacity().await?;
        let id = ComputerId::generate();
        let local_desktop = match self.backend.inspect_image(&image.reference).await {
            Ok(info) => ImageCapabilities::from_labels(&info.labels).vnc_port,
            Err(_) => None,
        };
        let desktop_port = match local_desktop {
            Some(guest) => Some(provision_desktop(id, &mut spec, guest)?),
            None => None,
        };
        let now = now_millis();
        let record = ComputerRecord {
            id,
            name: request.name.clone(),
            backend: self.backend.kind().to_owned(),
            image_ref: image.reference,
            image_digest: None,
            project: request.project,
            created_by: request.created_by,
            created_ms: now,
            used_ms: now,
            desktop_port,
            settings: encode(&request.name, &settings)?,
        };
        self.with_store(move |store| store.insert(&record)).await?;
        if let Err(error) = self.backend.create(&spec).await {
            self.forget_failed(id, &spec.name, false).await;
            return Err(error.into());
        }
        let settings = self.record_image(&spec.name, &spec.image, settings).await?;
        if desktop_port.is_none()
            && let Some(guest) = settings.capabilities.vnc_port
            && let Err(error) = self.publish_desktop(id, &mut spec, guest).await
        {
            self.forget_failed(id, &spec.name, true).await;
            return Err(error);
        }
        self.boot_desktop(&spec.name, &settings).await;
        self.get(&spec.name).await
    }

    /// Creates the VM again with its desktop published, for an image whose labels only showed
    /// once the create pulled it.
    async fn publish_desktop(
        &self,
        computer: ComputerId,
        spec: &mut CreateSpec,
        guest: u16,
    ) -> Result<(), RegistryError> {
        self.backend.stop(&spec.name).await?;
        self.backend.remove(&spec.name).await?;
        let port = provision_desktop(computer, spec, guest)?;
        self.backend.create(spec).await?;
        let name = spec.name.clone();
        self.with_store(move |store| store.set_desktop_port(&name, Some(port)))
            .await
    }

    /// Runs a desktop image's own command as root, detached, which starts its desktop. A desktop
    /// that fails to start leaves the computer running, and the desktop calls report it.
    async fn boot_desktop(&self, name: &str, settings: &ComputerSettings) {
        if settings.desktop_command.is_empty() {
            return;
        }
        let mut argv: Vec<String> = [BOOT_SHELL, SHELL_SCRIPT_FLAG, DETACH_SCRIPT, DETACH_ARGV0]
            .map(str::to_owned)
            .into();
        argv.extend(settings.desktop_command.iter().cloned());
        let spec = ExecSpec {
            command: Command::Argv(argv),
            process: ProcessSpec {
                cwd: Some(GUEST_ROOT.to_owned()),
                env: Vec::new(),
                user: Some(ROOT_USER.to_owned()),
            },
            timeout: Some(DESKTOP_BOOT_TIMEOUT),
        };
        let launched = match self.backend.exec(name, &spec).await {
            Ok(mut run) => collect(run.as_mut()).await,
            Err(error) => Err(error),
        };
        match launched {
            Ok(output) if output.code == 0 => {}
            Ok(output) => tracing::warn!(
                computer = %name,
                code = output.code,
                stderr = %String::from_utf8_lossy(&output.stderr),
                "the computer's desktop did not start"
            ),
            Err(error) => {
                tracing::warn!(computer = %name, %error, "the computer's desktop did not start")
            }
        }
    }

    /// Drops what a create that failed left: its record, its desktop password, and its VM when
    /// `made_vm`. A create that failed made no VM, and the name may be another's.
    async fn forget_failed(&self, computer: ComputerId, name: &str, made_vm: bool) {
        if made_vm {
            let _ = self.backend.stop(name).await;
            if let Err(error) = self.backend.remove(name).await
                && !matches!(error, BackendError::NotFound(_))
            {
                tracing::warn!(computer = %name, %error, "a failed computer kept its VM");
            }
        }
        let owned = name.to_owned();
        if let Err(error) = self.with_store(move |store| store.remove(&owned)).await {
            tracing::warn!(computer = %name, %error, "a failed computer kept its record");
        }
        if let Err(error) = secret::remove(computer) {
            tracing::warn!(computer = %name, %error, "a failed computer kept its desktop password");
        }
    }

    /// Starts the computer `name`, refused when `expected` names another computer.
    pub async fn start(
        &self,
        name: &str,
        expected: Option<&ComputerId>,
    ) -> Result<(), RegistryError> {
        let _lifecycle = self.lifecycle.lock().await;
        self.expected(name, expected).await?;
        let state = self.backend.info(name).await.map_err(gone(name))?.state;
        if !state.is_up() {
            self.ensure_capacity().await?;
            self.backend.start(name).await.map_err(gone(name))?;
            let record = self.record(name).await?;
            self.boot_desktop(name, &decode(&record)?).await;
        }
        self.touch(name).await
    }

    pub async fn stop(
        &self,
        name: &str,
        expected: Option<&ComputerId>,
    ) -> Result<(), RegistryError> {
        let _lifecycle = self.lifecycle.lock().await;
        self.expected(name, expected).await?;
        self.backend.stop(name).await.map_err(gone(name))
    }

    /// Removes the computer and its disk. A running one is refused unless `stop_first`.
    pub async fn remove(
        &self,
        name: &str,
        stop_first: bool,
        expected: Option<&ComputerId>,
    ) -> Result<(), RegistryError> {
        let _lifecycle = self.lifecycle.lock().await;
        let _removal = self.removal.write().await;
        let record = self.expected(name, expected).await?;
        match self.backend.info(name).await {
            Ok(info) if info.state.is_up() && !stop_first => {
                return Err(RegistryError::Running(name.to_owned()));
            }
            Ok(info) if info.state.is_up() => self.backend.stop(name).await?,
            Ok(_) | Err(BackendError::NotFound(_)) => {}
            Err(error) => return Err(error.into()),
        }
        match self.backend.remove(name).await {
            Ok(()) | Err(BackendError::NotFound(_)) => {}
            Err(error) => return Err(error.into()),
        }
        let name = name.to_owned();
        self.with_store(move |store| store.remove(&name)).await?;
        if let Err(error) = secret::remove(record.id) {
            tracing::warn!(computer = %record.name, %error, "a removed computer kept its desktop password");
        }
        Ok(())
    }

    /// Where the desktop of running computer `name` listens, refused for an image without one.
    pub async fn desktop(
        &self,
        name: &str,
        expected: Option<&ComputerId>,
    ) -> Result<DesktopTarget, RegistryError> {
        let record = self.expected(name, expected).await?;
        let settings = decode(&record)?;
        let guest_port = settings
            .capabilities
            .vnc_port
            .ok_or_else(|| RegistryError::NoDesktop(name.to_owned()))?;
        let port = record
            .desktop_port
            .ok_or_else(|| RegistryError::DesktopUnpublished(name.to_owned()))?;
        if !self
            .backend
            .info(name)
            .await
            .map_err(gone(name))?
            .state
            .is_up()
        {
            return Err(BackendError::NotRunning(name.to_owned()).into());
        }
        Ok(DesktopTarget {
            computer: record.id,
            port,
            guest_port,
            password_file: secret::password_path(record.id)?,
            home: settings.home(),
        })
    }

    /// Every computer, oldest first, with what the backend says of it now.
    pub async fn list(&self) -> Result<Vec<Computer>, RegistryError> {
        let records = self.with_store(|store| store.list()).await?;
        let states: HashMap<String, ComputerState> = self
            .backend
            .list()
            .await?
            .into_iter()
            .map(|info| (info.name, info.state))
            .collect();
        records
            .into_iter()
            .map(|record| {
                let state = states.get(&record.name).copied();
                computer(record, state)
            })
            .collect()
    }

    pub async fn get(&self, name: &str) -> Result<Computer, RegistryError> {
        let record = self.record(name).await?;
        let state = match self.backend.info(name).await {
            Ok(info) => Some(info.state),
            Err(BackendError::NotFound(_)) => None,
            Err(error) => return Err(error.into()),
        };
        computer(record, state)
    }

    /// The end of the output the computer's commands wrote, at most `max_bytes`.
    pub async fn logs(&self, name: &str, max_bytes: usize) -> Result<LogTail, RegistryError> {
        self.record(name).await?;
        self.backend.logs(name, max_bytes).await.map_err(gone(name))
    }

    /// Marks the computer used now, which the idle stop reads.
    pub async fn touch(&self, name: &str) -> Result<(), RegistryError> {
        let name = name.to_owned();
        self.with_store(move |store| store.touch(&name, now_millis()))
            .await
    }

    /// Runs a command, as the image's user in their home when the image names one and the
    /// spec does not.
    pub async fn exec(
        &self,
        name: &str,
        mut spec: ExecSpec,
        expected: Option<&ComputerId>,
    ) -> Result<Box<dyn ExecRun>, RegistryError> {
        let _removal = self.removal.read().await;
        self.prepare(name, &mut spec.process, expected).await?;
        self.backend.exec(name, &spec).await.map_err(gone(name))
    }

    pub async fn read_file(
        &self,
        name: &str,
        path: &str,
        read: FileRead,
        expected: Option<&ComputerId>,
    ) -> Result<FileSlice, RegistryError> {
        let _removal = self.removal.read().await;
        self.expected(name, expected).await?;
        self.backend
            .read_file(name, path, read)
            .await
            .map_err(gone(name))
    }

    pub async fn write_file(
        &self,
        name: &str,
        path: &str,
        contents: &[u8],
        expected: Option<&ComputerId>,
    ) -> Result<(), RegistryError> {
        let _removal = self.removal.read().await;
        self.expected(name, expected).await?;
        self.backend
            .write_file(name, path, contents)
            .await
            .map_err(gone(name))
    }

    /// Starts a terminal job, with the same user defaults as [`Computers::exec`].
    pub async fn start_pty(
        &self,
        name: &str,
        mut spec: PtySpec,
        expected: Option<&ComputerId>,
    ) -> Result<PtyJob, RegistryError> {
        let _removal = self.removal.read().await;
        self.prepare(name, &mut spec.process, expected).await?;
        self.backend
            .start_pty(name, &spec)
            .await
            .map_err(gone(name))
    }

    async fn prepare(
        &self,
        name: &str,
        process: &mut ProcessSpec,
        expected: Option<&ComputerId>,
    ) -> Result<(), RegistryError> {
        let record = self.expected(name, expected).await?;
        let settings = decode(&record)?;
        if process.user.is_none()
            && let Some(home) = settings.home()
        {
            process.cwd.get_or_insert(home);
            process.user = settings.capabilities.user;
        }
        self.touch(name).await
    }

    /// Reads what the pulled image declares. An image the backend cannot describe still runs,
    /// with terminals and commands only.
    async fn record_image(
        &self,
        name: &str,
        reference: &str,
        mut settings: ComputerSettings,
    ) -> Result<ComputerSettings, RegistryError> {
        let image = match self.backend.inspect_image(reference).await {
            Ok(image) => image,
            Err(error) => {
                tracing::warn!(computer = %name, image = %reference, %error, "the computer's image labels are unreadable");
                return Ok(settings);
            }
        };
        settings.capabilities = ImageCapabilities::from_labels(&image.labels);
        if settings.capabilities.has_desktop() {
            settings.desktop_command = image.command;
        }
        let encoded = encode(name, &settings)?;
        let name = name.to_owned();
        self.with_store(move |store| {
            store.set_settings(&name, &encoded)?;
            match image.digest {
                Some(digest) => store.set_image_digest(&name, &digest),
                None => Ok(()),
            }
        })
        .await?;
        Ok(settings)
    }

    async fn ensure_capacity(&self) -> Result<(), RegistryError> {
        let max = self.config.max_running;
        let running = self
            .backend
            .list()
            .await?
            .iter()
            .filter(|info| info.state.is_up())
            .count();
        if running >= usize::try_from(max).unwrap_or(usize::MAX) {
            return Err(RegistryError::TooManyRunning { max });
        }
        Ok(())
    }

    /// The record of computer `name`, refused when `expected` names another computer: the one
    /// a caller resolved the name to was removed and another took the name.
    async fn expected(
        &self,
        name: &str,
        expected: Option<&ComputerId>,
    ) -> Result<ComputerRecord, RegistryError> {
        let record = self.record(name).await?;
        match expected.is_none_or(|expected| *expected == record.id) {
            true => Ok(record),
            false => Err(RegistryError::Replaced(name.to_owned())),
        }
    }

    async fn record(&self, name: &str) -> Result<ComputerRecord, RegistryError> {
        let name = name.to_owned();
        self.with_store(move |store| store.get(&name)?.ok_or(ComputerStoreError::Unknown(name)))
            .await
    }

    /// Runs database work off the async executor.
    async fn with_store<T: Send + 'static>(
        &self,
        work: impl FnOnce(&mut ComputerStore) -> Result<T, ComputerStoreError> + Send + 'static,
    ) -> Result<T, RegistryError> {
        let store = Arc::clone(&self.store);
        tokio::task::spawn_blocking(move || {
            work(&mut store.lock().unwrap_or_else(PoisonError::into_inner))
        })
        .await
        .map_err(|error| RegistryError::Task(error.to_string()))?
        .map_err(RegistryError::from)
    }
}

fn create_spec(
    name: &str,
    image: &str,
    settings: &ComputerSettings,
) -> Result<CreateSpec, RegistryError> {
    let cpus = u8::try_from(settings.cpus)
        .ok()
        .filter(|cpus| (1..=MAX_CPUS).contains(&u32::from(*cpus)))
        .ok_or_else(|| {
            RegistryError::Invalid(format!(
                "a computer has 1 to {MAX_CPUS} CPUs, not {}",
                settings.cpus
            ))
        })?;
    if settings.memory_mib == 0 || settings.disk_gib == 0 {
        return Err(RegistryError::Invalid(NO_MEMORY_OR_DISK.to_owned()));
    }
    if settings.memory_mib > MAX_MEMORY_MIB {
        return Err(RegistryError::Invalid(format!(
            "a computer has at most {MAX_MEMORY_MIB} MiB of memory, not {}",
            settings.memory_mib
        )));
    }
    if settings.disk_gib > MAX_DISK_GIB {
        return Err(RegistryError::Invalid(format!(
            "a computer has at most {MAX_DISK_GIB} GiB of disk, not {}",
            settings.disk_gib
        )));
    }
    Ok(CreateSpec {
        name: name.to_owned(),
        image: image.to_owned(),
        cpus,
        memory_mib: settings.memory_mib,
        disk_gib: settings.disk_gib,
        network: settings.network,
        ports: Vec::new(),
        env: Vec::new(),
        files: Vec::new(),
    })
}

/// Gives a new desktop computer its VNC password and a loopback port that reaches its VNC
/// server at `guest`, and returns that port.
fn provision_desktop(
    computer: ComputerId,
    spec: &mut CreateSpec,
    guest: u16,
) -> Result<u16, RegistryError> {
    let host = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .and_then(|listener| listener.local_addr())
        .map_err(RegistryError::DesktopPort)?
        .port();
    let password = secret::create(computer)?;
    spec.ports.push(PublishedPort { host, guest });
    spec.env.push((
        VNC_PASSWORD_FILE_ENV.to_owned(),
        VNC_PASSWORD_GUEST_PATH.to_owned(),
    ));
    spec.files.push(GuestFile {
        host: password,
        guest: VNC_PASSWORD_GUEST_PATH.to_owned(),
    });
    Ok(host)
}

/// Refuses what no registry could pull before the backend sees it.
fn validate_image(reference: &str) -> Result<(), RegistryError> {
    if reference.trim().is_empty() {
        return Err(RegistryError::Invalid(NO_IMAGE.to_owned()));
    }
    if reference.len() > MAX_IMAGE_REF_BYTES {
        return Err(RegistryError::Invalid(format!(
            "an image reference has at most {MAX_IMAGE_REF_BYTES} bytes"
        )));
    }
    reference.parse::<Reference>().map(drop).map_err(|error| {
        RegistryError::Invalid(format!("`{reference}` is not an image reference: {error}"))
    })
}

fn computer(
    record: ComputerRecord,
    state: Option<ComputerState>,
) -> Result<Computer, RegistryError> {
    Ok(Computer {
        settings: decode(&record)?,
        record,
        state,
    })
}

fn encode(name: &str, settings: &ComputerSettings) -> Result<String, RegistryError> {
    serde_json::to_string(settings).map_err(|source| RegistryError::Settings {
        name: name.to_owned(),
        source,
    })
}

fn decode(record: &ComputerRecord) -> Result<ComputerSettings, RegistryError> {
    serde_json::from_str(&record.settings).map_err(|source| RegistryError::Settings {
        name: record.name.clone(),
        source,
    })
}

/// A backend that lost a recorded computer reports it missing rather than unknown.
fn gone(name: &str) -> impl FnOnce(BackendError) -> RegistryError + '_ {
    move |error| match error {
        BackendError::NotFound(_) => RegistryError::Missing(name.to_owned()),
        other => RegistryError::Backend(other),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::future::Future;
    use std::sync::Arc;

    use caudra_config::ComputersConfig;
    use caudra_storage::StateDir;
    use caudra_storage::computers::{ComputerStore, ComputerStoreError};
    use tempfile::TempDir;
    use test_case::test_case;

    use super::{
        BOOT_SHELL, Computers, CreateRequest, DETACH_ARGV0, DETACH_SCRIPT, MAX_CPUS, MAX_DISK_GIB,
        MAX_IMAGE_REF_BYTES, MAX_MEMORY_MIB, MAX_PROJECT_BYTES, Opened, RegistryError,
        SHELL_SCRIPT_FLAG, USER_CREATOR, VNC_PASSWORD_FILE_ENV, VNC_PASSWORD_GUEST_PATH,
    };
    use crate::backend::{
        BackendError, Command, ComputerBackend, ComputerState, END_SHELL, ExecSpec, FileRead,
        ImageInfo, ProcessSpec, PtyEvent, PtySize, PtySpec, PublishedPort, collect,
    };
    use crate::catalog::{Catalog, USER_LABEL, VNC_LABEL};
    use crate::fake::{
        CannedExec, FAILED_CREATE, FakeBackend, UNKNOWN_COMMAND_EXIT, UNKNOWN_COMMAND_STDERR,
    };
    use crate::name::NameError;

    const NAME: &str = "web-test";
    const OTHER: &str = "other";
    const IMAGE: &str = "ubuntu:24.04";
    const CATALOG_IMAGE: &str = "dev-ubuntu";
    const DIGEST: &str = "sha256:0123";
    const IMAGE_USER: &str = "ubuntu";
    const VNC_PORT: &str = "5901";
    const GUEST_VNC_PORT: u16 = 5901;
    const DISPLAY: &str = ":1";
    const IMAGE_HOME: &str = "/home/ubuntu";
    const STDOUT: &[u8] = b"out\n";
    const EXIT_CODE: i32 = 3;
    const REPLAY_BYTES: usize = 4096;
    const FIRST_INPUT: &[u8] = b"first\r";
    const SECOND_INPUT: &[u8] = b"second\r";
    const ROWS: u16 = 24;
    const COLS: u16 = 80;
    const SHELL: &str = "exec bash";
    const EMPTY_IMAGE: &str = " ";
    const MALFORMED_IMAGE: &str = "not an image";
    const LONG_IMAGE: &str = "a";
    const LONG_PROJECT: &str = "p";
    const DESKTOP_COMMAND: &str = "/usr/local/bin/start-desktop";

    struct Fixture {
        _state: TempDir,
        state: StateDir,
        backend: Arc<FakeBackend>,
    }

    impl Fixture {
        fn new() -> Self {
            let temp = tempfile::tempdir().unwrap();
            let state = StateDir::from_path(temp.path().to_owned());
            Self {
                _state: temp,
                state,
                backend: Arc::new(FakeBackend::new()),
            }
        }

        async fn open_with(&self, config: ComputersConfig) -> Opened {
            let store = ComputerStore::open(&self.state).unwrap();
            let backend: Arc<dyn ComputerBackend> = self.backend.clone();
            Computers::open(store, backend, config).await.unwrap()
        }

        async fn open(&self) -> Computers {
            self.open_with(ComputersConfig::default()).await.computers
        }
    }

    fn block_on<F: Future>(future: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
            .block_on(future)
    }

    fn request(name: &str, image: &str) -> CreateRequest {
        CreateRequest {
            name: name.to_owned(),
            image: image.to_owned(),
            created_by: USER_CREATOR.to_owned(),
            ..CreateRequest::default()
        }
    }

    fn shell(script: &str) -> Command {
        Command::Shell(script.to_owned())
    }

    fn pty_spec() -> PtySpec {
        PtySpec {
            command: shell(SHELL),
            process: ProcessSpec::default(),
            size: PtySize {
                rows: ROWS,
                cols: COLS,
            },
        }
    }

    fn exec_spec(command: Command) -> ExecSpec {
        ExecSpec {
            command,
            process: ProcessSpec::default(),
            timeout: None,
        }
    }

    fn assert_unknown(result: Result<impl std::fmt::Debug, RegistryError>, name: &str) {
        match result {
            Err(RegistryError::Store(ComputerStoreError::Unknown(unknown))) => {
                assert_eq!(unknown, name)
            }
            other => panic!("expected `{name}` to be unknown, got {other:?}"),
        }
    }

    fn replaced(result: Result<(), RegistryError>) -> bool {
        matches!(result, Err(RegistryError::Replaced(name)) if name == NAME)
    }

    #[test]
    fn a_call_on_a_computer_since_replaced_is_refused() {
        let fixture = Fixture::new();
        block_on(async {
            let computers = fixture.open().await;
            let first = computers.create(request(NAME, IMAGE)).await.unwrap();
            let first = Some(&first.record.id);
            computers.remove(NAME, true, first).await.unwrap();
            let second = computers.create(request(NAME, IMAGE)).await.unwrap();

            assert!(replaced(computers.stop(NAME, first).await));
            assert!(replaced(computers.start(NAME, first).await));
            let ran = computers.exec(NAME, exec_spec(shell(SHELL)), first).await;
            assert!(replaced(ran.map(drop)));
            assert!(replaced(computers.remove(NAME, true, first).await));
            computers.stop(NAME, Some(&second.record.id)).await.unwrap();
        });
    }

    #[test]
    fn a_computer_runs_stops_starts_and_is_removed() {
        let fixture = Fixture::new();
        block_on(async {
            let computers = fixture.open().await;
            let created = computers.create(request(NAME, IMAGE)).await.unwrap();
            assert_eq!(created.state, Some(ComputerState::Running));
            assert_eq!(created.record.created_by, USER_CREATOR);
            computers.stop(NAME, None).await.unwrap();
            assert_eq!(
                computers.get(NAME).await.unwrap().state,
                Some(ComputerState::Stopped)
            );
            computers.start(NAME, None).await.unwrap();
            assert_eq!(
                computers.get(NAME).await.unwrap().state,
                Some(ComputerState::Running)
            );
            assert!(matches!(
                computers.remove(NAME, false, None).await,
                Err(RegistryError::Running(name)) if name == NAME
            ));
            computers.remove(NAME, true, None).await.unwrap();
            assert_unknown(computers.get(NAME).await, NAME);
            assert!(fixture.backend.list().await.unwrap().is_empty());
        });
    }

    #[test]
    fn a_bad_name_is_refused_before_anything_is_recorded() {
        let fixture = Fixture::new();
        block_on(async {
            let computers = fixture.open().await;
            assert!(matches!(
                computers.create(request("Web", IMAGE)).await,
                Err(RegistryError::Name(NameError::Character('W')))
            ));
            assert!(computers.list().await.unwrap().is_empty());
        });
    }

    #[test]
    fn a_catalog_id_starts_its_image_and_unset_settings_take_the_config_defaults() {
        let fixture = Fixture::new();
        block_on(async {
            let computers = fixture.open().await;
            let request = CreateRequest {
                cpus: Some(1),
                ..request(NAME, CATALOG_IMAGE)
            };
            let created = computers.create(request).await.unwrap();
            let expected = Catalog::new(&[]).unwrap().resolve(CATALOG_IMAGE).reference;
            let defaults = ComputersConfig::default();
            assert_eq!(fixture.backend.image_of(NAME), Some(expected.clone()));
            assert_eq!(created.record.image_ref, expected);
            assert_eq!(created.settings.image_id.as_deref(), Some(CATALOG_IMAGE));
            assert_eq!(created.settings.cpus, 1);
            assert_eq!(created.settings.memory_mib, defaults.memory_mib);
            assert_eq!(created.settings.disk_gib, defaults.disk_gib);
            assert_eq!(created.settings.network, defaults.network);
        });
    }

    #[test]
    fn the_image_labels_and_digest_are_recorded() {
        let fixture = Fixture::new();
        fixture.backend.add_image(
            IMAGE,
            ImageInfo {
                digest: Some(DIGEST.to_owned()),
                labels: BTreeMap::from([
                    (USER_LABEL.to_owned(), IMAGE_USER.to_owned()),
                    (VNC_LABEL.to_owned(), VNC_PORT.to_owned()),
                ]),
                command: Vec::new(),
            },
        );
        block_on(async {
            let computers = fixture.open().await;
            let created = computers.create(request(NAME, IMAGE)).await.unwrap();
            assert_eq!(created.record.image_digest.as_deref(), Some(DIGEST));
            assert_eq!(
                created.settings.capabilities.user.as_deref(),
                Some(IMAGE_USER)
            );
            assert!(created.settings.capabilities.has_desktop());
        });
    }

    fn desktop_image() -> ImageInfo {
        ImageInfo {
            digest: None,
            labels: BTreeMap::from([
                (USER_LABEL.to_owned(), IMAGE_USER.to_owned()),
                (VNC_LABEL.to_owned(), VNC_PORT.to_owned()),
            ]),
            command: vec![DESKTOP_COMMAND.to_owned()],
        }
    }

    fn desktop_boot() -> Command {
        Command::Argv(
            [
                BOOT_SHELL,
                SHELL_SCRIPT_FLAG,
                DETACH_SCRIPT,
                DETACH_ARGV0,
                DESKTOP_COMMAND,
            ]
            .map(str::to_owned)
            .into(),
        )
    }

    #[test_case(desktop_image(), &[DESKTOP_COMMAND] ; "a_desktop_image")]
    #[test_case(ImageInfo { command: vec![DESKTOP_COMMAND.to_owned()], ..ImageInfo::default() }, &[] ; "an_image_without_a_desktop")]
    fn a_desktop_starts_with_its_image_command_at_each_boot(image: ImageInfo, command: &[&str]) {
        let fixture = Fixture::new();
        fixture.backend.add_image(IMAGE, image);
        fixture
            .backend
            .on_exec(desktop_boot(), CannedExec::default());
        block_on(async {
            let computers = fixture.open().await;
            let created = computers.create(request(NAME, IMAGE)).await.unwrap();
            let booted_once = fixture.backend.execs();
            computers.stop(NAME, None).await.unwrap();
            computers.start(NAME, None).await.unwrap();

            assert_eq!(created.settings.desktop_command, command);
            assert_eq!(booted_once, command.len());
            assert_eq!(fixture.backend.execs(), 2 * command.len());
        });
    }

    #[test_case(false, 1 ; "an_image_already_pulled_is_created_once")]
    #[test_case(true, 2 ; "an_image_the_create_pulls_is_created_again_with_its_desktop")]
    fn a_desktop_computer_gets_a_loopback_port_and_a_password_file(remote: bool, creates: usize) {
        let fixture = Fixture::new();
        match remote {
            true => fixture.backend.add_remote_image(IMAGE, desktop_image()),
            false => fixture.backend.add_image(IMAGE, desktop_image()),
        }
        block_on(async {
            let computers = fixture.open().await;
            let created = computers.create(request(NAME, IMAGE)).await.unwrap();
            let target = computers.desktop(NAME, None).await.unwrap();
            let password = std::fs::read(&target.password_file).unwrap();
            let whole = FileRead {
                offset: 0,
                length: usize::MAX,
                max_size: None,
            };
            let in_guest = fixture
                .backend
                .read_file(NAME, VNC_PASSWORD_GUEST_PATH, whole)
                .await
                .unwrap();
            let specs = fixture.backend.creates();
            let spec = specs.last().unwrap();

            assert_eq!(specs.len(), creates);
            assert_eq!(created.record.desktop_port, Some(target.port));
            assert_eq!(
                spec.ports,
                [PublishedPort {
                    host: target.port,
                    guest: GUEST_VNC_PORT
                }]
            );
            assert_eq!(
                spec.env,
                [(
                    VNC_PASSWORD_FILE_ENV.to_owned(),
                    VNC_PASSWORD_GUEST_PATH.to_owned()
                )]
            );
            assert_eq!(in_guest.bytes, password);
            assert!(!format!("{spec:?}").contains(&String::from_utf8(password).unwrap()));
            assert_eq!(target.display(), DISPLAY);
            assert_eq!(target.home.as_deref(), Some(IMAGE_HOME));
        });
    }

    #[test]
    fn removing_a_desktop_computer_deletes_its_password() {
        let fixture = Fixture::new();
        fixture.backend.add_image(IMAGE, desktop_image());
        block_on(async {
            let computers = fixture.open().await;
            computers.create(request(NAME, IMAGE)).await.unwrap();
            let target = computers.desktop(NAME, None).await.unwrap();

            computers.remove(NAME, true, None).await.unwrap();

            assert!(!target.password_file.exists());
        });
    }

    #[test]
    fn a_failed_create_deletes_the_desktop_password() {
        let fixture = Fixture::new();
        fixture.backend.add_image(IMAGE, desktop_image());
        fixture.backend.fail_next_create();
        block_on(async {
            let computers = fixture.open().await;

            assert!(computers.create(request(NAME, IMAGE)).await.is_err());

            let specs = fixture.backend.creates();
            assert!(!specs[0].files[0].host.exists());
        });
    }

    #[test]
    fn an_image_without_a_desktop_refuses_desktop_calls() {
        let fixture = Fixture::new();
        block_on(async {
            let computers = fixture.open().await;
            computers.create(request(NAME, IMAGE)).await.unwrap();

            assert!(matches!(
                computers.desktop(NAME, None).await,
                Err(RegistryError::NoDesktop(name)) if name == NAME
            ));
            assert!(fixture.backend.creates()[0].files.is_empty());
        });
    }

    #[test]
    fn a_stopped_desktop_computer_refuses_desktop_calls() {
        let fixture = Fixture::new();
        fixture.backend.add_image(IMAGE, desktop_image());
        block_on(async {
            let computers = fixture.open().await;
            computers.create(request(NAME, IMAGE)).await.unwrap();
            computers.stop(NAME, None).await.unwrap();

            assert!(matches!(
                computers.desktop(NAME, None).await,
                Err(RegistryError::Backend(BackendError::NotRunning(name))) if name == NAME
            ));
        });
    }

    #[test]
    fn max_running_refuses_one_more_on_create_and_start() {
        let fixture = Fixture::new();
        block_on(async {
            let config = ComputersConfig {
                max_running: 1,
                ..ComputersConfig::default()
            };
            let computers = fixture.open_with(config).await.computers;
            computers.create(request(NAME, IMAGE)).await.unwrap();
            assert!(matches!(
                computers.create(request(OTHER, IMAGE)).await,
                Err(RegistryError::TooManyRunning { max: 1 })
            ));
            assert_unknown(computers.get(OTHER).await, OTHER);
            computers.stop(NAME, None).await.unwrap();
            computers.create(request(OTHER, IMAGE)).await.unwrap();
            assert!(matches!(
                computers.start(NAME, None).await,
                Err(RegistryError::TooManyRunning { max: 1 })
            ));
            computers.start(OTHER, None).await.unwrap();
        });
    }

    #[test]
    fn concurrent_creates_never_run_past_max_running() {
        let fixture = Fixture::new();
        block_on(async {
            let config = ComputersConfig {
                max_running: 1,
                ..ComputersConfig::default()
            };
            let computers = fixture.open_with(config).await.computers;

            let (first, second) = tokio::join!(
                computers.create(request(NAME, IMAGE)),
                computers.create(request(OTHER, IMAGE))
            );

            let refused = [&first, &second]
                .into_iter()
                .filter(|created| matches!(created, Err(RegistryError::TooManyRunning { max: 1 })))
                .count();
            assert_eq!(refused, 1, "{first:?} {second:?}");
            assert_eq!(computers.list().await.unwrap().len(), 1);
        });
    }

    #[test_case(CreateRequest { cpus: Some(MAX_CPUS + 1), ..request(NAME, IMAGE) }; "too_many_cpus")]
    #[test_case(CreateRequest { memory_mib: Some(MAX_MEMORY_MIB + 1), ..request(NAME, IMAGE) }; "too_much_memory")]
    #[test_case(CreateRequest { disk_gib: Some(MAX_DISK_GIB + 1), ..request(NAME, IMAGE) }; "too_much_disk")]
    #[test_case(CreateRequest { project: Some(LONG_PROJECT.repeat(MAX_PROJECT_BYTES + 1)), ..request(NAME, IMAGE) }; "too_long_a_project")]
    #[test_case(request(NAME, EMPTY_IMAGE); "no_image")]
    #[test_case(request(NAME, MALFORMED_IMAGE); "a_malformed_image")]
    #[test_case(request(NAME, &LONG_IMAGE.repeat(MAX_IMAGE_REF_BYTES + 1)); "too_long_an_image")]
    fn a_create_out_of_bounds_is_refused_before_the_backend(request: CreateRequest) {
        let fixture = Fixture::new();
        block_on(async {
            let computers = fixture.open().await;

            let refused = computers.create(request).await;

            assert!(
                matches!(refused, Err(RegistryError::Invalid(_))),
                "{refused:?}"
            );
            assert!(fixture.backend.list().await.unwrap().is_empty());
        });
    }

    #[test]
    fn the_logs_of_a_computer_whose_vm_is_gone_say_it_is_missing() {
        let fixture = Fixture::new();
        block_on(async {
            let computers = fixture.open().await;
            computers.create(request(NAME, IMAGE)).await.unwrap();
            fixture.backend.forget(NAME);

            let logs = computers.logs(NAME, REPLAY_BYTES).await;

            assert!(matches!(logs, Err(RegistryError::Missing(name)) if name == NAME));
        });
    }

    #[test]
    fn a_stop_ends_the_terminal_jobs_its_viewers_watch() {
        let fixture = Fixture::new();
        block_on(async {
            let computers = fixture.open().await;
            computers.create(request(NAME, IMAGE)).await.unwrap();
            let job = computers.start_pty(NAME, pty_spec(), None).await.unwrap();

            computers.stop(NAME, None).await.unwrap();

            assert_eq!(
                job.attachment.recv().await.unwrap(),
                Some(PtyEvent::Exited(None))
            );
            assert_eq!(job.attachment.recv().await.unwrap(), None);
        });
    }

    #[test]
    fn an_exit_line_ends_a_terminal_job() {
        let fixture = Fixture::new();
        block_on(async {
            let computers = fixture.open().await;
            computers.create(request(NAME, IMAGE)).await.unwrap();
            let job = computers.start_pty(NAME, pty_spec(), None).await.unwrap();

            job.attachment.write(END_SHELL).await.unwrap();

            assert_eq!(
                job.attachment.recv().await.unwrap(),
                Some(PtyEvent::Output(END_SHELL.into()))
            );
            assert_eq!(
                job.attachment.recv().await.unwrap(),
                Some(PtyEvent::Exited(Some(0)))
            );
            assert!(computers.backend().jobs(NAME).await.unwrap().is_empty());
        });
    }

    #[test]
    fn a_failed_backend_create_leaves_no_record() {
        let fixture = Fixture::new();
        fixture.backend.fail_next_create();
        block_on(async {
            let computers = fixture.open().await;
            match computers.create(request(NAME, IMAGE)).await {
                Err(RegistryError::Backend(BackendError::Runtime(message))) => {
                    assert_eq!(message, FAILED_CREATE)
                }
                other => panic!("expected the create to fail, got {other:?}"),
            }
            assert!(computers.list().await.unwrap().is_empty());
            computers.create(request(NAME, IMAGE)).await.unwrap();
        });
    }

    #[test]
    fn opening_reports_computers_whose_vm_is_gone_and_keeps_their_records() {
        let fixture = Fixture::new();
        block_on(async {
            let computers = fixture.open().await;
            computers.create(request(NAME, IMAGE)).await.unwrap();
            computers.create(request(OTHER, IMAGE)).await.unwrap();
            drop(computers);
            fixture.backend.forget(NAME);
            let Opened { computers, missing } = fixture.open_with(ComputersConfig::default()).await;
            assert_eq!(missing, [NAME]);
            let states: Vec<_> = computers
                .list()
                .await
                .unwrap()
                .into_iter()
                .map(|computer| (computer.record.name, computer.state))
                .collect();
            assert_eq!(
                states,
                [
                    (NAME.to_owned(), None),
                    (OTHER.to_owned(), Some(ComputerState::Running))
                ]
            );
            assert!(matches!(
                computers.start(NAME, None).await,
                Err(RegistryError::Missing(name)) if name == NAME
            ));
            computers.remove(NAME, false, None).await.unwrap();
            assert_unknown(computers.get(NAME).await, NAME);
        });
    }

    #[test_case(EXIT_CODE; "failure")]
    #[test_case(0; "success")]
    fn exec_streams_the_output_and_the_exit_code(code: i32) {
        let fixture = Fixture::new();
        let command = shell("make test");
        fixture.backend.on_exec(
            command.clone(),
            CannedExec {
                stdout: STDOUT.to_vec(),
                code,
                ..CannedExec::default()
            },
        );
        block_on(async {
            let computers = fixture.open().await;
            computers.create(request(NAME, IMAGE)).await.unwrap();
            let mut run = computers
                .exec(NAME, exec_spec(command), None)
                .await
                .unwrap();
            let output = collect(run.as_mut()).await.unwrap();
            assert_eq!(output.stdout, STDOUT);
            assert_eq!(output.code, code);
        });
    }

    #[test]
    fn an_unknown_command_fails_like_a_missing_program() {
        let fixture = Fixture::new();
        block_on(async {
            let computers = fixture.open().await;
            computers.create(request(NAME, IMAGE)).await.unwrap();
            let mut run = computers
                .exec(NAME, exec_spec(shell("nope")), None)
                .await
                .unwrap();
            let output = collect(run.as_mut()).await.unwrap();
            assert_eq!(output.code, UNKNOWN_COMMAND_EXIT);
            assert_eq!(output.stderr, UNKNOWN_COMMAND_STDERR.as_bytes());
        });
    }

    #[test]
    fn a_stopped_computer_takes_no_commands() {
        let fixture = Fixture::new();
        block_on(async {
            let computers = fixture.open().await;
            computers.create(request(NAME, IMAGE)).await.unwrap();
            computers.stop(NAME, None).await.unwrap();
            assert!(matches!(
                computers.exec(NAME, exec_spec(shell("true")), None).await,
                Err(RegistryError::Backend(BackendError::NotRunning(name))) if name == NAME
            ));
        });
    }

    #[test]
    fn a_terminal_replays_its_output_to_the_next_viewer() {
        let fixture = Fixture::new();
        block_on(async {
            let computers = fixture.open().await;
            computers.create(request(NAME, IMAGE)).await.unwrap();
            let job = computers.start_pty(NAME, pty_spec(), None).await.unwrap();
            job.attachment.write(FIRST_INPUT).await.unwrap();
            assert_eq!(
                job.attachment.recv().await.unwrap(),
                Some(PtyEvent::Output(FIRST_INPUT.into()))
            );
            job.attachment.detach().await.unwrap();
            let again = computers
                .backend()
                .attach_pty(NAME, &job.id, REPLAY_BYTES)
                .await
                .unwrap();
            assert_eq!(
                again.recv().await.unwrap(),
                Some(PtyEvent::Output(FIRST_INPUT.into()))
            );
            again.write(SECOND_INPUT).await.unwrap();
            assert_eq!(
                again.recv().await.unwrap(),
                Some(PtyEvent::Output(SECOND_INPUT.into()))
            );
            let jobs = computers.backend().jobs(NAME).await.unwrap();
            assert_eq!(jobs.len(), 1);
            assert_eq!(jobs[0].id, job.id);
        });
    }
}
