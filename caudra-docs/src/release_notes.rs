//! The release notes under `release-notes/`, one `<version>.md` file per release, as Caudra shows them after an
//! update, in `/changelog`, and on the Release notes docs page they build. The same files are the GitHub release
//! bodies, and the release pipeline adds the install and update steps there, so a file holds only what changed: a
//! bullet list of highlights, alerts for anything a user must do, and `###` groups.

use std::cmp::Ordering;
use std::fmt::Write;

use semver::Version;

use crate::markdown::{Fences, atx_heading};
use crate::slug::slugify;
use crate::{SITE_DOCS_URL, SourceError};

pub const RELEASES_URL: &str = "https://github.com/caudra/caudra/releases/tag/";
/// The docs page the notes make, built from the files rather than checked in, so branches that each add notes
/// do not collide in it.
pub const RELEASE_NOTES_PAGE: &str = "release-notes.md";
const PAGE_TITLE: &str = "Release notes";
const PAGE_DESCRIPTION: &str = "What changed in each Caudra release, newest first.";
const PAGE_INTRO: &str = "\
Each release lists what changed, newest first. After an update, the first interactive start shows the notes for \
every release since the one you ran before. Run `/changelog` to read them again, or `/changelog all` for every \
release. [`ui.changelog_on_update`](/docs/configuration/#ui-changelog-on-update) turns the automatic view off.

To install Caudra, follow the [Quick Start](/docs/quick-start/). To update, run \
[`caudra update`](/docs/cli/subcommands/#caudra-update-caudra-rollback). Each release links to its GitHub page, which holds \
the downloads.
";
/// Links into the docs stay on whichever site shows the page, as in the hand-written pages.
const RELATIVE_DOCS_LINK: &str = "](/docs/";
const GITHUB_LINK: &str = " on GitHub";
const NOTES_EXTENSION: &str = ".md";
const TAG_PREFIX: &str = "v";
const TITLE_PREFIX: &str = "Caudra ";
const PREVIEW_PREFIX: &str = "preview.";
const PREVIEW_LABEL: &str = " Preview ";
/// The highest heading a release may use: the modal puts each release under a heading one level up.
const GROUP_LEVEL: u8 = 3;
const QUOTE: char = '>';
const ALERT_OPEN: &str = "[!";
const ALERT_CLOSE: char = ']';
/// GitHub's alert kinds, and the word each one shows in the TUI, which renders no alerts.
const ALERT_KINDS: [(&str, &str); 5] = [
    ("NOTE", "Note"),
    ("TIP", "Tip"),
    ("IMPORTANT", "Important"),
    ("WARNING", "Warning"),
    ("CAUTION", "Caution"),
];
/// Sections the release pipeline writes for GitHub readers, which someone already running the release does not need.
const GENERATED_HEADINGS: [&str; 2] = ["new to caudra?", "updating"];
/// How each of the highlights that open a release starts.
const HIGHLIGHT_MARKER: &str = "- ";

/// How the TUI reaches the notes the binary parses on first use.
pub type ReleaseNotesSource = fn() -> &'static ReleaseNotes;

/// Every release with notes, newest first.
#[derive(Debug)]
pub struct ReleaseNotes {
    releases: Vec<Release>,
}

#[derive(Debug)]
pub struct Release {
    pub version: Version,
    /// The git tag, such as `v0.2.0-preview.4`.
    pub tag: String,
    /// The GitHub release title, such as `Caudra 0.2 Preview 4`.
    pub title: String,
    pub url: String,
    /// The notes as the TUI renders them, with alerts spelled as bold labels.
    pub display: String,
}

impl ReleaseNotes {
    /// Validates `<version>.md` sources against the authoring rules in CONTRIBUTING.md.
    pub fn parse<'a>(
        files: impl IntoIterator<Item = (&'a str, &'a str)>,
    ) -> Result<Self, SourceError> {
        let mut releases = files
            .into_iter()
            .map(|(path, text)| Release::parse(path, text))
            .collect::<Result<Vec<_>, _>>()?;
        releases.sort_by(|a, b| b.version.cmp_precedence(&a.version));
        if let Some(pair) = releases
            .windows(2)
            .find(|pair| pair[0].version.cmp_precedence(&pair[1].version) == Ordering::Equal)
        {
            return Err(SourceError::new(
                &format!("{}{NOTES_EXTENSION}", pair[1].version),
                format!("duplicate notes for {}", pair[0].version),
            ));
        }
        Ok(Self { releases })
    }

    pub fn releases(&self) -> &[Release] {
        &self.releases
    }

    /// The Release notes docs page, [`RELEASE_NOTES_PAGE`]: every release under a heading whose id is its
    /// [`Release::anchor`], with links into the docs made relative.
    pub fn page(&self) -> String {
        let site_link = format!("]({SITE_DOCS_URL}");
        let mut page = format!(
            "---\ntitle: {}\ndescription: {}\n---\n\n{PAGE_INTRO}",
            serde_json::to_string(PAGE_TITLE).expect("title string"),
            serde_json::to_string(PAGE_DESCRIPTION).expect("description string"),
        );
        for release in &self.releases {
            write!(
                page,
                "\n## {} {{#{}}}\n\n{}",
                release.title,
                release.anchor(),
                release.body().replace(&site_link, RELATIVE_DOCS_LINK)
            )
            .expect("writing to a String");
        }
        page
    }

    /// The releases a user updating from `since` to `current` has not seen: newer than `since`, up to and
    /// including `current`, newest first, skipped versions included. Without a `since` it is `current` alone. A
    /// `since` at or above `current`, as after a rollback, leaves nothing.
    pub fn since(&self, since: Option<&str>, current: &str) -> &[Release] {
        let shown = self.up_to(current);
        let end = match since.and_then(|since| Version::parse(since).ok()) {
            Some(since) => shown
                .iter()
                .position(|release| release.version.cmp_precedence(&since).is_le())
                .unwrap_or(shown.len()),
            None => match Version::parse(current) {
                Ok(current) => shown
                    .first()
                    .filter(|release| release.version.cmp_precedence(&current).is_eq())
                    .map_or(0, |_| 1),
                Err(_) => 0,
            },
        };
        &shown[..end]
    }

    /// Every release up to and including `current`, so notes written ahead of a release stay out of the build
    /// that precedes it.
    pub fn up_to(&self, current: &str) -> &[Release] {
        let Ok(current) = Version::parse(current) else {
            return &self.releases;
        };
        let start = self
            .releases
            .iter()
            .position(|release| release.version.cmp_precedence(&current).is_le())
            .unwrap_or(self.releases.len());
        &self.releases[start..]
    }
}

impl Release {
    fn parse(path: &str, text: &str) -> Result<Self, SourceError> {
        let version = path
            .strip_suffix(NOTES_EXTENSION)
            .and_then(|stem| Version::parse(stem).ok())
            .ok_or_else(|| {
                SourceError::new(
                    path,
                    "expected a <version>.md filename, such as 0.2.0-preview.4.md",
                )
            })?;
        let tag = format!("{TAG_PREFIX}{version}");
        Ok(Self {
            title: title(&version),
            url: format!("{RELEASES_URL}{tag}"),
            display: display(path, text)?,
            tag,
            version,
        })
    }

    /// The release as Caudra shows it under its heading, in `/changelog` and on the Release notes docs page: a
    /// link to its GitHub page, then the notes.
    pub fn body(&self) -> String {
        format!(
            "[{}{GITHUB_LINK}]({})\n\n{}",
            self.tag, self.url, self.display
        )
    }

    /// The id of the release's heading on the docs page, from the version, because titles hold dots that the
    /// site and the TUI slug differently.
    pub fn anchor(&self) -> String {
        slugify(&self.tag)
    }
}

/// The GitHub release title, as the release pipeline writes it.
fn title(version: &Version) -> String {
    let preview = version
        .pre
        .as_str()
        .strip_prefix(PREVIEW_PREFIX)
        .filter(|number| {
            !number.starts_with('0')
                && !number.is_empty()
                && number.bytes().all(|b| b.is_ascii_digit())
        });
    match preview {
        Some(number) if version.patch == 0 => format!(
            "{TITLE_PREFIX}{}.{}{PREVIEW_LABEL}{number}",
            version.major, version.minor
        ),
        Some(number) => format!(
            "{TITLE_PREFIX}{}.{}.{}{PREVIEW_LABEL}{number}",
            version.major, version.minor, version.patch
        ),
        None => format!("{TITLE_PREFIX}{version}"),
    }
}

/// Checks the authoring rules and spells each alert marker as a bold label.
fn display(path: &str, text: &str) -> Result<String, SourceError> {
    let text = text.trim();
    if !text.starts_with(HIGHLIGHT_MARKER) {
        return Err(SourceError::new(
            path,
            "start with a bullet list of the release's highlights",
        ));
    }
    let mut display = String::with_capacity(text.len());
    let mut fences = Fences::default();
    for line in text.lines() {
        if fences.step(line) {
            display.push_str(line);
        } else if let Some((level, heading)) = atx_heading(line) {
            check_heading(path, level, heading)?;
            display.push_str(line);
        } else if let Some(kind) = alert(line) {
            let label = ALERT_KINDS
                .iter()
                .find(|(name, _)| *name == kind)
                .map(|(_, label)| label)
                .ok_or_else(|| {
                    SourceError::new(
                        path,
                        format!("unknown alert `[!{kind}]`; use NOTE, TIP, IMPORTANT, WARNING or CAUTION"),
                    )
                })?;
            // A paragraph of its own, or the label runs into the first sentence wherever the quote reflows.
            display.push_str(&format!("{QUOTE} **{label}**\n{QUOTE}"));
        } else {
            display.push_str(line);
        }
        display.push('\n');
    }
    Ok(display)
}

fn check_heading(path: &str, level: u8, heading: &str) -> Result<(), SourceError> {
    if level < GROUP_LEVEL {
        return Err(SourceError::new(
            path,
            format!("group changes under ### headings, not `{heading}`"),
        ));
    }
    let lower = heading.to_lowercase();
    if GENERATED_HEADINGS.iter().any(|generated| {
        lower
            .strip_prefix(generated)
            .is_some_and(|rest| !rest.starts_with(|c: char| c.is_alphanumeric()))
    }) {
        return Err(SourceError::new(
            path,
            format!("leave out `{heading}`: the release pipeline adds install and update steps"),
        ));
    }
    Ok(())
}

/// The kind named by a `> [!KIND]` line, which GitHub shows as an alert.
fn alert(line: &str) -> Option<&str> {
    line.trim_start()
        .strip_prefix(QUOTE)?
        .trim()
        .strip_prefix(ALERT_OPEN)?
        .strip_suffix(ALERT_CLOSE)
}

#[cfg(test)]
mod tests {
    use semver::Version;
    use test_case::test_case;

    use super::{HIGHLIGHT_MARKER, QUOTE, Release, ReleaseNotes, title};
    use crate::fixture::leak;
    use crate::markdown::{Fences, code_span};
    use crate::site;

    const LEAD: &str = "- A change.\n\n";
    const PREVIEW_3: &str = "0.2.0-preview.3";
    const PREVIEW_4: &str = "0.2.0-preview.4";
    const PREVIEW_6: &str = "0.2.0-preview.6";
    const LEAD_ERROR: &str = "highlights";
    const GROUP_ERROR: &str = "### headings";
    const GENERATED_ERROR: &str = "release pipeline adds";
    const ALERT_ERROR: &str = "unknown alert";
    const NAME_ERROR: &str = "<version>.md";
    const DUPLICATE_ERROR: &str = "duplicate notes";
    const WORKSPACE_VERSION: &str = env!("CARGO_PKG_VERSION");
    const DRAFTS_AHEAD: usize = 1;
    const MAX_HIGHLIGHTS: usize = 8;
    const MAX_HIGHLIGHT_WORDS: usize = 35;
    /// The first release written in the short style CONTRIBUTING.md asks for. Its limits only catch bloat:
    /// the guidance, not the test, keeps notes short. Older notes keep the limits they shipped under.
    const CURRENT_FROM: &str = "0.3.0-preview.1";
    const CURRENT_FILE: &str = "0.3.0-preview.2.md";
    const SHIPPED_FILE: &str = "0.2.0-preview.17.md";
    const CURRENT: Limits = Limits {
        bullet_words: 80,
        release_words: 2000,
    };
    const SHIPPED: Limits = Limits {
        bullet_words: 180,
        release_words: 3000,
    };
    /// Marks `docs/AGENTS.md` bans from prose: the em dash and the semicolon.
    const BANNED_MARKS: [char; 2] = ['\u{2014}', ';'];
    const CONTRACTIONS: [&str; 6] = ["n't", "'re", "'ll", "'ve", "'m", "'d"];
    const LONG_RELEASE_ERROR: &str = "release too long";
    const MANY_HIGHLIGHTS_ERROR: &str = "too many highlights";
    const LONG_HIGHLIGHT_ERROR: &str = "highlight too long";
    const LONG_BULLET_ERROR: &str = "bullet too long";
    const BANNED_MARK_ERROR: &str = "banned mark";
    const CONTRACTION_ERROR: &str = "contraction";
    const OLDER: (&str, &str) = (
        "0.2.0-preview.3.md",
        "- Preview 3 fixes things.\n\n### Fixes\n\n- **A fix.** Details.\n",
    );
    const NEWER: (&str, &str) = (
        "0.2.0-preview.4.md",
        "- Preview 4 adds things, see [Permissions](https://caudra.ai/docs/permissions/#modes).\n\n> [!IMPORTANT]\n> **Restart.** Now.\n\n### Features\n\n- **A feature.** Details.\n",
    );
    const NEWER_HEADING: &str = "## Caudra 0.2 Preview 4 {#v0-2-0-preview-4}";
    const OLDER_HEADING: &str = "## Caudra 0.2 Preview 3 {#v0-2-0-preview-3}";
    const PAGE_GITHUB_LINK: &str = "[v0.2.0-preview.4 on GitHub](https://github.com/caudra/caudra/releases/tag/v0.2.0-preview.4)";
    const RELATIVE_LINK: &str = "[Permissions](/docs/permissions/#modes)";
    const ALERT: &str = "> **Important**\n>\n> **Restart.** Now.";
    const FRONT_MATTER: &str = "---\ntitle: \"Release notes\"\n";
    const ABSOLUTE_DOCS_LINK: &str = "](https://caudra.ai/docs/";

    fn notes(versions: &[&str]) -> ReleaseNotes {
        ReleaseNotes::parse(versions.iter().map(|version| {
            (
                leak(format!("{version}.md")),
                leak(format!("{LEAD}### Changes\n\n- **In {version}.** Done.\n")),
            )
        }))
        .unwrap()
    }

    fn versions(releases: &[Release]) -> Vec<String> {
        releases
            .iter()
            .map(|release| release.version.to_string())
            .collect()
    }

    #[test_case("0.2.0-preview.4.md", "### Groups\n", Some(LEAD_ERROR) ; "group_first")]
    #[test_case("0.2.0-preview.4.md", "> [!IMPORTANT]\n> Restart.\n", Some(LEAD_ERROR) ; "alert_first")]
    #[test_case("0.2.0-preview.4.md", "A summary.\n\n### Changes\n\n- **A.** B.\n", Some(LEAD_ERROR) ; "paragraph_first")]
    #[test_case("0.2.0-preview.4.md", "* A change.\n", Some(LEAD_ERROR) ; "star_bullet_first")]
    #[test_case("0.2.0-preview.4.md", "  \n", Some(LEAD_ERROR) ; "empty")]
    #[test_case("0.2.0-preview.4.md", "- A change.\n\n## Changes\n", Some(GROUP_ERROR) ; "h2")]
    #[test_case("0.2.0-preview.4.md", "- A change.\n\n# Caudra\n", Some(GROUP_ERROR) ; "h1")]
    #[test_case("0.2.0-preview.4.md", "- A change.\n\n### New to Caudra?\n", Some(GENERATED_ERROR) ; "new_users")]
    #[test_case("0.2.0-preview.4.md", "- A change.\n\n### Updating from Preview 3\n", Some(GENERATED_ERROR) ; "updating")]
    #[test_case("0.2.0-preview.4.md", "- A change.\n\n> [!DANGER]\n> Stop.\n", Some(ALERT_ERROR) ; "unknown_alert")]
    #[test_case("preview-4.md", "- A change.\n", Some(NAME_ERROR) ; "not_a_version")]
    #[test_case("0.2.0-preview.4.txt", "- A change.\n", Some(NAME_ERROR) ; "not_markdown")]
    #[test_case("0.2.0-preview.4.md", "- A change.\n- Another.\n\n> [!IMPORTANT]\n> Restart.\n\n### Changes\n\n- **A.** B.\n", None ; "highlights_then_alert_and_groups")]
    #[test_case("0.2.0-preview.4.md", "- A change.\n\n### Updates\n\n```md\n## Updating\n```\n", None ; "fenced_and_similar_headings_pass")]
    fn notes_follow_the_authoring_rules(
        path: &'static str,
        text: &'static str,
        error: Option<&str>,
    ) {
        match (ReleaseNotes::parse([(path, text)]), error) {
            (Ok(_), None) => {}
            (Err(found), Some(expected)) => assert!(found.message.contains(expected), "{found}"),
            (result, expected) => panic!("expected {expected:?}, got {result:?}"),
        }
    }

    #[test]
    fn two_files_for_one_version_are_refused() {
        let error = ReleaseNotes::parse([
            ("1.0.0.md", "- A change.\n"),
            ("1.0.0+build.md", "- A change.\n"),
        ])
        .unwrap_err();
        assert!(error.message.contains(DUPLICATE_ERROR), "{error}");
    }

    #[test]
    fn releases_are_newest_first_by_precedence() {
        let notes = notes(&["0.2.0-preview.9", "0.2.0", "0.2.0-preview.10", "0.1.0"]);
        assert_eq!(
            versions(notes.releases()),
            ["0.2.0", "0.2.0-preview.10", "0.2.0-preview.9", "0.1.0"]
        );
    }

    #[test_case(Some("0.2.0-preview.2"), PREVIEW_4 => vec![PREVIEW_4, PREVIEW_3] ; "skipped_versions")]
    #[test_case(Some(PREVIEW_3), PREVIEW_4 => vec![PREVIEW_4] ; "one_step")]
    #[test_case(None, PREVIEW_4 => vec![PREVIEW_4] ; "no_since")]
    #[test_case(Some(PREVIEW_4), PREVIEW_4 => Vec::<&str>::new() ; "same_version")]
    #[test_case(Some(PREVIEW_6), PREVIEW_4 => Vec::<&str>::new() ; "rollback")]
    #[test_case(Some("0.1.0"), PREVIEW_4 => vec![PREVIEW_4, PREVIEW_3, "0.2.0-preview.2"] ; "since_without_notes")]
    #[test_case(Some("garbage"), PREVIEW_4 => vec![PREVIEW_4] ; "unparsable_since")]
    #[test_case(None, "0.2.0-preview.5" => Vec::<&str>::new() ; "current_without_notes")]
    #[test_case(Some(PREVIEW_3), "0.2.0-preview.5" => vec![PREVIEW_4] ; "current_without_notes_keeps_older")]
    fn since_spans_what_the_user_has_not_seen(since: Option<&str>, current: &str) -> Vec<String> {
        let notes = notes(&["0.2.0-preview.2", PREVIEW_3, PREVIEW_4, PREVIEW_6]);
        versions(notes.since(since, current))
    }

    #[test]
    fn up_to_leaves_out_notes_written_ahead() {
        let notes = notes(&[PREVIEW_3, PREVIEW_4, PREVIEW_6]);
        assert_eq!(versions(notes.up_to(PREVIEW_4)), [PREVIEW_4, PREVIEW_3]);
    }

    #[test_case("0.2.0-preview.4" => "Caudra 0.2 Preview 4" ; "preview")]
    #[test_case("0.2.1-preview.2" => "Caudra 0.2.1 Preview 2" ; "patch_preview")]
    #[test_case("0.2.1" => "Caudra 0.2.1" ; "stable")]
    #[test_case("0.2.0-rc.1" => "Caudra 0.2.0-rc.1" ; "other_prerelease")]
    #[test_case("0.2.0-preview.0" => "Caudra 0.2.0-preview.0" ; "preview_zero")]
    #[test_case("0.2.0-preview.1.2" => "Caudra 0.2.0-preview.1.2" ; "preview_with_more_identifiers")]
    fn titles_match_the_release_pipeline(version: &str) -> String {
        title(&Version::parse(version).unwrap())
    }

    struct Limits {
        bullet_words: usize,
        release_words: usize,
    }

    fn limits(path: &str) -> &'static Limits {
        let version = path
            .strip_suffix(".md")
            .and_then(|version| Version::parse(version).ok());
        match version {
            Some(version) if version >= Version::parse(CURRENT_FROM).unwrap() => &CURRENT,
            _ => &SHIPPED,
        }
    }

    fn checked_in_notes() -> ReleaseNotes {
        ReleaseNotes::parse(site::release_notes()).unwrap()
    }

    /// A line as prose: what it says outside its code spans.
    fn prose(line: &str) -> String {
        let mut prose = String::with_capacity(line.len());
        let mut rest = line;
        while let Some(start) = rest.find('`') {
            prose.push_str(&rest[..start]);
            rest = code_span(&rest[start..]).1;
        }
        prose.push_str(rest);
        prose.replace('\u{2019}', "'")
    }

    fn word_count(text: &str) -> usize {
        text.split_whitespace().count()
    }

    /// What a release's notes break of the focus rules in CONTRIBUTING.md: a few one-line highlights, bullets
    /// sized to their change, a release short enough to read, and the docs voice of `docs/AGENTS.md`.
    fn focus_problems(text: &str, limits: &Limits) -> Vec<String> {
        let mut problems = Vec::new();
        let words = word_count(text);
        if words > limits.release_words {
            problems.push(format!(
                "{LONG_RELEASE_ERROR}: {words} words, cut to {}",
                limits.release_words
            ));
        }
        let highlights = text
            .trim_start()
            .lines()
            .take_while(|line| line.starts_with(HIGHLIGHT_MARKER))
            .collect::<Vec<_>>();
        if highlights.len() > MAX_HIGHLIGHTS {
            problems.push(format!(
                "{MANY_HIGHLIGHTS_ERROR}: {}, merge them to {MAX_HIGHLIGHTS}",
                highlights.len()
            ));
        }
        for highlight in highlights {
            let words = word_count(highlight);
            if words > MAX_HIGHLIGHT_WORDS {
                problems.push(format!(
                    "{LONG_HIGHLIGHT_ERROR}: {words} words, cut to {MAX_HIGHLIGHT_WORDS}: {highlight}"
                ));
            }
        }
        let mut fences = Fences::default();
        let mut bullet: Option<(&str, usize)> = None;
        for line in text.lines().chain([""]) {
            let continues = !line.trim().is_empty() && !line.starts_with(['-', '#', QUOTE]);
            match bullet {
                Some((start, words)) if continues => {
                    bullet = Some((start, words + word_count(line)))
                }
                Some((start, words)) if words > limits.bullet_words => {
                    let lead = start.split(['.', ':']).next().unwrap_or(start);
                    problems.push(format!(
                        "{LONG_BULLET_ERROR}: {words} words, cut to {}: {lead}",
                        limits.bullet_words
                    ));
                    bullet = None;
                }
                _ => bullet = None,
            }
            if fences.step(line) {
                continue;
            }
            if line.starts_with(HIGHLIGHT_MARKER) {
                bullet = Some((line, word_count(line)));
            }
            let prose = prose(line);
            for mark in BANNED_MARKS {
                if prose.contains(mark) {
                    problems.push(format!("{BANNED_MARK_ERROR} `{mark}`: {line}"));
                }
            }
            for word in prose.split_whitespace() {
                let word = word
                    .trim_matches(|ch: char| !ch.is_alphanumeric() && ch != '\'')
                    .to_lowercase();
                if CONTRACTIONS.iter().any(|ending| word.ends_with(ending)) {
                    problems.push(format!("{CONTRACTION_ERROR} `{word}`: {line}"));
                }
            }
        }
        problems
    }

    #[test]
    fn checked_in_notes_follow_the_authoring_rules() {
        checked_in_notes();
    }

    #[test]
    fn checked_in_notes_stay_focused() {
        let problems = site::release_notes()
            .into_iter()
            .flat_map(|(path, text)| {
                focus_problems(text, limits(path))
                    .into_iter()
                    .map(move |problem| format!("{path}: {problem}"))
            })
            .collect::<Vec<_>>();
        assert!(problems.is_empty(), "{}", problems.join("\n"));
    }

    #[test_case(SHIPPED_FILE, &"- A change.\n".repeat(MAX_HIGHLIGHTS + 1), MANY_HIGHLIGHTS_ERROR ; "too_many_highlights")]
    #[test_case(SHIPPED_FILE, &format!("- {}\n", "word ".repeat(MAX_HIGHLIGHT_WORDS)), LONG_HIGHLIGHT_ERROR ; "long_highlight")]
    #[test_case(SHIPPED_FILE, &format!("{LEAD}### Changes\n\n- **A.** {}\n", "word ".repeat(SHIPPED.bullet_words)), LONG_BULLET_ERROR ; "long_bullet")]
    #[test_case(CURRENT_FILE, &format!("{LEAD}### Changes\n\n- **A.** {}\n", "word ".repeat(CURRENT.bullet_words)), LONG_BULLET_ERROR ; "current_long_bullet")]
    #[test_case(SHIPPED_FILE, &format!("{LEAD}### Changes\n\n- **A.** {}\n  {}\n", "word ".repeat(SHIPPED.bullet_words / 2), "word ".repeat(SHIPPED.bullet_words / 2)), LONG_BULLET_ERROR ; "long_wrapped_bullet")]
    #[test_case(SHIPPED_FILE, &format!("{LEAD}{}", "- **A.** Short.\n".repeat(SHIPPED.release_words / 3 + 1)), LONG_RELEASE_ERROR ; "long_release")]
    #[test_case(CURRENT_FILE, &format!("{LEAD}{}", "- **A.** Short.\n".repeat(CURRENT.release_words / 3 + 1)), LONG_RELEASE_ERROR ; "current_long_release")]
    #[test_case(SHIPPED_FILE, &format!("{LEAD}- **A.** One \u{2014} two.\n"), BANNED_MARK_ERROR ; "em_dash")]
    #[test_case(SHIPPED_FILE, &format!("{LEAD}- **A.** One; two.\n"), BANNED_MARK_ERROR ; "semicolon")]
    #[test_case(SHIPPED_FILE, &format!("{LEAD}- **A.** It doesn't.\n"), CONTRACTION_ERROR ; "contraction")]
    #[test_case(SHIPPED_FILE, &format!("{LEAD}- **A.** You\u{2019}ll see.\n"), CONTRACTION_ERROR ; "curly_contraction")]
    fn unfocused_notes_are_named(path: &str, text: &str, expected: &str) {
        let problems = focus_problems(text, limits(path));
        assert!(
            problems.iter().any(|problem| problem.contains(expected)),
            "{problems:?}"
        );
    }

    #[test_case(SHIPPED_FILE, "- A change in Caudra's view.\n" ; "possessive")]
    #[test_case(SHIPPED_FILE, "- Run `a; b` and `don't`.\n" ; "code_spans")]
    #[test_case(SHIPPED_FILE, "- A change.\n\n```sh\na; b # don't\n```\n" ; "fenced_code")]
    #[test_case(SHIPPED_FILE, &format!("{LEAD}- **A.** {}\n", "word ".repeat(CURRENT.bullet_words)) ; "shipped_notes_keep_their_limits")]
    fn focused_notes_pass(path: &str, text: &str) {
        assert_eq!(focus_problems(text, limits(path)), Vec::<String>::new());
    }

    /// Changes land in the next release's draft, so a second file ahead of the workspace version is a draft
    /// started in the wrong file.
    #[test]
    fn checked_in_notes_draft_only_the_next_release() {
        let notes = checked_in_notes();
        let ahead = notes.releases().len() - notes.up_to(WORKSPACE_VERSION).len();
        assert!(
            ahead <= DRAFTS_AHEAD,
            "release-notes/ drafts {:?} ahead of {WORKSPACE_VERSION}: merge them into the next release's file",
            versions(&notes.releases()[..ahead])
        );
    }

    #[test]
    fn alerts_become_bold_labels_and_links_name_the_tag() {
        let notes = ReleaseNotes::parse([(
            "0.2.0-preview.4.md",
            "- A change.\n\n> [!IMPORTANT]\n> **Restart.** Now.\n\n```md\n> [!TIP]\n```\n",
        )])
        .unwrap();
        let release = &notes.releases()[0];
        assert_eq!(
            release.display,
            "- A change.\n\n> **Important**\n>\n> **Restart.** Now.\n\n```md\n> [!TIP]\n```\n"
        );
        assert_eq!(release.tag, "v0.2.0-preview.4");
        assert_eq!(
            release.url,
            "https://github.com/caudra/caudra/releases/tag/v0.2.0-preview.4"
        );
        assert!(release.body().starts_with(
            "[v0.2.0-preview.4 on GitHub](https://github.com/caudra/caudra/releases/tag/v0.2.0-preview.4)\n\n- A change."
        ));
        assert_eq!(release.anchor(), "v0-2-0-preview-4");
    }

    fn page() -> String {
        ReleaseNotes::parse([OLDER, NEWER]).unwrap().page()
    }

    #[test_case(FRONT_MATTER ; "front_matter")]
    #[test_case(NEWER_HEADING ; "explicit_id")]
    #[test_case(PAGE_GITHUB_LINK ; "github_link_stays_absolute")]
    #[test_case(RELATIVE_LINK ; "docs_link_becomes_relative")]
    #[test_case(ALERT ; "alert_becomes_a_bold_label")]
    fn the_page_holds(expected: &str) {
        let page = page();
        assert!(page.contains(expected), "{page}");
    }

    #[test]
    fn the_page_lists_releases_newest_first() {
        let page = page();
        let newer = page.find(NEWER_HEADING).unwrap();
        let older = page.find(OLDER_HEADING).unwrap();
        assert!(newer < older, "{page}");
    }

    #[test]
    fn the_page_has_no_absolute_docs_link_and_ends_with_one_newline() {
        let page = page();
        assert!(!page.contains(ABSOLUTE_DOCS_LINK), "{page}");
        assert!(page.ends_with('\n') && !page.ends_with("\n\n"), "{page:?}");
    }
}
