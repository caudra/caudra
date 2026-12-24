use std::sync::{Arc, PoisonError, RwLock};

use tokio_util::sync::CancellationToken;
use workcell_net::HopCheck;

use crate::fetch::{self, WebfetchError};
use crate::renderer::PageRenderer;
use crate::search;
use crate::types::{
    WebExecution, WebfetchFormat, WebfetchInput, WebfetchOutput, WebfetchPdfMode, WebsearchInput,
    WebsearchOutput,
};
use crate::{
    WebToolDependencies, WebsearchBackend, WebsearchExecutionConfiguration, WebsearchMode,
};

pub struct PreparedWebsearch {
    pub permission_query: String,
    pub backend: Option<WebsearchBackend>,
    input: WebsearchInput,
    configuration: WebsearchExecutionConfiguration,
    configuration_revision: u64,
}

pub struct PreparedWebfetch {
    pub permission_url: String,
    pub format: WebfetchFormat,
    pub pdf_mode: WebfetchPdfMode,
    pub timeout_seconds: u64,
    input: fetch::NormalizedWebfetchInput,
}

impl PreparedWebfetch {
    /// Attaches a PDF requested with `pdfMode: attachment` only when it has at
    /// most `pages` pages, so the host can keep attachments inside the model's
    /// budget. A longer PDF, and every PDF when `pages` is 0, comes back as
    /// extracted text that says why. The model can neither see nor set this.
    #[must_use]
    pub const fn with_pdf_attachment_page_limit(mut self, pages: usize) -> Self {
        self.input.pdf_attachment_page_limit = Some(pages);
        self
    }

    /// Renders the page in `renderer` when its HTML holds little readable text, and returns
    /// what the rendered page says instead when that reads better. Markdown and text only:
    /// `html` returns what the server sent. The model can neither see nor set this.
    #[must_use]
    pub fn with_page_renderer(mut self, renderer: Arc<dyn PageRenderer>) -> Self {
        self.input.renderer = Some(renderer);
        self
    }

    /// Asks `check` before each request the fetch sends, redirects included, and refuses the
    /// fetch for the reason it gives. A page renderer sends requests of its own, which `check`
    /// never sees. The model can neither see nor set this.
    #[must_use]
    pub fn with_hop_check(mut self, check: HopCheck) -> Self {
        self.input.hop_check = Some(check);
        self
    }
}

pub const STALE_WEBSEARCH_CONFIGURATION_ERROR: &str =
    "Prepared websearch is stale because the search configuration revision changed";
pub const BACKEND_OUTSIDE_ALL_MODE_ERROR: &str =
    "Invalid arguments: backend is accepted only when several websearch backends are active";

/// Cloneable composition unit. Clones share immutable configuration and
/// dependency handles but no mutable invocation state.
#[derive(Clone)]
pub struct WebToolGroup {
    configuration: Arc<RwLock<WebsearchConfigurationSnapshot>>,
    dependencies: WebToolDependencies,
}

/// The websearch configuration in force and how many times it was replaced.
#[derive(Clone, Debug)]
pub struct WebsearchConfigurationSnapshot {
    pub configuration: WebsearchExecutionConfiguration,
    pub revision: u64,
}

impl WebToolGroup {
    /// Construct with fully injected dependencies.
    #[must_use]
    pub fn with_dependencies(
        configuration: WebsearchExecutionConfiguration,
        dependencies: WebToolDependencies,
    ) -> Self {
        Self {
            configuration: Arc::new(RwLock::new(WebsearchConfigurationSnapshot {
                configuration,
                revision: 0,
            })),
            dependencies,
        }
    }

    #[must_use]
    pub fn snapshot(&self) -> WebsearchConfigurationSnapshot {
        self.configuration
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Replaces the configuration every clone shares and returns the new revision. A search
    /// prepared under the previous revision fails instead of running.
    pub fn replace_configuration(&self, configuration: WebsearchExecutionConfiguration) -> u64 {
        let mut state = self
            .configuration
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        state.configuration = configuration;
        state.revision = state.revision.saturating_add(1);
        state.revision
    }

    /// Validate and normalize a search request without performing network I/O.
    pub fn prepare_websearch(&self, input: WebsearchInput) -> Result<PreparedWebsearch, String> {
        let snapshot = self.snapshot();
        let mut input = validate_websearch(input, &snapshot.configuration)?;
        input.query = input.query.trim().to_owned();
        Ok(PreparedWebsearch {
            permission_query: input.query.clone(),
            backend: input.backend.or_else(|| snapshot.configuration.backend()),
            input,
            configuration: snapshot.configuration,
            configuration_revision: snapshot.revision,
        })
    }

    pub async fn execute_websearch(
        &self,
        prepared: PreparedWebsearch,
        cancellation: CancellationToken,
    ) -> Result<WebExecution<WebsearchOutput>, String> {
        if self.snapshot().revision != prepared.configuration_revision {
            return Err(STALE_WEBSEARCH_CONFIGURATION_ERROR.to_owned());
        }
        let output = search::execute(
            prepared.input,
            &prepared.configuration,
            &self.dependencies,
            cancellation,
        )
        .await?;
        Ok(WebExecution {
            model_text: output.formatted_results.clone(),
            output,
        })
    }

    pub async fn websearch(
        &self,
        input: WebsearchInput,
        cancellation: CancellationToken,
    ) -> Result<WebExecution<WebsearchOutput>, String> {
        self.execute_websearch(self.prepare_websearch(input)?, cancellation)
            .await
    }

    /// Validate and normalize a fetch request without performing network I/O.
    pub fn prepare_webfetch(
        &self,
        input: WebfetchInput,
    ) -> Result<PreparedWebfetch, WebfetchError> {
        let input = validate_webfetch(input).map_err(WebfetchError::InvalidInput)?;
        let input = fetch::normalize_input(
            input,
            self.dependencies.webfetch_policy,
            &self.dependencies.private_allowlist.current(),
            self.dependencies.user_agent.current(),
        )?;
        Ok(PreparedWebfetch {
            permission_url: input.url.to_string(),
            format: input.format,
            pdf_mode: input.pdf_mode,
            timeout_seconds: input.timeout_seconds,
            input,
        })
    }

    pub async fn execute_webfetch(
        &self,
        prepared: PreparedWebfetch,
        cancellation: CancellationToken,
    ) -> Result<WebExecution<WebfetchOutput>, WebfetchError> {
        let execution = fetch::execute(prepared.input, &self.dependencies, cancellation).await?;
        Ok(WebExecution {
            output: execution.output,
            model_text: execution.model_text,
        })
    }

    pub async fn webfetch(
        &self,
        input: WebfetchInput,
        cancellation: CancellationToken,
    ) -> Result<WebExecution<WebfetchOutput>, WebfetchError> {
        self.execute_webfetch(self.prepare_webfetch(input)?, cancellation)
            .await
    }
}

fn validate_websearch(
    input: WebsearchInput,
    configuration: &WebsearchExecutionConfiguration,
) -> Result<WebsearchInput, String> {
    if input.query.trim().is_empty() {
        return Err("Invalid arguments: query must not be empty".to_owned());
    }
    if input
        .country
        .as_deref()
        .is_some_and(|value| value.trim().is_empty())
    {
        return Err("Invalid arguments: country must not be empty".to_owned());
    }
    if input
        .categories
        .as_deref()
        .is_some_and(|value| value.trim().is_empty())
    {
        return Err("Invalid arguments: categories must not be empty".to_owned());
    }
    if input
        .language
        .as_deref()
        .is_some_and(|value| value.trim().is_empty())
    {
        return Err("Invalid arguments: language must not be empty".to_owned());
    }
    if input.pageno == Some(0) {
        return Err("Invalid arguments: pageno must be a positive integer".to_owned());
    }
    if input.limit == Some(0) {
        return Err("Invalid arguments: limit must be a positive integer".to_owned());
    }
    if input.timeout_sec == Some(0) {
        return Err("Invalid arguments: timeoutSec must be a positive integer".to_owned());
    }
    if input.timeout_sec.is_some_and(|value| value > 60) {
        return Err("Invalid arguments: timeoutSec must not exceed 60".to_owned());
    }
    if input.safesearch.is_some_and(|value| value > 2) {
        return Err("Invalid arguments: safesearch must be 0, 1, or 2".to_owned());
    }
    let provider = match input.backend {
        None => configuration.provider(),
        Some(_) if configuration.mode() != WebsearchMode::All => {
            return Err(BACKEND_OUTSIDE_ALL_MODE_ERROR.to_owned());
        }
        Some(backend) => {
            let Some(provider) = configuration
                .providers()
                .iter()
                .find(|provider| provider.backend() == backend)
            else {
                let ready = configuration
                    .ready_backends()
                    .iter()
                    .map(|backend| backend.as_str())
                    .collect::<Vec<_>>()
                    .join(", ");
                return Err(format!(
                    "Invalid arguments: backend {} is not active; choose one of: {ready}",
                    backend.as_str()
                ));
            };
            Some(provider.as_ref())
        }
    };
    if let Some(provider) = provider {
        provider.validate_input(&input)?;
    } else if input.country.is_some()
        || input.categories.is_some()
        || input.language.is_some()
        || input.pageno.is_some()
        || input.time_range.is_some()
        || input.safesearch.is_some()
        || input.limit.is_some()
        || input.timeout_sec.is_some()
    {
        return Err(
            "Invalid arguments: only query is accepted while websearch is unavailable".to_owned(),
        );
    }
    Ok(input)
}

fn validate_webfetch(input: WebfetchInput) -> Result<WebfetchInput, String> {
    if input.url.is_empty() {
        return Err("Invalid arguments: url must not be empty".to_owned());
    }
    if input.timeout == Some(0) {
        return Err("Invalid arguments: timeout must be a positive integer".to_owned());
    }
    Ok(input)
}
