//! Which project a fingerprinted folder belongs to, judged from the evidence
//! the registry matched. Pure: the caller gathers the matches and acts on the
//! verdict.
//!
//! A remote names a project only when the root commits do not contradict it,
//! since a fork shares its roots and a reused URL can hold other history.
//! Roots alone, a contradicted remote, or remotes matching several projects
//! only suggest, the project of the tracked remote and those whose roots
//! agree first. A plain folder is never bound by evidence alone.

use std::collections::BTreeMap;

use caudra_files::scm::fingerprint::{Fingerprint, FingerprintKind};
use caudra_storage::project_identity::ProjectId;
use caudra_storage::project_registry::{Evidence, EvidenceKind, Matches};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    Bind(ProjectId),
    Suggest(Vec<ProjectId>),
    /// Nothing matches: the folder starts a project of its own.
    Create,
    /// Nothing matches and the folder may not start a project by itself.
    Unbound,
}

/// Every piece of evidence `fingerprint` offers, to look up and to record.
pub fn evidence(fingerprint: &Fingerprint) -> Vec<Evidence> {
    let remotes = fingerprint
        .remotes
        .iter()
        .map(|value| (EvidenceKind::Remote, value));
    let roots = fingerprint
        .roots
        .iter()
        .flatten()
        .map(|value| (EvidenceKind::Root, value));
    let name = Some(&fingerprint.name)
        .filter(|name| !name.is_empty())
        .map(|value| (EvidenceKind::Name, value));
    let packages = fingerprint
        .packages
        .iter()
        .map(|value| (EvidenceKind::Package, value));
    remotes
        .chain(roots)
        .chain(name)
        .chain(packages)
        .map(|(kind, value)| Evidence {
            kind,
            value: value.clone(),
        })
        .collect()
}

/// Decides for `fingerprint` among the projects that matched its evidence.
/// With `auto_bind` off, or for a folder another user owns, a sole match is
/// only suggested.
pub fn decide(
    fingerprint: &Fingerprint,
    matches: &BTreeMap<ProjectId, Matches>,
    auto_bind: bool,
) -> Verdict {
    let verdict = match fingerprint.kind {
        FingerprintKind::Git => git(fingerprint, matches),
        FingerprintKind::Folder => folder(matches),
    };
    match verdict {
        Verdict::Bind(project) if !(auto_bind && fingerprint.trusted) => {
            Verdict::Suggest(vec![project])
        }
        Verdict::Create if !fingerprint.trusted => Verdict::Unbound,
        verdict => verdict,
    }
}

fn git(fingerprint: &Fingerprint, matches: &BTreeMap<ProjectId, Matches>) -> Verdict {
    let mut by_remote = matching(matches, |found| !found.remotes.is_empty());
    if let [project] = by_remote.as_slice() {
        return match roots_agree(fingerprint, &matches[project]) {
            true => Verdict::Bind(*project),
            false => Verdict::Suggest(by_remote),
        };
    }
    if !by_remote.is_empty() {
        by_remote.sort_by_key(|project| {
            let found = &matches[project];
            let preferred = fingerprint
                .preferred_remote
                .as_ref()
                .is_some_and(|remote| found.remotes.contains(remote));
            (!preferred, !roots_agree(fingerprint, found))
        });
        return Verdict::Suggest(by_remote);
    }
    let by_root = matching(matches, |found| !found.roots.is_empty());
    match by_root.is_empty() {
        true => Verdict::Create,
        false => Verdict::Suggest(by_root),
    }
}

fn folder(matches: &BTreeMap<ProjectId, Matches>) -> Verdict {
    let similar = matching(matches, |found| {
        !found.names.is_empty() || !found.packages.is_empty()
    });
    match similar.is_empty() {
        true => Verdict::Unbound,
        false => Verdict::Suggest(similar),
    }
}

/// Unknown roots on either side never contradict.
pub fn roots_agree(fingerprint: &Fingerprint, found: &Matches) -> bool {
    fingerprint.roots.is_none() || !found.roots_known || !found.roots.is_empty()
}

fn matching(
    matches: &BTreeMap<ProjectId, Matches>,
    holds: impl Fn(&Matches) -> bool,
) -> Vec<ProjectId> {
    matches
        .iter()
        .filter(|(_, found)| holds(found))
        .map(|(project, _)| *project)
        .collect()
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use test_case::test_case;

    use super::*;

    const UPSTREAM: &str = "github.com/owner/repo";
    const FORK: &str = "github.com/me/repo";
    const ROOT: &str = "1111111111111111111111111111111111111111";
    const NAME: &str = "notes";
    const PACKAGE: &str = "notes-app";

    fn set(values: &[&str]) -> BTreeSet<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    fn repository(remotes: &[&str], preferred: Option<&str>, roots: bool) -> Fingerprint {
        Fingerprint {
            kind: FingerprintKind::Git,
            remotes: set(remotes),
            preferred_remote: preferred.map(str::to_owned),
            roots: roots.then(|| set(&[ROOT])),
            trusted: true,
            name: NAME.to_owned(),
            packages: BTreeSet::new(),
        }
    }

    fn found(remotes: &[&str], roots: &[&str], roots_known: bool) -> Matches {
        Matches {
            remotes: set(remotes),
            roots: set(roots),
            roots_known,
            ..Matches::default()
        }
    }

    fn one(project: ProjectId, found: Matches) -> BTreeMap<ProjectId, Matches> {
        BTreeMap::from([(project, found)])
    }

    #[test_case(true, &[ROOT], true ; "roots_agree")]
    #[test_case(false, &[], true ; "shallow_clone")]
    #[test_case(true, &[], false ; "project_without_roots")]
    fn a_sole_remote_match_binds(roots: bool, matched_roots: &[&str], roots_known: bool) {
        let project = ProjectId::generate();
        let matches = one(project, found(&[UPSTREAM], matched_roots, roots_known));

        let verdict = decide(&repository(&[UPSTREAM], None, roots), &matches, true);

        assert_eq!(verdict, Verdict::Bind(project));
    }

    #[test]
    fn contradicting_roots_only_suggest() {
        let project = ProjectId::generate();
        let matches = one(project, found(&[UPSTREAM], &[], true));

        let verdict = decide(&repository(&[UPSTREAM], None, true), &matches, true);

        assert_eq!(verdict, Verdict::Suggest(vec![project]));
    }

    #[test]
    fn roots_alone_only_suggest() {
        let project = ProjectId::generate();
        let matches = one(project, found(&[], &[ROOT], true));

        let verdict = decide(&repository(&[UPSTREAM], None, true), &matches, true);

        assert_eq!(verdict, Verdict::Suggest(vec![project]));
    }

    #[test]
    fn a_fork_binds_to_the_original_through_its_upstream_remote() {
        let original = ProjectId::generate();
        let matches = one(original, found(&[UPSTREAM], &[ROOT], true));

        let fork = repository(&[FORK, UPSTREAM], Some(FORK), true);

        assert_eq!(decide(&fork, &matches, true), Verdict::Bind(original));
    }

    #[test_case(Some(FORK), &[ROOT], &[ROOT], true ; "preferred_remote_first")]
    #[test_case(None, &[ROOT], &[ROOT], false ; "no_preference_keeps_order")]
    #[test_case(None, &[], &[ROOT], true ; "agreeing_roots_first")]
    fn remotes_matching_two_projects_only_suggest(
        preferred: Option<&str>,
        original_roots: &[&str],
        fork_roots: &[&str],
        fork_first: bool,
    ) {
        let original = ProjectId::generate();
        let fork = ProjectId::generate();
        let matches = BTreeMap::from([
            (original, found(&[UPSTREAM], original_roots, true)),
            (fork, found(&[FORK], fork_roots, true)),
        ]);

        let verdict = decide(
            &repository(&[FORK, UPSTREAM], preferred, true),
            &matches,
            true,
        );

        let mut expected = vec![original, fork];
        expected.sort();
        if fork_first {
            expected = vec![fork, original];
        }
        assert_eq!(verdict, Verdict::Suggest(expected));
    }

    #[test_case(false, true ; "auto_bind_off")]
    #[test_case(true, false ; "foreign_owner")]
    fn a_sole_match_is_suggested_when_binding_is_not_allowed(auto_bind: bool, trusted: bool) {
        let project = ProjectId::generate();
        let matches = one(project, found(&[UPSTREAM], &[ROOT], true));
        let mut fingerprint = repository(&[UPSTREAM], None, true);
        fingerprint.trusted = trusted;

        let verdict = decide(&fingerprint, &matches, auto_bind);

        assert_eq!(verdict, Verdict::Suggest(vec![project]));
    }

    #[test_case(true, Verdict::Create ; "owned_repository_creates")]
    #[test_case(false, Verdict::Unbound ; "foreign_repository_stays_unbound")]
    fn nothing_matches(trusted: bool, expected: Verdict) {
        let mut fingerprint = repository(&[UPSTREAM], None, true);
        fingerprint.trusted = trusted;

        assert_eq!(decide(&fingerprint, &BTreeMap::new(), true), expected);
    }

    #[test]
    fn a_plain_folder_is_only_suggested_by_name_or_package() {
        let by_name = ProjectId::generate();
        let by_package = ProjectId::generate();
        let folder = Fingerprint {
            kind: FingerprintKind::Folder,
            remotes: BTreeSet::new(),
            preferred_remote: None,
            roots: None,
            trusted: true,
            name: NAME.to_owned(),
            packages: set(&[PACKAGE]),
        };
        let matches = BTreeMap::from([
            (
                by_name,
                Matches {
                    names: set(&[NAME]),
                    ..Matches::default()
                },
            ),
            (
                by_package,
                Matches {
                    packages: set(&[PACKAGE]),
                    ..Matches::default()
                },
            ),
        ]);

        assert_eq!(
            decide(&folder, &matches, true),
            Verdict::Suggest(vec![by_name, by_package])
        );
        assert_eq!(decide(&folder, &BTreeMap::new(), true), Verdict::Unbound);
    }

    #[test]
    fn evidence_covers_every_signal() {
        let mut fingerprint = repository(&[UPSTREAM], None, true);
        fingerprint.packages = set(&[PACKAGE]);

        let kinds: Vec<EvidenceKind> = evidence(&fingerprint)
            .into_iter()
            .map(|item| item.kind)
            .collect();

        assert_eq!(
            kinds,
            [
                EvidenceKind::Remote,
                EvidenceKind::Root,
                EvidenceKind::Name,
                EvidenceKind::Package
            ]
        );
    }
}
