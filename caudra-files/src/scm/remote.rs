//! Where a commit can be read on the code host a remote lives on.

use gix::Url;
use gix::bstr::ByteSlice;
use gix::url::Scheme;
use serde::{Deserialize, Serialize};

const HTTPS: &str = "https";
const HTTP: &str = "http";
const GIT_SUFFIX: &str = ".git";
const PATH_SEPARATOR: char = '/';
const HOST_LABEL_SEPARATOR: char = '.';
const DEFAULT_COMMIT_PATH: &str = "commit";
/// Hosts that keep commit pages elsewhere, matched against a label of the
/// host name, such as `gitlab` in `gitlab.example.com`.
const COMMIT_PATHS: [(&str, &str); 2] = [("gitlab", "-/commit"), ("bitbucket", "commits")];

/// The repository's page on a code host, read from a remote's URL. It keeps
/// no user name or password the URL carried.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebRemote {
    scheme: WebScheme,
    host: String,
    port: Option<u16>,
    path: String,
}

/// A remote with a code host page, and its name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NamedWebRemote {
    pub name: String,
    pub web: WebRemote,
}

impl WebRemote {
    /// `None` for a remote that has no web page, such as a local path.
    pub fn from_url(url: &Url) -> Option<Self> {
        let scheme = match url.scheme {
            Scheme::Https | Scheme::Ssh | Scheme::Git => WebScheme::Https,
            Scheme::Http => WebScheme::Http,
            Scheme::File | Scheme::Ext | Scheme::Helper(_) | Scheme::HelperUrl(_) => return None,
        };
        let host = url.host().filter(|host| !host.is_empty())?.to_owned();
        let path = url.path_query_fragment().path.to_str().ok()?;
        let path = path.trim_matches(PATH_SEPARATOR);
        let path = path
            .strip_suffix(GIT_SUFFIX)
            .unwrap_or(path)
            .trim_end_matches(PATH_SEPARATOR);
        if path.is_empty() {
            return None;
        }
        Some(Self {
            scheme,
            host,
            port: url
                .port
                .filter(|_| matches!(url.scheme, Scheme::Http | Scheme::Https)),
            path: path.to_owned(),
        })
    }

    /// The host name, without a port.
    pub fn host(&self) -> &str {
        &self.host
    }

    /// The repository's path on the host, such as `owner/name`, without
    /// `.git`.
    pub fn path(&self) -> &str {
        &self.path
    }

    /// The host name, with the port an HTTP(S) URL named.
    pub fn authority(&self) -> String {
        match self.port {
            Some(port) => format!("{}:{port}", self.host),
            None => self.host.clone(),
        }
    }

    pub fn commit_url(&self, id: &str) -> String {
        format!(
            "{}://{}/{}/{}/{id}",
            self.scheme.as_str(),
            self.authority(),
            self.path,
            self.commit_path()
        )
    }

    fn commit_path(&self) -> &'static str {
        COMMIT_PATHS
            .iter()
            .find(|(label, _)| {
                self.host
                    .split(HOST_LABEL_SEPARATOR)
                    .any(|part| part.eq_ignore_ascii_case(label))
            })
            .map_or(DEFAULT_COMMIT_PATH, |(_, path)| path)
    }
}

/// How a code host serves a [`WebRemote`]'s pages.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
enum WebScheme {
    Https,
    Http,
}

impl WebScheme {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Https => HTTPS,
            Self::Http => HTTP,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::WebRemote;
    use test_case::test_case;

    const ID: &str = "0123456789abcdef0123456789abcdef01234567";

    #[test_case("https://github.com/owner/repo.git", "https://github.com/owner/repo/commit/"; "https")]
    #[test_case("https://github.com/owner/repo", "https://github.com/owner/repo/commit/"; "https_without_suffix")]
    #[test_case("https://github.com/owner/repo.git/", "https://github.com/owner/repo/commit/"; "trailing_slash")]
    #[test_case("https://user:secret@github.com/owner/repo.git", "https://github.com/owner/repo/commit/"; "credentials_dropped")]
    #[test_case("git@github.com:owner/repo.git", "https://github.com/owner/repo/commit/"; "scp_like")]
    #[test_case("ssh://git@github.com/owner/repo.git", "https://github.com/owner/repo/commit/"; "ssh")]
    #[test_case("ssh://git@git.example.com:2222/owner/repo.git", "https://git.example.com/owner/repo/commit/"; "ssh_port_dropped")]
    #[test_case("git://git.example.com/owner/repo.git", "https://git.example.com/owner/repo/commit/"; "git_protocol")]
    #[test_case("http://localhost:3000/owner/repo.git", "http://localhost:3000/owner/repo/commit/"; "http_keeps_port")]
    #[test_case("https://git.example.com:8443/owner/repo.git", "https://git.example.com:8443/owner/repo/commit/"; "https_keeps_port")]
    #[test_case("git@gitlab.com:group/subgroup/repo.git", "https://gitlab.com/group/subgroup/repo/-/commit/"; "gitlab")]
    #[test_case("https://gitlab.example.com/team/repo.git", "https://gitlab.example.com/team/repo/-/commit/"; "self_hosted_gitlab")]
    #[test_case("git@bitbucket.org:team/repo.git", "https://bitbucket.org/team/repo/commits/"; "bitbucket")]
    #[test_case("https://notgitlab.example.com/team/repo.git", "https://notgitlab.example.com/team/repo/commit/"; "label_must_match_whole")]
    fn commit_url_of_remote(remote: &str, page: &str) {
        let url = gix::url::parse(remote).unwrap();
        let web = WebRemote::from_url(&url).expect("a code host");
        assert_eq!(web.commit_url(ID), format!("{page}{ID}"));
    }

    #[test_case("git@GitHub.com:owner/repo.git", "github.com", "owner/repo"; "scp_like_lowercased")]
    #[test_case("https://user:secret@ghe.example.com:8443/group/sub/repo.git/", "ghe.example.com", "group/sub/repo"; "https_with_port")]
    fn host_and_path_of_remote(remote: &str, host: &str, path: &str) {
        let url = gix::url::parse(remote).unwrap();
        let web = WebRemote::from_url(&url).expect("a code host");
        assert_eq!((web.host(), web.path()), (host, path));
    }

    #[test_case("/srv/git/repo.git"; "local_path")]
    #[test_case("file:///srv/git/repo.git"; "file_url")]
    #[test_case("https://github.com/"; "no_path")]
    fn no_web_page(remote: &str) {
        let url = gix::url::parse(remote).unwrap();
        assert_eq!(WebRemote::from_url(&url), None);
    }
}
