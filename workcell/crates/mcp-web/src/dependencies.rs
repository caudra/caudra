mod clock;
mod http;
mod icons;

use std::sync::Arc;

use workcell_net::{
    HttpClient, OperatorConfiguredPolicy, ProxyConfiguration, SharedAllowlist, UrlPolicy,
};
use workcell_source_icons::SourceIconResolver;

use crate::pdf::{NativePdfExtractor, PdfExtractor};
use crate::user_agent::SharedWebToolUserAgent;

pub use clock::{Clock, SystemClock};
pub use http::{
    ProductionWebHttpTransport, WebHttpError, WebHttpRequest, WebHttpRequestKind, WebHttpResponse,
    WebHttpTransport,
};
pub use icons::{IconProvider, IconRequest, ProductionIconProvider};

/// Immutable dependency bundle used by `WebToolGroup::with_dependencies`.
#[derive(Clone)]
pub struct WebToolDependencies {
    pub(crate) http: Arc<dyn WebHttpTransport>,
    pub(crate) icons: Arc<dyn IconProvider>,
    pub(crate) clock: Arc<dyn Clock>,
    pub(crate) pdf: Arc<dyn PdfExtractor>,
    pub(crate) webfetch_policy: UrlPolicy,
    pub(crate) private_allowlist: SharedAllowlist,
    pub(crate) user_agent: SharedWebToolUserAgent,
    pub(crate) source_icons_enabled: bool,
}

impl Default for WebToolDependencies {
    fn default() -> Self {
        Self::production()
    }
}

impl WebToolDependencies {
    #[must_use]
    pub fn production() -> Self {
        Self::production_with_source_icons(false)
    }

    #[must_use]
    pub fn production_with_source_icons(source_icons_enabled: bool) -> Self {
        Self::production_with_proxy(source_icons_enabled, &ProxyConfiguration::direct())
    }

    /// Production dependencies whose every outbound path honors `proxy`.
    ///
    /// Source icons are included deliberately: they are ordinary egress, and
    /// leaving them direct would make icon lookups the one request an enforcing
    /// sandbox still drops.
    #[must_use]
    pub fn production_with_proxy(source_icons_enabled: bool, proxy: &ProxyConfiguration) -> Self {
        let icons =
            SourceIconResolver::new(HttpClient::public_internet().with_proxy(proxy.clone()));
        Self {
            http: Arc::new(ProductionWebHttpTransport::with_proxy(proxy.clone())),
            icons: Arc::new(ProductionIconProvider::new(icons)),
            clock: Arc::new(SystemClock),
            pdf: Arc::new(NativePdfExtractor),
            webfetch_policy: UrlPolicy::PublicInternet,
            private_allowlist: SharedAllowlist::default(),
            user_agent: SharedWebToolUserAgent::default(),
            source_icons_enabled,
        }
    }

    #[must_use]
    pub fn new(
        http: Arc<dyn WebHttpTransport>,
        icons: Arc<dyn IconProvider>,
        clock: Arc<dyn Clock>,
        pdf: Arc<dyn PdfExtractor>,
    ) -> Self {
        Self {
            http,
            icons,
            clock,
            pdf,
            webfetch_policy: UrlPolicy::PublicInternet,
            private_allowlist: SharedAllowlist::default(),
            user_agent: SharedWebToolUserAgent::default(),
            // Supplying an icon provider is an explicit opt-in for alternate hosts and tests.
            source_icons_enabled: true,
        }
    }

    /// Allow reserved fixture hostnames while retaining non-public IP rejection.
    /// This is intended for injected offline transports, not production I/O.
    #[must_use]
    pub fn with_fixture_hostnames(mut self) -> Self {
        self.webfetch_policy = UrlPolicy::OperatorConfigured(OperatorConfiguredPolicy {
            allow_non_public_ips: false,
            allow_special_use_names: true,
            allow_url_credentials: false,
        });
        self
    }

    /// Let `webfetch` reach the private targets `allowlist` holds when each
    /// fetch starts. The host replaces the list as its configuration changes.
    #[must_use]
    pub fn with_private_allowlist(mut self, allowlist: SharedAllowlist) -> Self {
        self.private_allowlist = allowlist;
        self
    }

    /// Let `webfetch` and `websearch` send the user agent `user_agent` holds
    /// when each call starts. The host replaces it as its configuration changes.
    #[must_use]
    pub fn with_user_agent(mut self, user_agent: SharedWebToolUserAgent) -> Self {
        self.user_agent = user_agent;
        self
    }

    /// Has `webfetch` read PDFs with `pdf`, such as a reader the host isolates.
    #[must_use]
    pub fn with_pdf_extractor(mut self, pdf: Arc<dyn PdfExtractor>) -> Self {
        self.pdf = pdf;
        self
    }

    #[must_use]
    pub fn with_source_icons_enabled(mut self, enabled: bool) -> Self {
        self.source_icons_enabled = enabled;
        self
    }
}
