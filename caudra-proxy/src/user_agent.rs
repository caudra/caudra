use std::env::consts::{ARCH, OS};
use std::sync::LazyLock;

const PRODUCT: &str = "caudra";
const VERSION: &str = env!("CARGO_PKG_VERSION");
const BUILD_COMMIT: Option<&str> = option_env!("GIT_SHORT_HASH");
const COMMENT_SEPARATOR: &str = "; ";

static USER_AGENT: LazyLock<String> = LazyLock::new(|| render(BUILD_COMMIT));

/// What Caudra's own HTTP requests send as `User-Agent`, in RFC 9110's
/// `product/version (comment)` form so standard parsers read the version.
pub fn user_agent() -> &'static str {
    &USER_AGENT
}

fn render(commit: Option<&str>) -> String {
    let comment = [Some(OS), Some(ARCH), commit]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(COMMENT_SEPARATOR);
    format!("{PRODUCT}/{VERSION} ({comment})")
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::{ARCH, COMMENT_SEPARATOR, OS, PRODUCT, VERSION, render};

    const COMMIT: &str = "1a2b3c4";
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

    #[test_case(Some(COMMIT), &[OS, ARCH, COMMIT]; "with_build_commit")]
    #[test_case(None, &[OS, ARCH]; "without_build_commit")]
    fn parses_as_an_rfc_9110_product_and_comment(commit: Option<&str>, details: &[&str]) {
        let agent = render(commit);
        let (product, comment) = agent.split_once(' ').unwrap();
        let (name, version) = product.split_once('/').unwrap();
        assert_eq!(name, PRODUCT);
        assert!(is_token(version), "{version}");
        assert!(
            version.starts_with(|c: char| c.is_ascii_digit()),
            "{version}"
        );
        assert_eq!(version, VERSION);
        let inner = comment
            .strip_prefix('(')
            .and_then(|rest| rest.strip_suffix(')'))
            .unwrap();
        assert!(inner.chars().all(is_ctext), "{comment}");
        assert_eq!(inner.split(COMMENT_SEPARATOR).collect::<Vec<_>>(), details);
    }
}
