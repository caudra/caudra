//! How a script, stylesheet or source URL reads as a file, whether it is a library's, and which
//! hosts serve an app under development.

use std::net::{Ipv4Addr, Ipv6Addr};
use std::str;

use url::{Host, Url};

const WEBPACK: &str = "webpack://";
const WEBPACK_INTERNAL: &str = "webpack-internal:///";
const FILE: &str = "file://";
/// Vite serves files outside its root under this prefix, followed by their absolute path.
const VITE_FS: &str = "/@fs";
const CURRENT_DIRECTORY: &str = "./";
/// Paths of code the app did not write: dependencies, bundler runtimes and dev servers.
const LIBRARY_MARKERS: &[&str] = &[
    "node_modules/",
    ".vite/deps/",
    "@vite/",
    "@react-refresh",
    "(webpack)",
    "react-dom",
    "jsx-dev-runtime",
    "jsx-runtime",
    "react_jsx",
];
const LIBRARY_PREFIXES: &[&str] = &["webpack/"];
/// Name suffixes reachable only on this machine, the local network, or a Tailscale tailnet.
const DEV_DOMAINS: &[&str] = &[".localhost", ".local", ".ts.net"];
const SHARED_FIRST_OCTET: u8 = 100;
const SHARED_SECOND_MASK: u8 = 0xC0;
const SHARED_SECOND_PREFIX: u8 = 64;

/// The file `raw` names, as its author knows it: without bundler schemes, the dev server's
/// origin, `./`, a Next.js layer, a query or a fragment.
pub(crate) fn display(raw: &str) -> String {
    if let Ok(url) = Url::parse(raw)
        && matches!(url.scheme(), "http" | "https")
    {
        let path = String::from_utf8_lossy(&percent_decode(url.path())).into_owned();
        let shown = match path.strip_prefix(VITE_FS) {
            Some(absolute) => absolute.to_owned(),
            None => tidy(path.trim_start_matches('/')),
        };
        return match shown.is_empty() {
            true => raw.to_owned(),
            false => shown,
        };
    }
    let mut path = raw.split(['?', '#']).next().unwrap_or_default();
    if let Some(rest) = path.strip_prefix(WEBPACK_INTERNAL) {
        path = rest;
    } else if let Some(rest) = path.strip_prefix(WEBPACK) {
        path = rest.split_once('/').map_or(rest, |(_, after)| after);
    } else if let Some(rest) = path.strip_prefix(FILE) {
        path = rest;
    }
    tidy(path)
}

fn tidy(mut path: &str) -> String {
    if path.starts_with('(')
        && let Some((_, rest)) = path.split_once(")/")
    {
        path = rest;
    }
    while let Some(rest) = path.strip_prefix(CURRENT_DIRECTORY) {
        path = rest;
    }
    path.to_owned()
}

/// Whether `path`, as [`display`] shows it, is a dependency's or a bundler's rather than the app's.
pub(crate) fn is_library(path: &str) -> bool {
    path.is_empty()
        || LIBRARY_MARKERS.iter().any(|marker| path.contains(marker))
        || LIBRARY_PREFIXES
            .iter()
            .any(|prefix| path.starts_with(prefix))
}

/// Whether `url` is likely an app under development: a file, loopback, a one-word host name, a
/// `.localhost`, `.local` or Tailscale `.ts.net` name, or a private, link-local or shared address.
pub(crate) fn dev_host(url: &Url) -> bool {
    match url.scheme() {
        "file" => return true,
        "http" | "https" => {}
        _ => return false,
    }
    match url.host() {
        Some(Host::Domain(name)) => {
            let name = name.trim_end_matches('.').to_ascii_lowercase();
            !name.contains('.') || DEV_DOMAINS.iter().any(|suffix| name.ends_with(suffix))
        }
        Some(Host::Ipv4(address)) => private_v4(address),
        Some(Host::Ipv6(address)) => private_v6(address),
        None => false,
    }
}

fn private_v4(address: Ipv4Addr) -> bool {
    let [first, second, ..] = address.octets();
    address.is_loopback()
        || address.is_private()
        || address.is_link_local()
        || (first == SHARED_FIRST_OCTET && second & SHARED_SECOND_MASK == SHARED_SECOND_PREFIX)
}

fn private_v6(address: Ipv6Addr) -> bool {
    address.is_loopback()
        || address.is_unique_local()
        || address.is_unicast_link_local()
        || address.to_ipv4_mapped().is_some_and(private_v4)
}

/// Whether `text` starts with a URL scheme followed by `://`.
pub(crate) fn has_scheme(text: &str) -> bool {
    text.split_once("://").is_some_and(|(scheme, _)| {
        !scheme.is_empty()
            && scheme
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"+-.".contains(&byte))
    })
}

/// `text` with each `%XX` escape decoded. A `%` without two hex digits stays as it is.
pub(crate) fn percent_decode(text: &str) -> Vec<u8> {
    let bytes = text.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        let escaped = (bytes[at] == b'%')
            .then(|| bytes.get(at + 1..at + 3))
            .flatten()
            .filter(|hex| hex.iter().all(u8::is_ascii_hexdigit))
            .and_then(|hex| u8::from_str_radix(str::from_utf8(hex).ok()?, 16).ok());
        match escaped {
            Some(byte) => {
                decoded.push(byte);
                at += 3;
            }
            None => {
                decoded.push(bytes[at]);
                at += 1;
            }
        }
    }
    decoded
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    #[test_case("http://localhost:5173/src/App.tsx?t=123", "src/App.tsx" ; "dev_server_url")]
    #[test_case("http://localhost:3000/", "http://localhost:3000/" ; "site_root")]
    #[test_case("http://localhost:5173/@fs/home/me/lib/x.ts", "/home/me/lib/x.ts" ; "vite_fs")]
    #[test_case("https://h/src/My%20File.ts", "src/My File.ts" ; "percent_escapes")]
    #[test_case("webpack://app/./src/App.js", "src/App.js" ; "webpack_namespace")]
    #[test_case("webpack:///./src/App.js", "src/App.js" ; "webpack_without_namespace")]
    #[test_case("webpack-internal:///./src/App.js", "src/App.js" ; "webpack_internal")]
    #[test_case("webpack-internal:///(app-pages-browser)/./src/page.tsx", "src/page.tsx" ; "next_layer")]
    #[test_case("file:///home/me/src/a.ts", "/home/me/src/a.ts" ; "file_url")]
    #[test_case("/home/me/src/a.ts", "/home/me/src/a.ts" ; "absolute_path")]
    #[test_case("./src/a.ts#frag", "src/a.ts" ; "relative_with_fragment")]
    fn a_path_displays_as_its_author_knows_it(raw: &str, expected: &str) {
        assert_eq!(display(raw), expected);
    }

    #[test_case("node_modules/react/index.js", true ; "dependency")]
    #[test_case(".vite/deps/chunk-ABC.js", true ; "vite_deps")]
    #[test_case("@vite/client", true ; "vite_client")]
    #[test_case("webpack/bootstrap", true ; "webpack_runtime")]
    #[test_case("", true ; "nothing")]
    #[test_case("src/App.tsx", false ; "app_file")]
    fn libraries_are_told_apart(path: &str, expected: bool) {
        assert_eq!(is_library(path), expected);
    }

    #[test_case("http://localhost:3000/", true ; "localhost")]
    #[test_case("http://app.localhost/", true ; "localhost_subdomain")]
    #[test_case("http://printer.local/", true ; "mdns")]
    #[test_case("https://box.tailnet-name.ts.net/", true ; "tailscale_magic_dns")]
    #[test_case("http://box:5173/", true ; "one_word_host")]
    #[test_case("https://ts.net.example.com/", false ; "tailscale_suffix_elsewhere")]
    #[test_case("http://127.0.0.1:8080/", true ; "loopback_v4")]
    #[test_case("http://[::1]/", true ; "loopback_v6")]
    #[test_case("http://192.168.1.4/", true ; "private_v4")]
    #[test_case("http://100.101.2.3/", true ; "shared_v4")]
    #[test_case("http://[fd7a:115c:a1e0::1]/", true ; "unique_local_v6")]
    #[test_case("http://[::ffff:10.0.0.1]/", true ; "mapped_private_v4")]
    #[test_case("file:///home/me/index.html", true ; "file")]
    #[test_case("https://example.com/", false ; "public_domain")]
    #[test_case("http://8.8.8.8/", false ; "public_v4")]
    #[test_case("http://100.128.0.1/", false ; "past_shared_v4")]
    #[test_case("about:blank", false ; "blank")]
    fn dev_hosts_are_local(url: &str, expected: bool) {
        assert_eq!(dev_host(&Url::parse(url).unwrap()), expected);
    }

    #[test_case("a%20b", b"a b" ; "escape")]
    #[test_case("100%", b"100%" ; "trailing_percent")]
    #[test_case("%zz", b"%zz" ; "not_hex")]
    #[test_case("%+5", b"%+5" ; "signed")]
    fn percent_escapes_decode(text: &str, expected: &[u8]) {
        assert_eq!(percent_decode(text), expected);
    }
}
