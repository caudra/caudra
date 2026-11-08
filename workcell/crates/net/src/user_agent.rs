use std::env::consts::{ARCH, OS};
use std::sync::LazyLock;

const PRODUCT: &str = "workcell";
const VERSION: &str = env!("CARGO_PKG_VERSION");
const COMMENT_SEPARATOR: &str = "; ";

static USER_AGENT: LazyLock<String> =
    LazyLock::new(|| format!("{PRODUCT}/{VERSION} ({OS}{COMMENT_SEPARATOR}{ARCH})"));

/// What Workcell's requests send as `User-Agent` unless a caller sets one, in
/// RFC 9110's `product/version (comment)` form so standard parsers read the
/// version.
pub fn user_agent() -> &'static str {
    &USER_AGENT
}

#[cfg(test)]
mod tests {
    use super::{ARCH, COMMENT_SEPARATOR, OS, PRODUCT, VERSION, user_agent};

    const TOKEN_SYMBOLS: &str = "!#$%&'*+-.^_`|~";

    fn is_token(text: &str) -> bool {
        !text.is_empty()
            && text
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || TOKEN_SYMBOLS.contains(c))
    }

    fn is_ctext(c: char) -> bool {
        matches!(c, '\t' | ' ' | '\x21'..='\x27' | '\x2a'..='\x5b' | '\x5d'..='\x7e')
    }

    #[test]
    fn parses_as_an_rfc_9110_product_and_comment() {
        let (product, comment) = user_agent().split_once(' ').unwrap();
        let (name, version) = product.split_once('/').unwrap();
        assert_eq!(name, PRODUCT);
        assert!(is_token(version), "{version}");
        assert_eq!(version, VERSION);
        let inner = comment
            .strip_prefix('(')
            .and_then(|rest| rest.strip_suffix(')'))
            .unwrap();
        assert!(inner.chars().all(is_ctext), "{comment}");
        assert_eq!(
            inner.split(COMMENT_SEPARATOR).collect::<Vec<_>>(),
            [OS, ARCH]
        );
    }
}
