//! Every integration this build offers. The one place outside an
//! integration's own module that names a service.

use std::time::Duration;

use crate::connection::RequestPolicy;
use crate::gitea::{self, Flavor, Forge};
use crate::github::GitHub;
use crate::gitlab::GitLab;
use crate::integration::Integration;
use crate::jira::Jira;

/// Codeberg limits requests per address at its proxy, so its connections
/// send fewer at once and ask again less often.
const CODEBERG_POLICY: RequestPolicy = RequestPolicy {
    max_in_flight: 4,
    fresh_for: Duration::from_secs(30),
};

static GITHUB: GitHub = GitHub;
static GITLAB: GitLab = GitLab;
static GITEA: Forge = Forge::new(&gitea::GITEA, Flavor::Gitea, RequestPolicy::DEFAULT);
static FORGEJO: Forge = Forge::new(&gitea::FORGEJO, Flavor::Forgejo, RequestPolicy::DEFAULT);
static CODEBERG: Forge = Forge::new(&gitea::CODEBERG, Flavor::Forgejo, CODEBERG_POLICY);
static JIRA: Jira = Jira;
static INTEGRATIONS: [&dyn Integration; 6] = [&GITHUB, &GITLAB, &GITEA, &FORGEJO, &CODEBERG, &JIRA];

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
    use crate::api::path_segments;
    use crate::connection::CredentialSource;
    use crate::integration::ViewedFilesMode;

    const CAPABILITIES: &str = "capabilities";
    const CREATE: &str = "create_change_requests";
    const VIEWED_FILES: &str = "viewed_files";
    const AUTOLINKS: &str = "autolinks";

    #[test_case("github", true; "github")]
    #[test_case("gitlab", true; "gitlab")]
    #[test_case("gitea", true; "gitea")]
    #[test_case("forgejo", true; "forgejo")]
    #[test_case("codeberg", true; "codeberg")]
    #[test_case("jira", false; "jira")]
    fn the_descriptor_says_whether_change_requests_can_be_created(id: &str, creates: bool) {
        let descriptor = serde_json::to_value(integration(id).unwrap().descriptor()).unwrap();

        assert_eq!(descriptor[CAPABILITIES][CREATE], creates);
    }

    #[test_case("github", "host"; "github")]
    #[test_case("gitlab", "server"; "gitlab")]
    #[test_case("gitea", "server"; "gitea")]
    #[test_case("forgejo", "server"; "forgejo")]
    #[test_case("codeberg", "server"; "codeberg")]
    #[test_case("jira", "none"; "jira")]
    fn the_descriptor_says_where_viewed_marks_live(id: &str, mode: &str) {
        let descriptor = serde_json::to_value(integration(id).unwrap().descriptor()).unwrap();

        assert_eq!(descriptor[CAPABILITIES][VIEWED_FILES], mode);
    }

    #[test_case("gitea", "Gitea", None, false, true, ".gitea/pull_request_template.md"; "gitea")]
    #[test_case("forgejo", "Forgejo", None, true, false, ".forgejo/pull_request_template.md"; "forgejo")]
    #[test_case("codeberg", "Codeberg", Some("codeberg.org"), true, false, ".forgejo/pull_request_template.md"; "codeberg")]
    fn a_gitea_family_descriptor_says_what_its_product_offers(
        id: &str,
        name: &str,
        fixed_host: Option<&str>,
        comment_ranges: bool,
        approve_workflows: bool,
        template: &str,
    ) {
        let descriptor = integration(id).unwrap().descriptor();
        let capabilities = &descriptor.capabilities;

        assert_eq!((descriptor.id, descriptor.name), (id, name));
        assert_eq!(descriptor.fixed_host, fixed_host);
        assert_eq!(descriptor.sources, [CredentialSource::Token]);
        assert_eq!(descriptor.cli_name, None);
        assert_eq!(capabilities.comment_ranges, comment_ranges);
        assert_eq!(capabilities.approve_workflows, approve_workflows);
        assert_eq!(capabilities.viewed_files, ViewedFilesMode::Server);
        assert!(!capabilities.revert && !capabilities.issues_need_repository);
        assert!(
            capabilities
                .change_request_templates
                .files
                .contains(&template)
        );
    }

    #[test_case("github", "repos/octo/hello/issues", Some("octo/hello"); "a_repository")]
    #[test_case("github", "search/code", None; "a_search")]
    #[test_case("github", "graphql", None; "a_query")]
    #[test_case("github", "repositories/12/issues", None; "a_repository_by_its_number")]
    #[test_case("gitea", "repos/octo/hello", Some("octo/hello"); "a_repository_of_a_forge")]
    #[test_case("gitea", "repos/issues/search", None; "a_search_of_every_repository")]
    #[test_case("gitlab", "projects/12/issues", None; "a_project_by_its_number")]
    #[test_case("jira", "issue/proj-12/comment", Some("PROJ"); "an_issue")]
    #[test_case("jira", "issue/picker", None; "a_search_of_every_issue")]
    fn a_request_stays_in_the_repository_its_path_names(
        id: &str,
        path: &str,
        repository: Option<&str>,
    ) {
        let segments = path_segments(path).unwrap();
        let found = integration(id).unwrap().repository_of(&segments);
        assert_eq!(found.as_deref(), repository);
    }

    #[test_case("gitea", RequestPolicy::DEFAULT; "gitea")]
    #[test_case("forgejo", RequestPolicy::DEFAULT; "forgejo")]
    #[test_case("codeberg", CODEBERG_POLICY; "codeberg")]
    fn each_gitea_family_service_sends_by_its_request_policy(id: &str, policy: RequestPolicy) {
        assert_eq!(integration(id).unwrap().request_policy(), policy);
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
