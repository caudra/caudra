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

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    const CAPABILITIES: &str = "capabilities";
    const CREATE: &str = "create_change_requests";

    #[test_case("github", true; "github")]
    #[test_case("jira", false; "jira")]
    fn the_descriptor_says_whether_change_requests_can_be_created(id: &str, creates: bool) {
        let descriptor = serde_json::to_value(integration(id).unwrap().descriptor()).unwrap();

        assert_eq!(descriptor[CAPABILITIES][CREATE], creates);
    }
}
