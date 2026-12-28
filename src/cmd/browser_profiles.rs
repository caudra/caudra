//! `caudra browser`: the browsers that the running `caudra serve` runs and the named profiles it
//! keeps.

use std::env;
use std::io::Write;
use std::iter;
use std::path::{self, PathBuf};

use caudra_browser::wire::{CookieImport, CookieReport, DomainCookies, RunningBrowser};
use caudra_serve::{
    CookieProfile, browser_profiles, create_browser_profile, delete_browser_profile,
    import_browser_cookies, preview_browser_cookies, running_browsers,
    set_browser_profile_extensions, set_browser_profile_filter_lists, stop_browser,
    use_browser_profile,
};
use caudra_storage::StateDir;
use color_eyre::Result;
use color_eyre::eyre::{Context, eyre};

use super::message::local_time;
use super::mobile::confirm;
use super::storage::bytes;
use crate::cli::{BrowserAction, BrowserCookiesAction, BrowserProfileAction};

const NO_BROWSERS: &str = "No running browsers";
const STOPPED: &str = "Stopped the browser of profile";
const NO_PROFILES: &str = "No named browser profiles";
const CREATED: &str = "Created browser profile";
const DELETED: &str = "Deleted browser profile";
const USES: &str = "The project now uses browser profile";
const USES_OWN: &str = "The project now uses its own browser profile";
const RUNNING: &str = "running";
const NO_SUCH_PROFILE: &str = "No named browser profile";
const NO_FILTER_LISTS: &str = "The profile has no filter lists";
const NO_EXTENSIONS: &str = "The profile has no extensions";
const SEPARATOR: &str = ", ";
const NOTHING_TO_IMPORT: &str = "No cookies imported";

pub(super) fn run(action: BrowserAction, out: &mut impl Write) -> Result<()> {
    let state = StateDir::resolve().context("resolve data directory")?;
    match action {
        BrowserAction::List { json } => {
            let running = running_browsers(&state)?;
            if running.is_empty() && !json {
                writeln!(out, "{NO_BROWSERS}")?;
            }
            for browser in &running {
                match json {
                    true => writeln!(out, "{}", serde_json::to_string(browser)?)?,
                    false => writeln!(out, "{}", describe_running(browser))?,
                }
            }
            Ok(())
        }
        BrowserAction::Stop { profiles, all } => {
            let profiles = match all {
                true => running_browsers(&state)?
                    .into_iter()
                    .map(|browser| browser.profile)
                    .collect(),
                false => profiles,
            };
            if profiles.is_empty() {
                writeln!(out, "{NO_BROWSERS}")?;
            }
            for profile in profiles {
                stop_browser(&state, &profile).with_context(|| format!("stop {profile}"))?;
                writeln!(out, "{STOPPED} {profile}")?;
            }
            Ok(())
        }
        BrowserAction::Profile { action } => run_profile(&state, action, out),
    }
}

fn describe_running(browser: &RunningBrowser) -> String {
    let projects = browser.projects.iter().map(|project| {
        let name = project.name.as_ref().unwrap_or(&project.id);
        match project.tabs {
            1 => format!("{name} (1 tab)"),
            tabs => format!("{name} ({tabs} tabs)"),
        }
    });
    iter::once(browser.profile.clone())
        .chain(projects)
        .chain(browser.memory_bytes.map(bytes))
        .chain(browser.pid.map(|pid| format!("pid {pid}")))
        .collect::<Vec<_>>()
        .join(SEPARATOR)
}

fn run_profile(state: &StateDir, action: BrowserProfileAction, out: &mut impl Write) -> Result<()> {
    match action {
        BrowserProfileAction::List { json } => {
            let profiles = browser_profiles(state)?;
            if profiles.is_empty() && !json {
                writeln!(out, "{NO_PROFILES}")?;
            }
            for profile in &profiles {
                if json {
                    writeln!(out, "{}", serde_json::to_string(profile)?)?;
                    continue;
                }
                let mut parts = vec![
                    profile.name.clone(),
                    format!("created {}", local_time(profile.created_ms)),
                    format!("used by {} projects", profile.projects.len()),
                ];
                if profile.running {
                    parts.push(RUNNING.to_owned());
                }
                writeln!(out, "{}", parts.join(SEPARATOR))?;
            }
        }
        BrowserProfileAction::Create { name } => {
            let created = create_browser_profile(state, &name)?;
            writeln!(out, "{CREATED} {}", created.name)?;
        }
        BrowserProfileAction::Delete { name } => {
            delete_browser_profile(state, &name)?;
            writeln!(out, "{DELETED} {name}")?;
        }
        BrowserProfileAction::Use { name, project } => {
            let directory = project_directory(project)?;
            use_browser_profile(state, &directory, name.as_deref())?;
            match name {
                Some(name) => writeln!(out, "{USES} {name}")?,
                None => writeln!(out, "{USES_OWN}")?,
            }
        }
        BrowserProfileAction::Filters { name, add, remove } => {
            let mut lists = browser_profiles(state)?
                .into_iter()
                .find(|profile| profile.name == name)
                .map(|profile| profile.filter_lists)
                .ok_or_else(|| eyre!("{NO_SUCH_PROFILE} {name}"))?;
            if !add.is_empty() || !remove.is_empty() {
                lists.retain(|list| !remove.contains(list));
                lists.extend(add);
                lists = set_browser_profile_filter_lists(state, &name, lists)?.filter_lists;
            }
            if lists.is_empty() {
                writeln!(out, "{NO_FILTER_LISTS}")?;
            }
            for list in lists {
                writeln!(out, "{list}")?;
            }
        }
        BrowserProfileAction::Extensions { name, add, remove } => {
            let mut extensions = browser_profiles(state)?
                .into_iter()
                .find(|profile| profile.name == name)
                .map(|profile| profile.extensions)
                .ok_or_else(|| eyre!("{NO_SUCH_PROFILE} {name}"))?;
            if !add.is_empty() || !remove.is_empty() {
                let absolute = |paths: Vec<PathBuf>| -> Result<Vec<PathBuf>> {
                    paths
                        .iter()
                        .map(|path| {
                            path::absolute(path).with_context(|| format!("read {}", path.display()))
                        })
                        .collect()
                };
                let remove = absolute(remove)?;
                let mut directories: Vec<PathBuf> = extensions
                    .into_iter()
                    .map(|extension| extension.path)
                    .filter(|path| !remove.contains(path))
                    .collect();
                directories.extend(absolute(add)?);
                extensions = set_browser_profile_extensions(state, &name, directories)?.extensions;
            }
            if extensions.is_empty() {
                writeln!(out, "{NO_EXTENSIONS}")?;
            }
            for extension in extensions {
                let path = extension.path.display();
                match extension.error {
                    Some(error) => writeln!(out, "{path}: {error}")?,
                    None => writeln!(
                        out,
                        "{} {}{SEPARATOR}{path}",
                        extension.name.unwrap_or_default(),
                        extension.version.unwrap_or_default()
                    )?,
                }
            }
        }
        BrowserProfileAction::Cookies {
            action:
                BrowserCookiesAction::Import {
                    name,
                    project,
                    from,
                    domains,
                    yes,
                },
        } => {
            let directory;
            let profile = match &name {
                Some(name) => CookieProfile::Named(name),
                None => {
                    directory = project_directory(project)?;
                    CookieProfile::Project(&directory)
                }
            };
            let from = path::absolute(&from).with_context(|| format!("read {}", from.display()))?;
            let mut request = CookieImport {
                from,
                domains,
                declined: Vec::new(),
            };
            let preview = preview_browser_cookies(state, profile, &request)?;
            write_report(out, &preview, false)?;
            request.domains = confirmed(&preview, |domain| {
                confirm(
                    yes,
                    &format!("Import {} cookies for {}?", domain.cookies, domain.domain),
                )
            })?;
            request.declined = preview
                .domains
                .iter()
                .map(|domain| &domain.domain)
                .filter(|domain| !request.domains.contains(domain))
                .cloned()
                .collect();
            if request.domains.is_empty() {
                writeln!(out, "{NOTHING_TO_IMPORT}")?;
                return Ok(());
            }
            let imported = import_browser_cookies(state, profile, &request)?;
            write_report(out, &imported, true)?;
        }
    }
    Ok(())
}

/// The canonical form of `project`, else of the working directory.
fn project_directory(project: Option<PathBuf>) -> Result<PathBuf> {
    let directory = match project {
        Some(directory) => directory,
        None => env::current_dir().context("read the working directory")?,
    };
    directory
        .canonicalize()
        .with_context(|| format!("read {}", directory.display()))
}

/// The domains of `preview` that have cookies to import and that `ask` says yes to, in order.
fn confirmed(
    preview: &CookieReport,
    mut ask: impl FnMut(&DomainCookies) -> Result<bool>,
) -> Result<Vec<String>> {
    let mut chosen = Vec::new();
    for domain in preview.domains.iter().filter(|domain| domain.cookies > 0) {
        if ask(domain)? {
            chosen.push(domain.domain.clone());
        }
    }
    Ok(chosen)
}

/// One line per domain of `report`, its counts and never a value, then its notes.
fn write_report(out: &mut impl Write, report: &CookieReport, imported: bool) -> Result<()> {
    for domain in &report.domains {
        writeln!(out, "{}", describe(domain, imported))?;
    }
    for note in &report.notes {
        writeln!(out, "{note}")?;
    }
    Ok(())
}

fn describe(domain: &DomainCookies, imported: bool) -> String {
    let verb = if imported { "imported" } else { "to import" };
    let skipped: Vec<String> = [
        (domain.expired, "expired"),
        (domain.undecryptable, "undecryptable"),
        (domain.unsupported, "unsupported"),
        (domain.refused, "refused by the browser"),
    ]
    .into_iter()
    .filter(|(count, _)| *count > 0)
    .map(|(count, why)| format!("{count} {why}"))
    .collect();
    let mut line = format!("{}: {} cookies {verb}", domain.domain, domain.cookies);
    if !skipped.is_empty() {
        line.push_str(&format!(" (skipped {})", skipped.join(SEPARATOR)));
    }
    line
}

#[cfg(test)]
mod tests {
    use caudra_browser::wire::{
        CookieFormat, CookieReport, DomainCookies, RunningBrowser, RunningProject,
    };
    use test_case::test_case;

    use super::{confirmed, describe, describe_running};

    const ASKED: &str = "example.com";
    const EMPTY: &str = "example.net";
    const DECLINED: &str = "example.org";

    fn preview() -> CookieReport {
        let domain = |domain: &str, cookies| DomainCookies {
            domain: domain.to_owned(),
            cookies,
            ..DomainCookies::default()
        };
        CookieReport {
            format: CookieFormat::Netscape,
            domains: vec![domain(ASKED, 3), domain(EMPTY, 0), domain(DECLINED, 2)],
            notes: Vec::new(),
        }
    }

    #[test]
    fn yes_imports_every_domain_with_cookies() {
        let mut asked = Vec::new();

        let chosen = confirmed(&preview(), |domain| {
            asked.push(domain.domain.clone());
            Ok(true)
        })
        .unwrap();

        assert_eq!(chosen, [ASKED, DECLINED]);
        assert_eq!(asked, [ASKED, DECLINED]);
    }

    #[test]
    fn each_domain_is_asked_about_and_a_no_leaves_it_out() {
        let chosen = confirmed(&preview(), |domain| Ok(domain.domain != DECLINED)).unwrap();

        assert_eq!(chosen, [ASKED]);
    }

    #[test_case(false, DomainCookies { domain: ASKED.to_owned(), cookies: 3, ..DomainCookies::default() }, "example.com: 3 cookies to import" ; "a_preview")]
    #[test_case(true, DomainCookies { domain: ASKED.to_owned(), cookies: 1, expired: 2, undecryptable: 1, refused: 1, ..DomainCookies::default() }, "example.com: 1 cookies imported (skipped 2 expired, 1 undecryptable, 1 refused by the browser)" ; "an_import_with_skips")]
    fn a_domain_reads_as_its_counts(imported: bool, domain: DomainCookies, expected: &str) {
        assert_eq!(describe(&domain, imported), expected);
    }

    #[test_case(Some("shop"), 2, Some(3 * 1024 * 1024), "work, shop (2 tabs), 3.0 MiB, pid 42" ; "a_listed_project")]
    #[test_case(None, 1, None, "work, p1 (1 tab), pid 42" ; "a_removed_project_and_unknown_memory")]
    fn a_running_browser_reads_as_one_line(
        name: Option<&str>,
        tabs: usize,
        memory_bytes: Option<u64>,
        expected: &str,
    ) {
        let browser = RunningBrowser {
            profile: "work".to_owned(),
            projects: vec![RunningProject {
                id: "p1".to_owned(),
                name: name.map(str::to_owned),
                tabs,
            }],
            pid: Some(42),
            memory_bytes,
        };

        assert_eq!(describe_running(&browser), expected);
    }
}
