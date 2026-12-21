//! The directories a hub across a link may reach on this machine. Every
//! path a node service takes resolves, symlinks and all, before it is judged,
//! so neither `..` nor a symlink leads out of them.

use std::borrow::Cow;
use std::io;
use std::path::{Path, PathBuf};

use url::Url;

use crate::link::LiveNodePolicy;

const FILE_SCHEME: &str = "file";
const VIEW_SOURCE: &str = "view-source:";

#[derive(Debug)]
pub struct Roots(RootSource);

#[derive(Debug)]
enum RootSource {
    Fixed(Vec<PathBuf>),
    Live(LiveNodePolicy),
}

impl Roots {
    /// `roots`, each resolved. Fails on one that does not resolve, since it
    /// would hold nothing.
    pub fn new(roots: &[PathBuf]) -> io::Result<Self> {
        roots
            .iter()
            .map(|root| root.canonicalize())
            .collect::<io::Result<_>>()
            .map(|roots| Self(RootSource::Fixed(roots)))
    }

    /// `roots`, each resolved already, taken as they are.
    pub(crate) fn resolved(roots: Vec<PathBuf>) -> Self {
        Self(RootSource::Fixed(roots))
    }

    /// Each root as it resolved.
    pub fn paths(&self) -> Cow<'_, [PathBuf]> {
        match &self.0 {
            RootSource::Fixed(roots) => Cow::Borrowed(roots),
            RootSource::Live(policy) => Cow::Owned(policy.in_effect().roots()),
        }
    }

    pub(crate) fn live(policy: LiveNodePolicy) -> Self {
        Self(RootSource::Live(policy))
    }

    /// The live policy these roots follow, if they follow one.
    pub(crate) fn policy(&self) -> Option<&LiveNodePolicy> {
        match &self.0 {
            RootSource::Fixed(_) => None,
            RootSource::Live(policy) => Some(policy),
        }
    }

    pub(crate) fn snapshot(&self) -> Self {
        Self(RootSource::Fixed(self.paths().into_owned()))
    }

    /// `path` resolved, when it resolves under a root.
    pub(crate) fn resolve(&self, path: &Path) -> Option<PathBuf> {
        let resolved = path.canonicalize().ok()?;
        self.paths()
            .iter()
            .any(|root| resolved.starts_with(root))
            .then_some(resolved)
    }

    pub(crate) fn holds(&self, path: &Path) -> bool {
        self.resolve(path).is_some()
    }

    /// Whether a browser may open `url`: any but a file outside the roots,
    /// its source view included.
    pub(crate) fn opens(&self, url: &str) -> bool {
        let url = url.trim();
        let url = url.strip_prefix(VIEW_SOURCE).unwrap_or(url);
        match Url::parse(url) {
            Ok(parsed) if parsed.scheme() == FILE_SCHEME => {
                parsed.to_file_path().is_ok_and(|path| self.holds(&path))
            }
            _ => true,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    #[cfg(unix)]
    use std::os::unix::fs::symlink;

    use tempfile::TempDir;
    use test_case::test_case;
    use url::Url;

    use super::Roots;

    const ROOT: &str = "root";
    const INSIDE: &str = "root/project";
    const ELSEWHERE: &str = "elsewhere";
    const TRAVERSAL: &str = "root/project/../../elsewhere";
    #[cfg(unix)]
    const LINK: &str = "root/escape";
    const WEB_PAGE: &str = "https://example.com/";

    fn tree() -> (TempDir, Roots) {
        let temp = TempDir::new().unwrap();
        for directory in [INSIDE, ELSEWHERE] {
            fs::create_dir_all(temp.path().join(directory)).unwrap();
        }
        #[cfg(unix)]
        symlink(temp.path().join(ELSEWHERE), temp.path().join(LINK)).unwrap();
        let roots = Roots::new(&[temp.path().join(ROOT)]).unwrap();
        (temp, roots)
    }

    #[test_case(INSIDE, true ; "inside")]
    #[test_case(ELSEWHERE, false ; "outside")]
    #[test_case(TRAVERSAL, false ; "traversal")]
    #[cfg_attr(unix, test_case(LINK, false ; "symlink_out"))]
    fn only_paths_that_resolve_under_a_root_are_held(path: &str, held: bool) {
        let (temp, roots) = tree();

        assert_eq!(roots.holds(&temp.path().join(path)), held);
    }

    #[test_case(INSIDE, true ; "inside")]
    #[test_case(TRAVERSAL, false ; "traversal")]
    #[cfg_attr(unix, test_case(LINK, false ; "symlink_out"))]
    fn a_browser_opens_files_only_under_a_root(path: &str, opens: bool) {
        let (temp, roots) = tree();
        let url = Url::from_file_path(temp.path().join(path)).unwrap();

        assert_eq!(roots.opens(url.as_str()), opens);
        assert_eq!(roots.opens(&format!("view-source:{url}")), opens);
    }

    #[test]
    fn a_browser_opens_any_web_page() {
        let (_temp, roots) = tree();

        assert!(roots.opens(WEB_PAGE));
    }

    #[test]
    fn a_root_that_does_not_resolve_is_refused() {
        let temp = TempDir::new().unwrap();

        assert!(Roots::new(&[temp.path().join(ELSEWHERE)]).is_err());
    }
}
