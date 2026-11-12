//! Every integration this build offers. The one place outside an
//! integration's own module that names a service.

use crate::github::GitHub;
use crate::gitlab::GitLab;
use crate::integration::Integration;
use crate::jira::Jira;

static GITHUB: GitHub = GitHub;
static GITLAB: GitLab = GitLab;
static JIRA: Jira = Jira;
static INTEGRATIONS: [&dyn Integration; 3] = [&GITHUB, &GITLAB, &JIRA];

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
    const VIEWED_FILES: &str = "viewed_files";
    const AUTOLINKS: &str = "autolinks";

    #[test_case("github", true; "github")]
    #[test_case("gitlab", true; "gitlab")]
    #[test_case("jira", false; "jira")]
    fn the_descriptor_says_whether_change_requests_can_be_created(id: &str, creates: bool) {
        let descriptor = serde_json::to_value(integration(id).unwrap().descriptor()).unwrap();

        assert_eq!(descriptor[CAPABILITIES][CREATE], creates);
    }

    #[test_case("github", "host"; "github")]
    #[test_case("gitlab", "server"; "gitlab")]
    #[test_case("jira", "none"; "jira")]
    fn the_descriptor_says_where_viewed_marks_live(id: &str, mode: &str) {
        let descriptor = serde_json::to_value(integration(id).unwrap().descriptor()).unwrap();

        assert_eq!(descriptor[CAPABILITIES][VIEWED_FILES], mode);
    }

    #[test]
    fn an_autolink_is_data_the_browser_fills_in() {
        let descriptor = serde_json::to_value(integration("github").unwrap().descriptor()).unwrap();

        assert_eq!(
            descriptor[CAPABILITIES][AUTOLINKS][0],
            serde_json::json!({
                "form": "number", "sigil": "#", "kinds": ["issue", "change_request"],
                "url": "https://{host}/{repo}/issues/{number}",
            })
        );
    }
}
