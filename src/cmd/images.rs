use std::fmt::Write;

use color_eyre::Result;
use color_eyre::eyre::{Context, bail, eyre};

use caudra_config::images::ImageCredential;
use caudra_config::providers::ProvidersConfig;
use caudra_providers::images::ImageBackend;
use caudra_storage::StateDir;
use caudra_storage::auth::{delete_image_credentials, save_image_credentials};

use super::provider_accounts::read_key;
use super::subcmd::prompt_line;

const MENU_HEADING: &str = "Image backends:";
const STATUS_HEADING: &str = "\x1b[1mImage backends:\x1b[0m";
const BADGE_READY: &str = "\x1b[32m✓\x1b[0m";
const BADGE_SIGNED_OUT: &str = "\x1b[2m·\x1b[0m";
const READY: &str = "ready";
const SIGNED_OUT: &str = "no credential";
const NO_KEY: &str = "no key entered, so nothing was saved";
const INVALID_SELECTION: &str = "invalid selection";
const PICK_HINT: &str = "Pick its model on the Images page of /model.";

pub(super) fn login(name: Option<&str>, storage: &StateDir) -> Result<()> {
    let providers = ProvidersConfig::load();
    let backend = match name {
        Some(name) => ImageBackend::find(&name.trim().to_ascii_lowercase(), &providers)?,
        None => pick(ImageBackend::all(&providers), storage)?,
    };
    if let ImageBackend::Preset(preset) = &backend
        && matches!(preset.credential, ImageCredential::Subscription { .. })
    {
        bail!(
            "{} uses your chat sign-in, not a key; {}",
            backend.display_name(),
            backend.login_hint()
        );
    }
    let key = read_key(&format!("{} API key: ", backend.display_name()))?;
    if key.is_empty() {
        bail!(NO_KEY);
    }
    save_image_credentials(storage, backend.name(), &key)
        .with_context(|| format!("save the key for image backend '{}'", backend.name()))?;
    println!(
        "  {BADGE_READY} Saved the {} key. {PICK_HINT}",
        backend.display_name()
    );
    Ok(())
}

pub(super) fn logout(name: &str, storage: &StateDir) -> Result<()> {
    let name = name.trim().to_ascii_lowercase();
    if delete_image_credentials(storage, &name)
        .with_context(|| format!("remove the key for image backend '{name}'"))?
    {
        println!("Removed the saved key for image backend '{name}'.");
    } else {
        println!("No key was saved for image backend '{name}'.");
    }
    Ok(())
}

/// The `auth status` block: every backend and whether it has a credential.
pub(super) fn render_status(storage: &StateDir, providers: &ProvidersConfig) -> String {
    let backends = ImageBackend::all(providers);
    let width = name_width(&backends);
    let mut output = format!("  {STATUS_HEADING}\n");
    for backend in &backends {
        let ready = backend.ready(storage);
        let badge = if ready { BADGE_READY } else { BADGE_SIGNED_OUT };
        let _ = writeln!(output, "  {badge} {}", describe(backend, ready, width));
    }
    output.push('\n');
    output
}

fn name_width(backends: &[ImageBackend]) -> usize {
    backends
        .iter()
        .map(|backend| backend.name().len())
        .max()
        .unwrap_or_default()
}

fn describe(backend: &ImageBackend, ready: bool, width: usize) -> String {
    let state = if ready { READY } else { SIGNED_OUT };
    format!(
        "{:width$}  {} ({state})",
        backend.name(),
        backend.display_name()
    )
}

fn pick(backends: Vec<ImageBackend>, storage: &StateDir) -> Result<ImageBackend> {
    let width = name_width(&backends);
    println!("{MENU_HEADING}");
    for (number, backend) in (1..).zip(&backends) {
        println!(
            "  {number}. {}",
            describe(backend, backend.ready(storage), width)
        );
    }
    let answer = prompt_line(&format!("Select [1-{}]: ", backends.len()))?;
    menu_index(&answer, backends.len())
        .and_then(|index| backends.into_iter().nth(index))
        .ok_or_else(|| eyre!(INVALID_SELECTION))
}

pub(super) fn menu_index(answer: &str, rows: usize) -> Option<usize> {
    answer
        .trim()
        .parse::<usize>()
        .ok()
        .filter(|number| (1..=rows).contains(number))
        .map(|number| number - 1)
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    const ROWS: usize = 3;

    #[test_case("1", Some(0); "first")]
    #[test_case(" 3 ", Some(2); "last_trimmed")]
    #[test_case("0", None; "zero")]
    #[test_case("4", None; "past_the_end")]
    #[test_case("fal", None; "name")]
    fn menu_numbers_count_from_one(answer: &str, expected: Option<usize>) {
        assert_eq!(menu_index(answer, ROWS), expected);
    }
}
