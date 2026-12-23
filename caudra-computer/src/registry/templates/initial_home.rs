use std::time::Duration;

use caudra_storage::computers::{ComputerKind, LifecycleError, SystemId, SystemState};
use caudra_storage::id::ComputerId;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{Computers, RegistryError, SystemDisk, TEMPLATE_VERSION, decode, home_user, runtime};
use crate::backend::{BackendError, FreshSource, FreshSpec, Size};
use crate::firewall::Policy;

const MAX_REQUEST: usize = 110 * 1024;
const MAX_ERROR: usize = 512;
const INSPECTOR_MEMORY_MIB: u32 = 512;
const INSPECTOR_DISK_GIB: u32 = 1;
const INSPECTOR_LIMIT: Duration = Duration::from_secs(120);
const WRONG_TARGET: &str = "Choose a running draft or a sealed version to inspect.";
const READ_ONLY: &str = "A sealed version only supports viewing its initial files.";
const TOO_LARGE: &str = "The selection is too large. Try fewer files at a time.";
const BAD_REPLY: &str =
    "Could not read the initial home response. Refresh the file list and try again.";

#[derive(Deserialize)]
pub struct InitialHomeRequest {
    template: ComputerId,
    revision: u64,
    boot: Option<u64>,
    system: Option<SystemId>,
    #[serde(flatten)]
    action: Action,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Area {
    Initial,
    Draft,
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum Action {
    List {
        area: Area,
    },
    Read {
        area: Area,
        path: String,
        token: String,
    },
    Write {
        path: String,
        content: String,
        #[serde(deserialize_with = "Option::deserialize")]
        expected: Option<String>,
        executable: bool,
    },
    Mkdir {
        path: String,
    },
    Rename {
        path: String,
        token: String,
        to: String,
    },
    Remove {
        path: String,
        token: String,
    },
    Review {
        paths: Vec<String>,
    },
    Import {
        changes: Vec<Value>,
    },
}

fn inspector(template: ComputerId) -> String {
    format!("{template}-skel")
}

impl Computers {
    pub async fn initial_home(&self, request: InitialHomeRequest) -> Result<Value, RegistryError> {
        let InitialHomeRequest {
            template,
            revision,
            boot,
            system,
            action,
        } = request;
        let payload =
            serde_json::to_vec(&action).map_err(|_| RegistryError::Invalid(TOO_LARGE.into()))?;
        if payload.len() > MAX_REQUEST {
            return Err(RegistryError::Invalid(TOO_LARGE.into()));
        }
        let exclusive =
            system.is_some() || !matches!(action, Action::Read { .. } | Action::List { .. });
        let draft = self.draft_record(template).await?;
        let (draft, _lock) = if exclusive {
            self.lease(&draft.name, Some(&template)).await?
        } else {
            self.access(&draft.name, Some(&template)).await?
        };
        let state = self.ready_at(&draft, boot).await?;
        if state.kind != ComputerKind::Draft || self.template(template).await?.revision != revision
        {
            return Err(LifecycleError::Changed(TEMPLATE_VERSION).into());
        }
        let settings = decode(&draft)?;
        let user = home_user(&settings)?;
        match (boot, system) {
            (Some(_), None) => {
                let _in_use = self.in_use(&draft.name);
                let name = runtime(&draft, &state);
                self.backend
                    .verify_home(&name, &template.to_string())
                    .await?;
                self.home_reply(&name, user, payload).await
            }
            (None, Some(system)) => {
                if !matches!(
                    action,
                    Action::List {
                        area: Area::Initial
                    } | Action::Read {
                        area: Area::Initial,
                        ..
                    }
                ) {
                    return Err(RegistryError::Invalid(READ_ONLY.into()));
                }
                let saved = self.system(system).await?;
                if saved.template != template
                    || !matches!(
                        saved.state,
                        SystemState::Candidate | SystemState::Tested | SystemState::Published
                    )
                {
                    return Err(LifecycleError::Changed(TEMPLATE_VERSION).into());
                }
                self.inspect_system(template, SystemDisk::read(&saved)?, user, payload)
                    .await
            }
            _ => Err(RegistryError::Invalid(WRONG_TARGET.into())),
        }
    }

    async fn home_reply(
        &self,
        name: &str,
        user: &str,
        payload: Vec<u8>,
    ) -> Result<Value, RegistryError> {
        let bytes = self.backend.initial_home(name, user, payload).await?;
        let answer: Value =
            serde_json::from_slice(&bytes).map_err(|_| RegistryError::Invalid(BAD_REPLY.into()))?;
        if !answer.is_object() {
            return Err(RegistryError::Invalid(BAD_REPLY.into()));
        }
        if let Some(error) = answer.get("error") {
            let message = error
                .as_str()
                .filter(|s| s.len() <= MAX_ERROR && !s.chars().any(char::is_control))
                .unwrap_or(BAD_REPLY);
            return Err(RegistryError::Invalid(message.to_owned()));
        }
        Ok(answer)
    }

    async fn inspect_system(
        &self,
        template: ComputerId,
        disk: SystemDisk,
        user: &str,
        payload: Vec<u8>,
    ) -> Result<Value, RegistryError> {
        let name = inspector(template);
        let spec = FreshSpec {
            name: name.clone(),
            home: Some(name.clone()),
            node: None,
            source: FreshSource::Capture(disk.capture),
            size: Size {
                cpus: 1,
                memory_mib: self.config.max_memory_mib.min(INSPECTOR_MEMORY_MIB),
                disk_gib: disk.root_gib,
            },
            policy: Policy::offline(),
            max_duration: Some(INSPECTOR_LIMIT),
            desktop: None,
        };
        self.check_disks(&spec.size, INSPECTOR_DISK_GIB)?;
        self.clear_inspector(template).await?;
        let capacity = self.ensure_capacity().await?;
        self.backend.create_home(&name, INSPECTOR_DISK_GIB).await?;
        let result = async {
            self.backend.launch(&spec).await?;
            drop(capacity);
            self.backend
                .verify_policy(&name, &spec.policy, None)
                .await?;
            self.home_reply(&name, user, payload).await
        }
        .await;
        self.clear_inspector(template).await?;
        result
    }

    pub(super) async fn clear_inspector(&self, template: ComputerId) -> Result<(), RegistryError> {
        let name = inspector(template);
        match self.backend.info(&name).await {
            Ok(info) => {
                self.backend.verify_home(&name, &name).await?;
                if info.state.is_up() {
                    self.backend.stop(&name).await?;
                }
                self.backend.remove(&name).await?;
            }
            Err(BackendError::NotFound(_)) => {}
            Err(error) => return Err(error.into()),
        }
        self.backend.remove_home(&name).await?;
        Ok(())
    }
}
