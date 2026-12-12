//! What the agent sees of a request's secrets: header values, query parameters, URL passwords,
//! form and JSON fields, and whole bodies of sign-in endpoints that look like credentials, each
//! replaced by how long it was. The raw values stay in the tab's log for a `reveal` the user
//! approves.

use serde_json::Value;
use url::{Url, form_urlencoded};

/// Header names that always carry credentials, lowercased.
const SECRET_HEADERS: &[&str] = &[
    "authorization",
    "proxy-authorization",
    "cookie",
    "set-cookie",
    "x-api-key",
    "x-csrf-token",
    "x-xsrf-token",
];
/// Header names whose values hold a URL, which can carry a secret parameter, lowercased.
const URL_HEADERS: &[&str] = &["location", "content-location", "referer", "refresh"];
/// Parts of a lowercased header name that mark it as a secret.
const SECRET_HEADER_PARTS: &[&str] = &[
    "token", "secret", "session", "key", "auth", "password", "cookie", "csrf", "xsrf",
];
/// Query parameter names that carry credentials, lowercased.
const SECRET_PARAMS: &[&str] = &[
    "access_token",
    "id_token",
    "refresh_token",
    "token",
    "code",
    "sig",
    "signature",
    "password",
    "passwd",
    "secret",
    "client_secret",
    "key",
    "api_key",
    "apikey",
    "session",
    "sessionid",
    "auth",
];
/// Parts of a lowercased query parameter name that mark it as a secret.
const SECRET_PARAM_PARTS: &[&str] = &["token", "secret", "password"];
/// Names that contain a secret's part but name none, lowercased.
const NOT_SECRET: &[&str] = &["token_type"];
/// Prefixes of signed URL parameters, such as S3's and Cloud Storage's, lowercased.
const SIGNED_PARAM_PREFIXES: &[&str] = &["x-amz-", "x-goog-"];
/// Form and JSON field names that carry credentials, lowercased.
const SECRET_FIELDS: &[&str] = &["pin", "auth", "session", "otp"];
/// Parts of a lowercased form or JSON field name that mark it as a secret.
const SECRET_FIELD_PARTS: &[&str] = &[
    "password",
    "passwd",
    "pwd",
    "secret",
    "token",
    "api_key",
    "apikey",
    "credential",
    "private_key",
    "cvv",
];
/// Parts of a lowercased URL path that mark a sign-in, token or session endpoint, whose bodies
/// are hidden whole.
const AUTH_PATH_PARTS: &[&str] = &[
    "login", "logon", "signin", "sign-in", "sign_in", "oauth", "token", "session", "auth",
    "password", "passwd",
];
const SCHEME_END: &str = "://";
const FORM_MIME: &str = "x-www-form-urlencoded";
const JSON_MIME: &str = "json";

/// `<redacted, N chars>`, which stands in for a secret of `N` characters.
pub(crate) fn mask(secret: &str) -> String {
    format!("<redacted, {} chars>", secret.chars().count())
}

/// Whether a header named `name` carries a secret.
pub(crate) fn secret_header(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    SECRET_HEADERS.contains(&name.as_str())
        || SECRET_HEADER_PARTS.iter().any(|part| name.contains(part))
}

/// The value of header `name` as the agent sees it, and whether anything was masked: a secret
/// header's whole, a URL header's secret parameters.
pub(crate) fn header(name: &str, value: &str) -> (String, bool) {
    if secret_header(name) {
        return (mask(value), true);
    }
    match URL_HEADERS
        .iter()
        .any(|known| name.eq_ignore_ascii_case(known))
    {
        true => url(value),
        false => (value.to_owned(), false),
    }
}

fn secret_param(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    !NOT_SECRET.contains(&name.as_str())
        && (SECRET_PARAMS.contains(&name.as_str())
            || SECRET_PARAM_PARTS.iter().any(|part| name.contains(part))
            || SIGNED_PARAM_PREFIXES
                .iter()
                .any(|prefix| name.starts_with(prefix)))
}

fn secret_field(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    !NOT_SECRET.contains(&name.as_str())
        && (SECRET_FIELDS.contains(&name.as_str())
            || SECRET_FIELD_PARTS.iter().any(|part| name.contains(part)))
}

/// Whether `url` is a sign-in, token or session endpoint, whose request and response bodies the
/// agent sees only as their length.
pub(crate) fn auth_endpoint(url: &str) -> bool {
    let path = Url::parse(url)
        .map(|url| url.path().to_ascii_lowercase())
        .unwrap_or_default();
    AUTH_PATH_PARTS.iter().any(|part| path.contains(part))
}

/// `url` with the password of its user info and its secret query and fragment parameters masked,
/// and whether anything was.
pub(crate) fn url(url: &str) -> (String, bool) {
    let (rest, fragment) = match url.split_once('#') {
        Some((rest, fragment)) => (rest, Some(fragment)),
        None => (url, None),
    };
    let (base, query) = match rest.split_once('?') {
        Some((base, query)) => (base, Some(query)),
        None => (rest, None),
    };
    let (mut shown, mut redacted) = without_password(base);
    if let Some(query) = query {
        let (query, masked) = pairs(query, secret_param);
        shown.push('?');
        shown.push_str(&query);
        redacted |= masked;
    }
    if let Some(fragment) = fragment {
        let (fragment, masked) = pairs(fragment, secret_param);
        shown.push('#');
        shown.push_str(&fragment);
        redacted |= masked;
    }
    (shown, redacted)
}

/// `base`, a URL up to its query, with the password of its user info masked.
fn without_password(base: &str) -> (String, bool) {
    let Some(scheme_end) = base.find(SCHEME_END).map(|at| at + SCHEME_END.len()) else {
        return (base.to_owned(), false);
    };
    let authority_end = base[scheme_end..]
        .find('/')
        .map_or(base.len(), |at| scheme_end + at);
    let authority = &base[scheme_end..authority_end];
    let Some((user_info, host)) = authority.rsplit_once('@') else {
        return (base.to_owned(), false);
    };
    let Some((user, password)) = user_info.split_once(':') else {
        return (base.to_owned(), false);
    };
    let shown = format!(
        "{}{user}:{}@{host}{}",
        &base[..scheme_end],
        mask(password),
        &base[authority_end..]
    );
    (shown, true)
}

/// `text`, `&`-separated `name=value` pairs, with the values of the names `secret` picks masked,
/// and whether any was. Other pairs stay as they were written.
fn pairs(text: &str, secret: fn(&str) -> bool) -> (String, bool) {
    let mut redacted = false;
    let shown: Vec<String> = text
        .split('&')
        .map(|pair| {
            let Some((name, value)) = form_urlencoded::parse(pair.as_bytes()).next() else {
                return pair.to_owned();
            };
            if value.is_empty() || !secret(&name) {
                return pair.to_owned();
            }
            redacted = true;
            let written_name = pair.split_once('=').map_or(pair, |(name, _)| name);
            format!("{written_name}={}", mask(&value))
        })
        .collect();
    (shown.join("&"), redacted)
}

/// A request body of type `mime` sent to `url`, with what looks like a credential masked, and
/// whether anything was: the whole body sent to a sign-in endpoint, else its secret fields.
pub(crate) fn body(url: &str, mime: Option<&str>, text: &str) -> (String, bool) {
    if text.is_empty() {
        return (String::new(), false);
    }
    match auth_endpoint(url) {
        true => (mask(text), true),
        false => fields(mime, text),
    }
}

/// A body of type `mime` with the secret fields of a form or JSON body masked, and whether any
/// was. Response bodies get only this: a sign-in page is no secret, and a token it answers with
/// sits in a field.
pub(crate) fn fields(mime: Option<&str>, text: &str) -> (String, bool) {
    let mime = mime.unwrap_or_default().to_ascii_lowercase();
    if mime.contains(JSON_MIME) || (mime.is_empty() && text.trim_start().starts_with(['{', '['])) {
        return json_body(text);
    }
    if mime.contains(FORM_MIME) || (mime.is_empty() && text.contains('=')) {
        return pairs(text, secret_field);
    }
    (text.to_owned(), false)
}

/// A JSON body with the values of its secret fields masked, at any depth. Text that does not
/// parse stays as it is.
fn json_body(text: &str) -> (String, bool) {
    let Ok(mut parsed) = serde_json::from_str::<Value>(text) else {
        return (text.to_owned(), false);
    };
    match mask_fields(&mut parsed) {
        true => (parsed.to_string(), true),
        false => (text.to_owned(), false),
    }
}

fn mask_fields(value: &mut Value) -> bool {
    match value {
        Value::Object(fields) => {
            let mut masked = false;
            for (name, field) in fields.iter_mut() {
                masked |= match field {
                    Value::String(secret) if secret_field(name) => {
                        *field = Value::String(mask(secret));
                        true
                    }
                    Value::Number(secret) if secret_field(name) => {
                        *field = Value::String(mask(&secret.to_string()));
                        true
                    }
                    nested => mask_fields(nested),
                };
            }
            masked
        }
        Value::Array(items) => items
            .iter_mut()
            .fold(false, |masked, item| mask_fields(item) | masked),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    const CANARY: &str = "c4n4ry-s3cret";

    #[test_case("Authorization", true ; "authorization")]
    #[test_case("proxy-authorization", true ; "proxy_authorization")]
    #[test_case("Cookie", true ; "cookie")]
    #[test_case("Set-Cookie", true ; "set_cookie")]
    #[test_case("X-Api-Key", true ; "api_key")]
    #[test_case("X-CSRF-Token", true ; "csrf_token")]
    #[test_case("X-XSRF-TOKEN", true ; "xsrf_token")]
    #[test_case("X-Session-Id", true ; "session_part")]
    #[test_case("X-Secret-Thing", true ; "secret_part")]
    #[test_case("X-Auth-User", true ; "auth_part")]
    #[test_case("X-Account-Password", true ; "password_part")]
    #[test_case("Content-Type", false ; "content_type")]
    #[test_case("Accept-Encoding", false ; "accept_encoding")]
    #[test_case("Cache-Control", false ; "cache_control")]
    #[test_case("Location", false ; "location")]
    fn secret_headers_are_named_by_their_name(name: &str, secret: bool) {
        assert_eq!(secret_header(name), secret);
    }

    #[test_case("Authorization", "Bearer abc", "<redacted, 10 chars>", true ; "secret_header")]
    #[test_case("Location", "https://h/cb?code=xyz&state=s1", "https://h/cb?code=<redacted, 3 chars>&state=s1", true ; "location")]
    #[test_case("referer", "https://h/a?access_token=abc", "https://h/a?access_token=<redacted, 3 chars>", true ; "referer")]
    #[test_case("Content-Type", "text/html", "text/html", false ; "plain_header")]
    fn header_values_mask_their_secrets(name: &str, value: &str, shown: &str, redacted: bool) {
        assert_eq!(header(name, value), (shown.to_owned(), redacted));
    }

    #[test_case("https://h/a?access_token=abc&page=2", "https://h/a?access_token=<redacted, 3 chars>&page=2", true ; "access_token")]
    #[test_case("https://h/cb?code=xyz&state=s1", "https://h/cb?code=<redacted, 3 chars>&state=s1", true ; "code_kept_state")]
    #[test_case("https://h/a?id_token=a&refresh_token=bb", "https://h/a?id_token=<redacted, 1 chars>&refresh_token=<redacted, 2 chars>", true ; "tokens")]
    #[test_case("https://h/f?X-Amz-Signature=deadbeef&X-Amz-Credential=AK", "https://h/f?X-Amz-Signature=<redacted, 8 chars>&X-Amz-Credential=<redacted, 2 chars>", true ; "amazon_signed")]
    #[test_case("https://h/f?X-Goog-Signature=ab", "https://h/f?X-Goog-Signature=<redacted, 2 chars>", true ; "google_signed")]
    #[test_case("https://h/f?sig=ab&signature=c", "https://h/f?sig=<redacted, 2 chars>&signature=<redacted, 1 chars>", true ; "signatures")]
    #[test_case("https://h/f?api_key=k1&key=k2", "https://h/f?api_key=<redacted, 2 chars>&key=<redacted, 2 chars>", true ; "keys")]
    #[test_case("https://h/f?my_token=t", "https://h/f?my_token=<redacted, 1 chars>", true ; "token_part")]
    #[test_case("https://h/f?q=rust&page=2", "https://h/f?q=rust&page=2", false ; "plain_query")]
    #[test_case("https://h/f?code=", "https://h/f?code=", false ; "empty_value")]
    #[test_case("https://h/cb#access_token=abc&token_type=bearer", "https://h/cb#access_token=<redacted, 3 chars>&token_type=bearer", true ; "implicit_flow_fragment")]
    #[test_case("https://ada:hunter2@h/a", "https://ada:<redacted, 7 chars>@h/a", true ; "user_info_password")]
    #[test_case("https://ada@h/a", "https://ada@h/a", false ; "user_info_without_password")]
    #[test_case("https://h/a?token=a%20b", "https://h/a?token=<redacted, 3 chars>", true ; "encoded_value_counts_decoded")]
    #[test_case("data:text/plain,a=b", "data:text/plain,a=b", false ; "data_url")]
    fn urls_mask_their_secret_parameters(raw: &str, shown: &str, redacted: bool) {
        assert_eq!(url(raw), (shown.to_owned(), redacted));
    }

    #[test_case("https://h/login", true ; "login")]
    #[test_case("https://h/api/sign-in", true ; "sign_in")]
    #[test_case("https://h/oauth/authorize", true ; "oauth")]
    #[test_case("https://h/api/token", true ; "token")]
    #[test_case("https://h/session/new", true ; "session")]
    #[test_case("https://h/reset-password", true ; "password")]
    #[test_case("https://h/api/items?login=1", false ; "query_does_not_count")]
    #[test_case("https://h/api/items", false ; "plain")]
    fn sign_in_endpoints_are_named_by_their_path(url: &str, auth: bool) {
        assert_eq!(auth_endpoint(url), auth);
    }

    #[test_case("https://h/login", Some("application/x-www-form-urlencoded"), "user=ada&password=x", "<redacted, 19 chars>", true ; "sign_in_body_is_hidden_whole")]
    #[test_case("https://h/api", Some("application/x-www-form-urlencoded"), "user=ada&password=hunter2", "user=ada&password=<redacted, 7 chars>", true ; "form_password")]
    #[test_case("https://h/api", Some("application/json"), r#"{"user":"ada","password":"hunter2"}"#, r#"{"user":"ada","password":"<redacted, 7 chars>"}"#, true ; "json_password")]
    #[test_case("https://h/api", Some("application/json"), r#"{"data":[{"api_key":"k1"}],"pin":1234}"#, r#"{"data":[{"api_key":"<redacted, 2 chars>"}],"pin":"<redacted, 4 chars>"}"#, true ; "json_nested_and_numbers")]
    #[test_case("https://h/api", Some("application/json"), r#"{"items":[1,2]}"#, r#"{"items":[1,2]}"#, false ; "json_without_secrets")]
    #[test_case("https://h/api", Some("application/json"), "not json", "not json", false ; "unparsed_json_stays")]
    #[test_case("https://h/api", Some("application/json"), r#"{"access_token":"t","token_type":"Bearer"}"#, r#"{"access_token":"<redacted, 1 chars>","token_type":"Bearer"}"#, true ; "token_type_stays")]
    #[test_case("https://h/api", None, r#"{"token":"t"}"#, r#"{"token":"<redacted, 1 chars>"}"#, true ; "untyped_json")]
    #[test_case("https://h/api", Some("text/plain"), "password=x", "password=x", false ; "plain_text_stays")]
    #[test_case("https://h/login", None, "", "", false ; "empty")]
    fn bodies_mask_what_looks_like_a_credential(
        url: &str,
        mime: Option<&str>,
        text: &str,
        shown: &str,
        redacted: bool,
    ) {
        assert_eq!(body(url, mime, text), (shown.to_owned(), redacted));
    }

    #[test]
    fn a_masked_value_never_shows() {
        let raw = format!("https://u:{CANARY}@h/login?token={CANARY}#code={CANARY}");
        let (shown, redacted) = url(&raw);
        let (body, _) = body(
            "https://h/api",
            Some("application/json"),
            &format!(r#"{{"secret":"{CANARY}"}}"#),
        );

        assert!(redacted);
        assert!(!shown.contains(CANARY), "{shown}");
        assert!(!body.contains(CANARY), "{body}");
    }
}
