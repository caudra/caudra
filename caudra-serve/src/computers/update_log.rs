//! What each computer's latest update printed, kept in a file of its own under the state directory
//! that drops its oldest lines past [`MAX_BYTES`].

use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, Read, Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::sync::Mutex;

use caudra_storage::StateDir;
use caudra_storage::id::ComputerId;
use serde::Serialize;

use super::service::lock;

const DIRECTORY: &str = "computer-updates";
const EXTENSION: &str = "log";
const MAX_BYTES: u64 = 1024 * 1024;
const KEPT_BYTES: u64 = MAX_BYTES / 2;
const MAX_READ: u64 = 256 * 1024;
/// A file starts with the number of bytes dropped before its first line, as this many digits, and
/// a line break.
const DROPPED_DIGITS: usize = 20;
const HEADER_BYTES: u64 = DROPPED_DIGITS as u64 + 1;

/// Part of a log. Offsets count from the start of the update, dropped lines included.
#[derive(Debug, Default, PartialEq, Eq, Serialize)]
pub(super) struct LogPart {
    /// Where `text` starts: where the read asked, or the oldest line kept when that is gone.
    from: u64,
    next: u64,
    end: u64,
    text: String,
}

pub(super) struct UpdateLogs {
    state_dir: StateDir,
    open: Mutex<HashMap<ComputerId, Log>>,
}

struct Log {
    file: File,
    dropped: u64,
    bytes: u64,
}

impl UpdateLogs {
    pub(super) fn new(state_dir: StateDir) -> Self {
        Self {
            state_dir,
            open: Mutex::default(),
        }
    }

    /// Starts an empty log for each of `updated`, and deletes those of computers not in `known`.
    pub(super) fn begin(&self, updated: &[ComputerId], known: &[ComputerId]) -> io::Result<()> {
        let mut open = lock(&self.open);
        open.clear();
        let directory = self
            .state_dir
            .ensure_subdir(DIRECTORY)
            .map_err(io::Error::other)?;
        for entry in fs::read_dir(&directory)? {
            let path = entry?.path();
            let id = path.file_stem().and_then(|stem| stem.to_str());
            let kept = |id: &&ComputerId| !updated.contains(id);
            if !id.is_some_and(|id| {
                known
                    .iter()
                    .filter(kept)
                    .any(|known| known.to_string() == id)
            }) {
                fs::remove_file(path)?;
            }
        }
        for &id in updated {
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .create_new(true)
                .open(self.path(id))?;
            let mut log = Log {
                file,
                dropped: 0,
                bytes: 0,
            };
            log.replace(0, &[])?;
            open.insert(id, log);
        }
        Ok(())
    }

    /// Adds `line` to the log of `computer`, which stops growing once a write to it fails.
    pub(super) fn append(&self, computer: ComputerId, line: &str) {
        if let Entry::Occupied(mut log) = lock(&self.open).entry(computer)
            && let Err(error) = log.get_mut().append(line)
        {
            tracing::warn!(%computer, %error, "could not keep the log of an update");
            log.remove();
        }
    }

    pub(super) fn end(&self) {
        lock(&self.open).clear();
    }

    pub(super) fn read(&self, computer: ComputerId, after: u64) -> io::Result<LogPart> {
        let _writers = lock(&self.open);
        let mut file = match File::open(self.path(computer)) {
            Ok(file) => file,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(LogPart::default()),
            Err(error) => return Err(error),
        };
        let mut header = [0; DROPPED_DIGITS];
        file.read_exact(&mut header)?;
        let dropped: u64 = str::from_utf8(&header)
            .ok()
            .and_then(|digits| digits.parse().ok())
            .ok_or(ErrorKind::InvalidData)?;
        let end = dropped + file.metadata()?.len().saturating_sub(HEADER_BYTES);
        let from = if (dropped..=end).contains(&after) {
            after
        } else {
            dropped
        };
        file.seek(SeekFrom::Start(HEADER_BYTES + from - dropped))?;
        let mut text = Vec::new();
        file.take(MAX_READ).read_to_end(&mut text)?;
        if let Some(last) = text.iter().rposition(|&byte| byte == b'\n') {
            text.truncate(last + 1);
        }
        Ok(LogPart {
            from,
            next: from + text.len() as u64,
            end,
            text: String::from_utf8_lossy(&text).into_owned(),
        })
    }

    fn path(&self, computer: ComputerId) -> PathBuf {
        self.state_dir
            .path()
            .join(DIRECTORY)
            .join(computer.to_string())
            .with_extension(EXTENSION)
    }
}

impl Log {
    fn append(&mut self, line: &str) -> io::Result<()> {
        let line = format!("{line}\n");
        if self.bytes + line.len() as u64 > MAX_BYTES {
            self.trim()?;
        }
        self.file.write_all(line.as_bytes())?;
        self.bytes += line.len() as u64;
        Ok(())
    }

    fn trim(&mut self) -> io::Result<()> {
        let mut kept = Vec::new();
        self.file
            .seek(SeekFrom::Start(HEADER_BYTES + self.bytes - KEPT_BYTES))?;
        self.file.read_to_end(&mut kept)?;
        let first = kept
            .iter()
            .position(|&byte| byte == b'\n')
            .map_or(kept.len(), |end| end + 1);
        let kept = &kept[first..];
        self.replace(self.dropped + self.bytes - kept.len() as u64, kept)
    }

    fn replace(&mut self, dropped: u64, text: &[u8]) -> io::Result<()> {
        self.file.set_len(0)?;
        self.file.rewind()?;
        writeln!(self.file, "{dropped:0DROPPED_DIGITS$}")?;
        self.file.write_all(text)?;
        self.dropped = dropped;
        self.bytes = text.len() as u64;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use caudra_storage::StateDir;
    use caudra_storage::id::ComputerId;
    use tempfile::{TempDir, tempdir};

    use super::{DIRECTORY, LogPart, MAX_BYTES, UpdateLogs};

    const LINE: &str = "Unpacking libc6";

    fn logs() -> (TempDir, UpdateLogs) {
        let temp = tempdir().unwrap();
        let logs = UpdateLogs::new(StateDir::from_path(temp.path().to_owned()));
        (temp, logs)
    }

    fn whole(logs: &UpdateLogs, id: ComputerId, mut after: u64) -> (u64, String) {
        let first = logs.read(id, after).unwrap();
        let mut text = first.text;
        after = first.next;
        while after < first.end {
            let part = logs.read(id, after).unwrap();
            assert_eq!(part.from, after);
            text.push_str(&part.text);
            after = part.next;
        }
        (first.from, text)
    }

    #[test]
    fn a_reader_follows_a_log_from_where_it_stopped() {
        let (_temp, logs) = logs();
        let id = ComputerId::generate();
        assert_eq!(logs.read(id, 0).unwrap(), LogPart::default());
        logs.begin(&[id], &[id]).unwrap();
        logs.append(id, LINE);
        let first = logs.read(id, 0).unwrap();
        assert_eq!(first.text, format!("{LINE}\n"));
        assert_eq!(first.next, first.end);
        logs.append(id, "ü");
        logs.end();
        logs.append(id, LINE);
        assert_eq!(whole(&logs, id, first.next), (first.next, "ü\n".to_owned()));
    }

    #[test]
    fn a_long_log_drops_its_oldest_lines_and_keeps_its_offsets() {
        let (_temp, logs) = logs();
        let id = ComputerId::generate();
        logs.begin(&[id], &[id]).unwrap();
        let line = |index: u64| format!("{index:01023}");
        let lines = MAX_BYTES / 1024 + 10;
        for index in 0..lines {
            logs.append(id, &line(index));
        }
        let (from, text) = whole(&logs, id, 0);
        assert!(from > 0);
        assert!(text.len() as u64 <= MAX_BYTES);
        assert_eq!(from + text.len() as u64, lines * 1024);
        assert_eq!(text.lines().next().unwrap(), line(from / 1024));
        assert_eq!(text.lines().last().unwrap(), line(lines - 1));
    }

    #[test]
    fn a_new_update_replaces_a_log_and_forgets_removed_computers() {
        let (temp, logs) = logs();
        let [kept, updated, removed] = [(); 3].map(|()| ComputerId::generate());
        let all = [kept, updated, removed];
        logs.begin(&all, &all).unwrap();
        for id in all {
            logs.append(id, LINE);
        }
        logs.begin(&[updated], &[kept, updated]).unwrap();
        assert_eq!(whole(&logs, kept, 0).1, format!("{LINE}\n"));
        assert_eq!(whole(&logs, updated, LINE.len() as u64), (0, String::new()));
        let files = temp.path().join(DIRECTORY).read_dir().unwrap().count();
        assert_eq!(files, 2);
    }
}
