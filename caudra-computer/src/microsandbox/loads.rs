//! The layer files an image load leaves in the cache's `tmp` directory when its process dies
//! before the load ends, which nothing else removes.

use std::ffi::OsStr;
use std::fs;
use std::path::Path;
use std::process;
use std::time::{Duration, SystemTime};

use rustix::io::Errno;
use rustix::process::{Pid, test_kill_process};

/// How microsandbox names a layer file it writes while it loads an archive:
/// `load-{layer}-{pid}-{n}.blob`.
const LOAD_PREFIX: &str = "load-";
const LOAD_SUFFIX: &str = ".blob";
const LOAD_NAME_SEPARATOR: char = '-';
/// How long a layer file of a load whose process is gone stays untouched before it goes, which
/// covers a loader in another pid namespace that the pid check cannot see.
const ABANDONED_AFTER: Duration = Duration::from_secs(60 * 60);

/// Removes from `tmp` each layer file of a load whose process is gone and that nothing wrote
/// for a while. A file another process may still write stays.
pub(super) fn sweep_abandoned(tmp: &Path) {
    if let Some(before) = SystemTime::now().checked_sub(ABANDONED_AFTER) {
        sweep(tmp, before);
    }
}

fn sweep(tmp: &Path, before: SystemTime) {
    let Ok(entries) = fs::read_dir(tmp) else {
        return;
    };
    for entry in entries.flatten() {
        let Some(pid) = loader(&entry.file_name()) else {
            continue;
        };
        let untouched = entry
            .metadata()
            .and_then(|metadata| metadata.modified())
            .is_ok_and(|modified| modified < before);
        if pid == process::id() || runs(pid) || !untouched {
            continue;
        }
        let path = entry.path();
        match fs::remove_file(&path) {
            Ok(()) => {
                tracing::info!(path = %path.display(), pid, "removed a layer file an interrupted image load left");
            }
            Err(error) => {
                tracing::warn!(path = %path.display(), pid, %error, "could not remove a layer file an interrupted image load left");
            }
        }
    }
}

/// The process a load's layer file name says wrote it.
fn loader(name: &OsStr) -> Option<u32> {
    let mut parts = name
        .to_str()?
        .strip_prefix(LOAD_PREFIX)?
        .strip_suffix(LOAD_SUFFIX)?
        .split(LOAD_NAME_SEPARATOR);
    let (_layer, pid, _n, None) = (parts.next()?, parts.next()?, parts.next()?, parts.next())
    else {
        return None;
    };
    pid.parse().ok()
}

/// Whether process `pid` may still run. A pid seen as gone proves nothing in another pid
/// namespace, which the age check covers.
fn runs(pid: u32) -> bool {
    i32::try_from(pid)
        .ok()
        .and_then(Pid::from_raw)
        .is_none_or(|pid| test_kill_process(pid) != Err(Errno::SRCH))
}

#[cfg(test)]
mod tests {
    use std::fs::File;
    use std::os::unix::process::parent_id;
    use std::process::Command;

    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;

    fn gone() -> u32 {
        let mut child = Command::new("true").spawn().unwrap();
        let pid = child.id();
        child.wait().unwrap();
        pid
    }

    #[test_case("load-3-42-7.blob" => Some(42) ; "a_layer_file")]
    #[test_case("load-3-42.blob" => None ; "too_few_parts")]
    #[test_case("load-3-42-7-1.blob" => None ; "too_many_parts")]
    #[test_case("load-3-42-7.erofs" => None ; "another_suffix")]
    #[test_case("pull-3-42-7.blob" => None ; "another_prefix")]
    fn a_layer_file_names_its_loader(name: &str) -> Option<u32> {
        loader(OsStr::new(name))
    }

    #[test_case(gone(), true, true ; "a_dead_load")]
    #[test_case(gone(), false, false ; "one_written_lately")]
    #[test_case(process::id(), true, false ; "this_process")]
    #[test_case(parent_id(), true, false ; "a_live_process")]
    fn only_an_untouched_file_of_a_dead_load_goes(pid: u32, old: bool, removed: bool) {
        let temp = TempDir::new().unwrap();
        let path = temp
            .path()
            .join(format!("{LOAD_PREFIX}0-{pid}-0{LOAD_SUFFIX}"));
        let file = File::create(&path).unwrap();
        let now = SystemTime::now();
        let written = if old { now - ABANDONED_AFTER } else { now };
        file.set_modified(written).unwrap();

        sweep(temp.path(), now - ABANDONED_AFTER / 2);

        assert_eq!(path.exists(), !removed);
    }
}
