//! The ids tabs go by everywhere but Chromium's own protocol, such as `tab_github-pulls`: named
//! by the agent, read off the page the agent opens, or three random words for the user's tabs.
//! Every browser of a server draws them from one [`TabNames`], so no two tabs share one, and a
//! closed tab's stays taken while the server runs.

use std::collections::HashSet;
use std::iter;
use std::sync::{Arc, Mutex, PoisonError};

use caudra_storage::id::BrowserTabId;
use caudra_storage::{DescriptiveIdCandidates, derived_phrase, random_task_id};
use url::{Host, Url};

use crate::BrowserError;

/// The longest a name's body is before a `-2` suffix tells it from another.
pub const MAX_NAME: usize = 24;
pub const TAB_ID_SHAPE: &str = "tab ids look like tab_github-pulls; browser.status() lists them";
const WORDS_DOMAIN: &str = "caudra-browser.tab-words";
const WWW: &str = "www.";
const PUNYCODE: &str = "xn--";
const IPV6: &str = "ipv6";
const WEB_SCHEMES: &[&str] = &["http", "https"];
/// Second-level labels that are part of a country's suffix, as in `bbc.co.uk`.
const SECOND_LEVELS: &[&str] = &["co", "com", "org", "net", "gov", "edu", "ac"];
const ID_SEGMENT_LEN: usize = 8;

/// The tab names one server handed out.
#[derive(Clone, Default)]
pub struct TabNames(Arc<Mutex<HashSet<String>>>);

impl TabNames {
    /// A name no tab of the server had yet, from the first of `labels` that spells one, else
    /// three random words.
    pub(crate) fn reserve<'a>(&self, labels: impl IntoIterator<Item = &'a str>) -> String {
        let mut taken = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let labelled = labels
            .into_iter()
            .filter_map(|label| DescriptiveIdCandidates::short(label, MAX_NAME))
            .flatten();
        let worded = iter::repeat_with(|| {
            random_task_id()
                .unwrap_or_else(|_| derived_phrase(WORDS_DOMAIN, &taken.len().to_le_bytes()))
        })
        .flat_map(|words| DescriptiveIdCandidates::new(&words, WORDS_DOMAIN));
        let name = labelled
            .chain(worded)
            .filter_map(|body| BrowserTabId::from_body(&body).ok())
            .map(BrowserTabId::into_string)
            .find(|name| !taken.contains(name))
            .unwrap_or_default();
        taken.insert(name.clone());
        name
    }
}

/// `requested` when it reads as a tab id, else why not.
pub fn parse(requested: &str) -> Result<&str, BrowserError> {
    requested
        .parse::<BrowserTabId>()
        .map(|_| requested)
        .map_err(|error| BrowserError::Refused(format!("{error}; {TAB_ID_SHAPE}")))
}

/// What a web page at `url` is called in a tab name: its site's own label, its port when it
/// names one, and the last path segment that reads as a word. `None` for any other page.
pub(crate) fn label_of(url: &str) -> Option<String> {
    let url = Url::parse(url).ok()?;
    if !WEB_SCHEMES.contains(&url.scheme()) {
        return None;
    }
    let site = match url.host()? {
        Host::Domain(domain) => site_of(domain),
        Host::Ipv4(address) => address.to_string(),
        Host::Ipv6(_) => IPV6.to_owned(),
    };
    let port = url.port().map(|port| port.to_string());
    let segment = url
        .path_segments()
        .into_iter()
        .flatten()
        .rev()
        .map(|segment| segment.split_once('.').map_or(segment, |(stem, _)| stem))
        .find(|segment| reads_as_word(segment));
    let parts: Vec<&str> = [Some(site.as_str()), port.as_deref(), segment]
        .into_iter()
        .flatten()
        .collect();
    Some(parts.join(" "))
}

/// The label a domain is registered under: `github` of `docs.github.com`, `bbc` of
/// `www.bbc.co.uk`, and a punycode label as written.
fn site_of(domain: &str) -> String {
    let domain = domain.strip_prefix(WWW).unwrap_or(domain);
    let mut labels: Vec<&str> = domain
        .split('.')
        .filter(|label| !label.is_empty())
        .collect();
    if labels.len() > 1 {
        labels.pop();
    }
    if labels.len() > 1
        && labels
            .last()
            .is_some_and(|label| SECOND_LEVELS.contains(label))
    {
        labels.pop();
    }
    let site = labels.last().copied().unwrap_or(domain);
    site.strip_prefix(PUNYCODE).unwrap_or(site).to_owned()
}

/// Whether a path segment names something rather than holds an id, a hash or escaped text.
fn reads_as_word(segment: &str) -> bool {
    let digits = segment.bytes().filter(u8::is_ascii_digit).count();
    segment.bytes().any(|byte| byte.is_ascii_alphabetic())
        && !segment.contains('%')
        && (digits == 0 || segment.len() < ID_SEGMENT_LEN)
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::{MAX_NAME, TabNames, label_of, parse};

    const PREFIX: &str = "tab_";

    #[test_case("https://github.com/caudra/caudra/pulls", "tab_github-pulls" ; "github_pulls")]
    #[test_case("https://github.com/caudra/caudra/pull/123", "tab_github-pull" ; "numeric_segment_skipped")]
    #[test_case("http://localhost:5173/", "tab_localhost-5173" ; "localhost_with_port")]
    #[test_case("http://127.0.0.1:8080/admin", "tab_127-0-0-1-8080-admin" ; "ip_address")]
    #[test_case("http://[::1]:3000/", "tab_ipv6-3000" ; "ipv6_address")]
    #[test_case("https://docs.example.com/guide/v2/getting-started.html", "tab_example-getting-started" ; "deep_path")]
    #[test_case("https://www.google.com/?q=rust", "tab_google" ; "query_only")]
    #[test_case("https://www.bbc.co.uk/news", "tab_bbc-news" ; "country_suffix")]
    #[test_case("https://bücher.de/", "tab_bcher-kva" ; "unicode_host")]
    #[test_case("https://example.com/a1b2c3d4e5f6a7b8", "tab_example" ; "hash_segment_skipped")]
    #[test_case("https://example.com/%E6%9D%B1%E4%BA%AC", "tab_example" ; "escaped_segment_skipped")]
    #[test_case("https://averyveryverylongsitename.com/and/a/longer-path-segment", "tab_averyveryverylongsitenam" ; "very_long_name_capped")]
    fn a_web_page_names_its_tab(url: &str, expected: &str) {
        let label = label_of(url).unwrap();
        assert_eq!(TabNames::default().reserve([label.as_str()]), expected);
    }

    #[test_case("about:blank" ; "blank")]
    #[test_case("data:text/html,<p>hi</p>" ; "data")]
    fn a_page_off_the_web_has_no_label(url: &str) {
        assert_eq!(label_of(url), None);
    }

    #[test_case("docs login", "tab_docs-login" ; "spaces")]
    #[test_case("  Sign-in: Staging!! ", "tab_sign-in-staging" ; "punctuation")]
    #[test_case("open the docs and log in please", "tab_open-docs-log-in" ; "filler_left_out")]
    #[test_case("check the staging deployment dashboard", "tab_check-staging-deployment" ; "capped_at_a_word")]
    fn an_explicit_name_is_a_slug(name: &str, expected: &str) {
        assert_eq!(TabNames::default().reserve([name]), expected);
    }

    #[test]
    fn an_unusable_name_falls_back_to_the_next_label_then_to_three_words() {
        let names = TabNames::default();

        assert_eq!(names.reserve(["東京", "github pulls"]), "tab_github-pulls");
        let words = names.reserve(["東京"]);

        let body = words.strip_prefix(PREFIX).unwrap();
        assert_eq!(body.split('-').count(), 3, "{words}");
    }

    #[test]
    fn a_clash_takes_the_next_suffix_and_a_closed_name_stays_taken() {
        let names = TabNames::default();

        let reserved: Vec<String> = (0..3).map(|_| names.reserve(["docs"])).collect();

        assert_eq!(reserved, ["tab_docs", "tab_docs-2", "tab_docs-3"]);
    }

    #[test]
    fn browsers_sharing_the_names_never_share_one() {
        let first = TabNames::default();
        let second = first.clone();

        assert_eq!(first.reserve(["docs"]), "tab_docs");
        assert_eq!(second.reserve(["docs"]), "tab_docs-2");
    }

    #[test]
    fn a_suffix_may_pass_the_cap() {
        let names = TabNames::default();
        let long = "a".repeat(MAX_NAME);

        names.reserve([long.as_str()]);

        assert_eq!(names.reserve([long.as_str()]), format!("{PREFIX}{long}-2"));
    }

    #[test_case("tab_docs", true ; "prefixed")]
    #[test_case("docs", false ; "bare")]
    #[test_case("tsk_docs", false ; "foreign_prefix")]
    #[test_case("0123456789ABCDEF0123456789ABCDEF", false ; "chromium_target")]
    fn only_a_prefixed_slug_reads_as_a_tab_id(requested: &str, valid: bool) {
        assert_eq!(parse(requested).is_ok(), valid);
    }
}
