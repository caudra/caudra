//! Random device names such as `quiet-otter-7f3k`.

use ring::{
    error::Unspecified,
    rand::{SecureRandom, SystemRandom},
};

const ADJECTIVES: [&str; 64] = [
    "amber", "azure", "bold", "brave", "breezy", "bright", "calm", "clever", "cosmic", "crisp",
    "daring", "dapper", "eager", "fancy", "fluffy", "frosty", "gentle", "golden", "grand", "happy",
    "humble", "icy", "jazzy", "jolly", "keen", "kind", "lively", "lucky", "mellow", "merry",
    "mighty", "misty", "nice", "noble", "plucky", "polite", "proud", "quick", "quiet", "rapid",
    "rosy", "rustic", "shiny", "silly", "sleepy", "smooth", "snowy", "solar", "sonic", "spicy",
    "steady", "sunny", "swift", "tidy", "tiny", "upbeat", "vivid", "warm", "wild", "wise", "witty",
    "young", "zany", "zesty",
];
const NOUNS: [&str; 64] = [
    "badger", "bear", "beaver", "bison", "camel", "cobra", "crane", "crow", "deer", "dingo",
    "eagle", "falcon", "ferret", "finch", "fox", "gecko", "hare", "hawk", "heron", "ibis",
    "jackal", "koala", "lemur", "llama", "lynx", "marmot", "mink", "mole", "moose", "newt",
    "ocelot", "orca", "osprey", "otter", "owl", "panda", "parrot", "pelican", "puffin", "quail",
    "rabbit", "raven", "robin", "salmon", "seal", "shark", "sloth", "sparrow", "squid", "stork",
    "swan", "tapir", "tiger", "toucan", "trout", "turtle", "viper", "walrus", "weasel", "whale",
    "wolf", "wombat", "yak", "zebra",
];
/// Lowercase RFC 4648 base32, so every random byte maps without bias.
const SUFFIX_ALPHABET: &[u8; 32] = b"abcdefghijklmnopqrstuvwxyz234567";
const SUFFIX_LENGTH: usize = 4;

/// A fresh `<adjective>-<noun>-<4 base32>` name. The registry retries on collisions.
pub fn random_name() -> Result<String, Unspecified> {
    let mut bytes = [0; 2 + SUFFIX_LENGTH];
    SystemRandom::new().fill(&mut bytes)?;
    let [adjective, noun, suffix @ ..] = bytes;
    let suffix: String = suffix
        .iter()
        .map(|&byte| char::from(SUFFIX_ALPHABET[usize::from(byte) % SUFFIX_ALPHABET.len()]))
        .collect();
    Ok(format!(
        "{}-{}-{suffix}",
        ADJECTIVES[usize::from(adjective) % ADJECTIVES.len()],
        NOUNS[usize::from(noun) % NOUNS.len()],
    ))
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::{ADJECTIVES, NOUNS, SUFFIX_ALPHABET, SUFFIX_LENGTH, random_name};
    use crate::dns::RELAY_ALIAS_LABEL;

    const UNDERSCORE: u8 = b'_';

    #[test]
    fn random_name_is_adjective_noun_and_base32_suffix() {
        let name = random_name().unwrap();
        let parts: Vec<&str> = name.split('-').collect();
        assert_eq!(parts.len(), 3);
        assert!(ADJECTIVES.contains(&parts[0]));
        assert!(NOUNS.contains(&parts[1]));
        assert_eq!(parts[2].len(), SUFFIX_LENGTH);
        assert!(parts[2].bytes().all(|byte| SUFFIX_ALPHABET.contains(&byte)));
    }

    #[test]
    fn word_lists_have_no_duplicates() {
        assert_eq!(
            ADJECTIVES.iter().collect::<HashSet<_>>().len(),
            ADJECTIVES.len()
        );
        assert_eq!(NOUNS.iter().collect::<HashSet<_>>().len(), NOUNS.len());
    }

    /// Device names point at the alias label while they hold a challenge record, so no device
    /// may ever be named by it.
    #[test]
    fn the_relay_alias_label_is_never_a_device_name() {
        assert!(RELAY_ALIAS_LABEL.as_bytes().contains(&UNDERSCORE));
        assert!(
            !ADJECTIVES
                .iter()
                .chain(NOUNS.iter())
                .any(|word| word.as_bytes().contains(&UNDERSCORE))
        );
        assert!(!SUFFIX_ALPHABET.contains(&UNDERSCORE));
    }
}
