use color_eyre::Result;
use color_eyre::eyre::{Context, bail, eyre};

use caudra_agent::embeddings::{
    embedding_api_key, remove_embedding_endpoint, resolve_embedding_endpoint,
    save_embedding_endpoint, test_embedding_endpoint, use_embedding_endpoint,
};
use caudra_config::embeddings::{
    EMBEDDING_PRESETS, EmbeddingEndpoint, EmbeddingEndpointDef, EmbeddingPreset, EmbeddingProtocol,
};
use caudra_config::providers::{ProvidersConfig, ProvidersFile};
use caudra_storage::StateDir;
use caudra_storage::auth::{load_embedding_credentials, validate_name};
use caudra_storage::embeddings::ACTIVE_EMBEDDING_ENDPOINT;

use super::accounts::read_key;
use super::endpoints::{
    self, EndpointKey, INVALID_HOST, StatusLine, active_column, endpoint_choice, render_table,
};
use super::images::menu_index;
use super::subcmd::{
    AUTH_STATUS_EMPTY, AUTH_STATUS_ENV, AUTH_STATUS_KEY, PROVIDER_SLUG_WIDTH, confirmed,
    prompt_line,
};
use crate::cli::{Cli, EmbeddingAction};

const LOGIN_HINT: &str = "run: caudra auth login --embedding";
const CUSTOM_TARGET: &str = "custom";
const MENU_HEADING: &str = "Embedding models:";
const CUSTOM_LABEL: &str = "Custom embedding endpoint...";
const STATUS_HEADING: &str = "\x1b[1mEmbedding endpoints:\x1b[0m";
const NONE_ACTIVE: &str =
    "no embedding endpoint is active; name one, or run: caudra embeddings use NAME";
const INVALID_SELECTION: &str = "invalid selection";
const PLAIN_HTTP_WARNING: &str = "Plain HTTP sends the text to embed and the key unencrypted; use it only over a tunnel you trust.";
const LIST_HEADINGS: [&str; 6] = ["NAME", "MODEL", "DIMENSIONS", "HOST", "KEY", "ACTIVE"];
const MODEL_DEFAULT_WIDTH: &str = "model's own";

/// A login menu row: a preset as configured when it is, or another
/// configured endpoint.
struct Entry {
    name: String,
    label: String,
    def: EmbeddingEndpointDef,
}

pub(super) fn run(action: EmbeddingAction, cli: &Cli) -> Result<()> {
    if cli.workcell.is_set() || cli.ephemeral {
        bail!("embedding commands require local persistent storage");
    }
    let storage = StateDir::resolve().context("resolve state directory")?;
    match action {
        EmbeddingAction::List => print!("{}", render_list(&storage, &ProvidersConfig::load())?),
        EmbeddingAction::Use { name } => {
            match use_embedding_endpoint(&storage, endpoint_choice(&name).as_deref())? {
                Some(endpoint) => println!(
                    "Active embedding endpoint: {} ({}).",
                    endpoint.name,
                    summary(&endpoint.model, endpoint.dimensions)
                ),
                None => println!("Embeddings off."),
            }
        }
        EmbeddingAction::Test { name } => test(&storage, name.as_deref())?,
    }
    Ok(())
}

fn test(storage: &StateDir, name: Option<&str>) -> Result<()> {
    let name = match name {
        Some(name) => name.trim().to_ascii_lowercase(),
        None => ACTIVE_EMBEDDING_ENDPOINT
            .read(storage)
            .ok_or_else(|| eyre!(NONE_ACTIVE))?,
    };
    let endpoint = resolve_embedding_endpoint(&ProvidersConfig::load(), &name)?
        .ok_or_else(|| eyre!("no embedding endpoint named '{name}'; {LOGIN_HINT}"))?;
    println!(
        "Testing embedding endpoint {} ({})...",
        endpoint.name, endpoint.model
    );
    let api_key = embedding_api_key(&endpoint, storage)?;
    let probe = smol::block_on(test_embedding_endpoint(
        endpoint,
        api_key.as_ref().map(|key| key.value.as_str()),
    ))
    .with_context(|| format!("embedding endpoint '{name}' failed its test"))?;
    println!(
        "OK: a {}-wide vector in {} ms.",
        probe.width,
        probe.latency.as_millis()
    );
    Ok(())
}

pub(super) fn login(target: Option<&str>, storage: &StateDir) -> Result<()> {
    let mut entries = entries(ProvidersFile::load()?.written());
    let custom = entries.len();
    let index = match target.map(|target| target.trim().to_ascii_lowercase()) {
        None => pick(&entries, storage)?,
        Some(target) if target == CUSTOM_TARGET => custom,
        Some(target) => entries
            .iter()
            .position(|entry| entry.name == target)
            .ok_or_else(|| {
                let presets: Vec<&str> = EMBEDDING_PRESETS.iter().map(|preset| preset.name).collect();
                eyre!(
                    "unknown embedding endpoint '{target}'; use a preset ({}), {CUSTOM_TARGET}, or a configured endpoint name",
                    presets.join(", ")
                )
            })?,
    };
    let (name, def) = if index == custom {
        prompt_custom()?
    } else {
        let Entry { name, mut def, .. } = entries.swap_remove(index);
        let model = prompt_line(&format!("  Model [{}]: ", def.model))?;
        if !model.is_empty() {
            def.model = model;
        }
        (name, def)
    };
    let api_key = prompt_key(storage, &name, &def)?;
    let saved = save_embedding_endpoint(storage, &name, def, Some(&api_key))
        .with_context(|| format!("save embedding endpoint '{name}'"))?;
    let endpoint = &saved.endpoint;
    println!();
    println!(
        "  \x1b[32m✓\x1b[0m Embedding endpoint: {} ({})",
        endpoint.name,
        summary(&endpoint.model, endpoint.dimensions)
    );
    println!("  Base URL: {}", endpoint.base_url);
    match key(storage, endpoint)? {
        EndpointKey::Saved(masked) => println!("  Key: saved ({masked})"),
        EndpointKey::Env(variable) => println!("  Key: via {variable}"),
        EndpointKey::Missing => println!("  Key: none"),
    }
    if endpoint.allow_http {
        println!("  \x1b[33m!\x1b[0m {PLAIN_HTTP_WARNING}");
    }
    if !saved.active {
        println!(
            "  Not active; switch with: caudra embeddings use {}",
            endpoint.name
        );
    }
    println!("  Check it with: caudra embeddings test {}", endpoint.name);
    Ok(())
}

pub(super) fn logout(name: &str, storage: &StateDir) -> Result<()> {
    let name = name.trim().to_ascii_lowercase();
    let removed = remove_embedding_endpoint(storage, &name)
        .with_context(|| format!("remove embedding endpoint '{name}'"))?;
    if !removed.removed {
        println!("Embedding endpoint '{name}' was not configured.");
        return Ok(());
    }
    println!("Removed embedding endpoint '{name}'.");
    if removed.deactivated {
        println!("It was the active endpoint; embeddings are off.");
    }
    Ok(())
}

/// The `auth status` block.
pub(super) fn render_status(storage: &StateDir, providers: &ProvidersConfig) -> Result<String> {
    let active = ACTIVE_EMBEDDING_ENDPOINT.read(storage);
    let rows = providers
        .embeddings
        .iter()
        .map(|(name, def)| {
            Ok((
                name,
                summary(&def.model, def.dimensions),
                stored_key(storage, name, def.api_key_env.as_deref())?,
            ))
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(endpoints::render_status(
        STATUS_HEADING,
        LOGIN_HINT,
        rows.iter().map(|(name, summary, key)| StatusLine {
            name,
            summary: summary.clone(),
            key,
            active: active.as_deref() == Some(name.as_str()),
        }),
    ))
}

fn render_list(storage: &StateDir, providers: &ProvidersConfig) -> Result<String> {
    if providers.embeddings.is_empty() {
        return Ok(format!("No embedding endpoints configured; {LOGIN_HINT}\n"));
    }
    let active = ACTIVE_EMBEDDING_ENDPOINT.read(storage);
    let rows = providers
        .embeddings
        .iter()
        .map(|(name, def)| {
            Ok([
                name.clone(),
                def.model.clone(),
                def.dimensions
                    .map_or_else(|| MODEL_DEFAULT_WIDTH.to_owned(), |width| width.to_string()),
                def.resolve(name).map_or_else(
                    |_| INVALID_HOST.to_owned(),
                    |endpoint| endpoint.base_url.authority().to_owned(),
                ),
                stored_key(storage, name, def.api_key_env.as_deref())?.column(),
                active_column(active.as_deref() == Some(name.as_str())),
            ])
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(render_table(LIST_HEADINGS, &rows))
}

fn summary(model: &str, dimensions: Option<u32>) -> String {
    match dimensions {
        Some(width) => format!("{model} · {width} dimensions"),
        None => model.to_owned(),
    }
}

fn key(storage: &StateDir, endpoint: &EmbeddingEndpoint) -> Result<EndpointKey> {
    stored_key(storage, &endpoint.name, endpoint.api_key_env.as_deref())
}

fn stored_key(storage: &StateDir, name: &str, api_key_env: Option<&str>) -> Result<EndpointKey> {
    let stored = load_embedding_credentials(storage, name)
        .with_context(|| format!("load the key for embedding endpoint '{name}'"))?;
    Ok(EndpointKey::of(stored, api_key_env))
}

fn entries(providers: &ProvidersConfig) -> Vec<Entry> {
    let presets = EMBEDDING_PRESETS.iter().map(|preset| Entry {
        name: preset.name.into(),
        label: preset.display_name.into(),
        def: providers
            .embeddings
            .get(preset.name)
            .cloned()
            .unwrap_or_else(|| preset.def()),
    });
    let configured = providers
        .embeddings
        .iter()
        .filter(|(name, _)| EmbeddingPreset::find(name).is_none())
        .map(|(name, def)| Entry {
            name: name.clone(),
            label: summary(&def.model, def.dimensions),
            def: def.clone(),
        });
    presets.chain(configured).collect()
}

/// The menu index, where one past the entries is the custom endpoint.
fn pick(entries: &[Entry], storage: &StateDir) -> Result<usize> {
    let active = ACTIVE_EMBEDDING_ENDPOINT.read(storage);
    let last = entries.len() + 1;
    let number_width = last.to_string().len();
    let name_width = entries
        .iter()
        .map(|entry| entry.name.len())
        .max()
        .unwrap_or_default()
        .max(PROVIDER_SLUG_WIDTH);
    println!();
    println!("  {MENU_HEADING}");
    println!();
    for (number, entry) in (1..).zip(entries) {
        let badge = match stored_key(storage, &entry.name, entry.def.api_key_env.as_deref())? {
            EndpointKey::Saved(_) => AUTH_STATUS_KEY,
            EndpointKey::Env(_) => AUTH_STATUS_ENV,
            EndpointKey::Missing => AUTH_STATUS_EMPTY,
        };
        let marker = if active.as_deref() == Some(entry.name.as_str()) {
            endpoints::ACTIVE_MARKER
        } else {
            ""
        };
        let Entry { name, label, .. } = entry;
        println!("  {badge} {number:>number_width$}. {name:<name_width$} {label}{marker}");
    }
    println!("  {AUTH_STATUS_EMPTY} {last:>number_width$}. {CUSTOM_LABEL}");
    println!();
    menu_index(&prompt_line(&format!("  Select [1-{last}]: "))?, last)
        .ok_or_else(|| eyre!(INVALID_SELECTION))
}

fn prompt_key(storage: &StateDir, name: &str, def: &EmbeddingEndpointDef) -> Result<String> {
    if let Some(key_url) = EmbeddingPreset::find(name).and_then(|preset| preset.key_url) {
        println!("  Get a key at {key_url}");
    }
    let stored = load_embedding_credentials(storage, name)
        .with_context(|| format!("load the key for embedding endpoint '{name}'"))?
        .is_some();
    let hint = match (&def.api_key_env, stored) {
        (_, true) => "Enter keeps the saved key".to_owned(),
        (Some(variable), false) => format!("Enter falls back to {variable}"),
        (None, false) => "Enter to skip".to_owned(),
    };
    read_key(&format!("  {name} API key ({hint}): "))
}

fn prompt_custom() -> Result<(String, EmbeddingEndpointDef)> {
    let name = loop {
        let name = prompt_line("  Endpoint name: ")?.to_ascii_lowercase();
        match validate_name(&name) {
            Ok(()) => break name,
            Err(error) => println!("  {error}"),
        }
    };
    let protocol = EmbeddingProtocol::OpenAI;
    let example = &EMBEDDING_PRESETS[0];
    let mut def = EmbeddingEndpointDef {
        protocol,
        base_url: String::new(),
        model: String::new(),
        dimensions: None,
        api_key_env: None,
        allow_http: None,
    };
    def.model = loop {
        let model = prompt_line(&format!("  Model (e.g. {}): ", example.model))?;
        if !model.is_empty() {
            break model;
        }
    };
    println!(
        "  The base URL is the API base, not the full endpoint: Caudra appends {}.",
        protocol.endpoint_path()
    );
    loop {
        def.base_url = prompt_line(&format!("  Base URL (e.g. {}): ", example.base_url))?;
        def.allow_http = None;
        if def.needs_allow_http() {
            println!("  \x1b[33m!\x1b[0m {PLAIN_HTTP_WARNING}");
            if !confirmed(&prompt_line("  Send text over plain HTTP? [y/N]: ")?) {
                continue;
            }
            def.allow_http = Some(true);
        }
        match def.resolve(&name) {
            Ok(_) => break,
            Err(error) => println!("  {error}"),
        }
    }
    while def.takes_dimensions() {
        let dimensions = prompt_line(&format!(
            "  Dimensions (Enter for the {MODEL_DEFAULT_WIDTH}): "
        ))?;
        def.dimensions = match dimensions.parse() {
            Ok(width) => Some(width),
            Err(_) if dimensions.is_empty() => None,
            Err(_) => {
                println!("  enter a whole number");
                continue;
            }
        };
        match def.resolve(&name) {
            Ok(_) => break,
            Err(error) => println!("  {error}"),
        }
    }
    Ok((name, def))
}

#[cfg(test)]
mod tests {
    use caudra_storage::auth::save_embedding_credentials;
    use tempfile::TempDir;

    use super::*;

    const TUNNEL: &str = "tunnel";
    const TUNNEL_BASE_URL: &str = "http://100.64.0.2:8080/v1";
    const TUNNEL_MODEL: &str = "embedder-1";
    const WIDTH: u32 = 768;
    const STORED_KEY: &str = "stored-embedding-key";
    const UNSET_VARIABLE: &str = "TEST_CAUDRA_EMBEDDING_LIST_UNSET_KEY";
    const EXPECTED_LIST: &str = "\
NAME    MODEL                   DIMENSIONS   HOST             KEY    ACTIVE
openai  text-embedding-3-small  model's own  api.openai.com   none
tunnel  embedder-1              768          100.64.0.2:8080  saved  active
";

    fn providers() -> ProvidersConfig {
        let mut providers = ProvidersConfig::default();
        let mut openai = EMBEDDING_PRESETS[0].def();
        openai.api_key_env = Some(UNSET_VARIABLE.into());
        providers
            .embeddings
            .insert(EMBEDDING_PRESETS[0].name.into(), openai);
        providers.embeddings.insert(
            TUNNEL.into(),
            EmbeddingEndpointDef {
                protocol: EmbeddingProtocol::OpenAI,
                base_url: TUNNEL_BASE_URL.into(),
                model: TUNNEL_MODEL.into(),
                dimensions: Some(WIDTH),
                api_key_env: None,
                allow_http: Some(true),
            },
        );
        providers
    }

    fn state_dir() -> (TempDir, StateDir) {
        let tmp = TempDir::new().unwrap();
        let dir = StateDir::from_path(tmp.path().to_path_buf());
        (tmp, dir)
    }

    #[test]
    fn list_renders_every_endpoint_with_its_key_and_active_marker() {
        let (_tmp, dir) = state_dir();
        save_embedding_credentials(&dir, TUNNEL, STORED_KEY).unwrap();
        ACTIVE_EMBEDDING_ENDPOINT
            .persist(&dir, Some(TUNNEL))
            .unwrap();
        assert_eq!(render_list(&dir, &providers()).unwrap(), EXPECTED_LIST);
    }

    #[test]
    fn list_and_status_without_endpoints_point_at_login() {
        let (_tmp, dir) = state_dir();
        let providers = ProvidersConfig::default();
        assert!(render_list(&dir, &providers).unwrap().contains(LOGIN_HINT));
        assert!(
            render_status(&dir, &providers)
                .unwrap()
                .contains(LOGIN_HINT)
        );
    }

    #[test]
    fn status_marks_the_active_endpoint_and_its_width() {
        let (_tmp, dir) = state_dir();
        ACTIVE_EMBEDDING_ENDPOINT
            .persist(&dir, Some(TUNNEL))
            .unwrap();
        let rendered = render_status(&dir, &providers()).unwrap();
        let tunnel = rendered.lines().find(|line| line.contains(TUNNEL)).unwrap();
        assert!(tunnel.contains(&summary(TUNNEL_MODEL, Some(WIDTH))));
        assert!(tunnel.ends_with(endpoints::ACTIVE_MARKER));
    }

    #[test]
    fn the_menu_lists_presets_then_other_endpoints() {
        let names: Vec<String> = entries(&providers())
            .into_iter()
            .map(|entry| entry.name)
            .collect();
        let expected: Vec<String> = EMBEDDING_PRESETS
            .iter()
            .map(|preset| preset.name.to_owned())
            .chain([TUNNEL.to_owned()])
            .collect();
        assert_eq!(names, expected);
    }
}
