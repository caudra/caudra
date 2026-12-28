//! How much memory a browser's processes hold.

use std::fs;
use std::time::Duration;

use serde_json::json;

use crate::cdp::Cdp;

/// How long a browser too busy to answer keeps the list of running browsers waiting.
const ANSWER_WAIT: Duration = Duration::from_secs(2);
const ANONYMOUS_FIELD: &str = "RssAnon:";
const KIB_SUFFIX: &str = "kB";
const KIB: u64 = 1024;

/// The anonymous memory of every process of the browser behind `cdp`, which counts nothing twice
/// that they share. `None` where the system does not tell, as anywhere but on Linux.
pub(crate) async fn held(cdp: &Cdp) -> Option<u64> {
    if !cfg!(target_os = "linux") {
        return None;
    }
    let answer = cdp
        .call_within("SystemInfo.getProcessInfo", json!({}), None, ANSWER_WAIT)
        .await
        .ok()?;
    answer["processInfo"]
        .as_array()?
        .iter()
        .filter_map(|process| process["id"].as_u64())
        .filter_map(|pid| fs::read_to_string(format!("/proc/{pid}/status")).ok())
        .filter_map(|status| anonymous(&status))
        .reduce(|total, held| total + held)
}

/// The bytes a `/proc/<pid>/status` counts as anonymous.
fn anonymous(status: &str) -> Option<u64> {
    let kib: u64 = status
        .lines()
        .find_map(|line| line.strip_prefix(ANONYMOUS_FIELD))?
        .trim()
        .strip_suffix(KIB_SUFFIX)?
        .trim()
        .parse()
        .ok()?;
    Some(kib * KIB)
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::anonymous;

    #[test_case("Name:\tchrome\nVmRSS:\t  2048 kB\nRssAnon:\t    1024 kB\nRssFile:\t  1024 kB\n", Some(1024 * 1024) ; "a_process")]
    #[test_case("Name:\tkthreadd\n", None ; "a_process_without_memory")]
    fn only_the_anonymous_memory_counts(status: &str, held: Option<u64>) {
        assert_eq!(anonymous(status), held);
    }
}
