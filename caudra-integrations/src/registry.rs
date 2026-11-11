//! Every integration this build offers. The one place outside an
//! integration's own module that names a service.

use crate::github::GitHub;
use crate::integration::Integration;
use crate::jira::Jira;

static GITHUB: GitHub = GitHub;
static JIRA: Jira = Jira;
static INTEGRATIONS: [&dyn Integration; 2] = [&GITHUB, &JIRA];

pub fn integrations() -> &'static [&'static dyn Integration] {
    &INTEGRATIONS
}

pub fn integration(id: &str) -> Option<&'static dyn Integration> {
    integrations()
        .iter()
        .copied()
        .find(|integration| integration.descriptor().id == id)
}
