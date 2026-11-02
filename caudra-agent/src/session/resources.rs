use std::sync::Arc;

use arc_swap::ArcSwap;

use crate::{AnswerBroker, SharedHistory, background::BackgroundTasks, workflow::WorkflowHandle};

#[derive(Clone)]
pub struct SessionReadResources {
    pub history: SharedHistory,
    pub answers: Arc<AnswerBroker>,
    pub background: Option<BackgroundTasks>,
    pub workflow: Option<WorkflowHandle>,
}

/// Readers follow the current incarnation without sharing its mirror with a
/// retiring writer. Replace the resources before publishing its Boundary.
#[derive(Clone)]
pub struct SessionResourceSlot(Arc<ArcSwap<SessionReadResources>>);

impl SessionResourceSlot {
    pub fn new(resources: SessionReadResources) -> Self {
        Self(Arc::new(ArcSwap::from_pointee(resources)))
    }

    pub fn load(&self) -> Arc<SessionReadResources> {
        self.0.load_full()
    }

    pub fn replace(&self, resources: Arc<SessionReadResources>) -> Arc<SessionReadResources> {
        self.0.swap(resources)
    }
}
