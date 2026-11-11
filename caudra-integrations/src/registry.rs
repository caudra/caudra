//! Every integration this build offers. The one place outside an
//! integration's own module that names a service.

use crate::github::GitHub;
use crate::integration::Integration;

static GITHUB: GitHub = GitHub;
static INTEGRATIONS: [&dyn Integration; 1] = [&GITHUB];

pub fn integrations() -> &'static [&'static dyn Integration] {
    &INTEGRATIONS
}

pub fn integration(id: &str) -> Option<&'static dyn Integration> {
    integrations()
        .iter()
        .copied()
        .find(|integration| integration.descriptor().id == id)
}
