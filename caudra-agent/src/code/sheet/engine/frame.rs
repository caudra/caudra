//! Requests and answers as they cross between processes: the magic, the stamp of the build that
//! wrote the frame, a JSON head, and the workbooks it carries as they are.
//!
//! An answer ends the engine's standard output, after whatever IronCalc printed there. A frame
//! starts with 0xFF, which UTF-8 text never holds, so a reader skips everything before that
//! byte. The magic and the stamp keep their layout in every build, so each build tells a frame
//! of another build apart before it reads further.

use std::io::{self, Cursor, Read, Write};

use thiserror::Error;

use crate::code::sheet::MAX_ENGINE_BYTES;

/// Starts every frame. Its first byte is one no UTF-8 text holds.
const MAGIC: [u8; 4] = [0xFF, b'S', b'H', b'T'];
const LENGTH_BYTES: usize = size_of::<u64>();
/// The longest stamp a frame may carry.
const MAX_STAMP_BYTES: usize = 1024;
/// The largest JSON head a frame carries: an edit's cells, or a read's values.
pub(super) const MAX_HEAD_BYTES: usize = 64 * 1024 * 1024;
/// The largest frame a reader takes: the largest workbook bound, and a head.
pub(super) const MAX_FRAME_BYTES: usize = MAX_ENGINE_BYTES as usize + MAX_HEAD_BYTES;
/// The most workbooks one frame carries: a call's file and the version it started from.
const MAX_WORKBOOKS: u8 = 2;
const READ_CHUNK: usize = 64 * 1024;

/// A frame of this build: its JSON head and its workbooks.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Frame {
    pub head: Vec<u8>,
    pub workbooks: Vec<Vec<u8>>,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub(super) enum FrameError {
    #[error("it wrote no frame")]
    Missing,
    #[error("its frame was cut short")]
    Truncated,
    #[error("its frame is over the {MAX_FRAME_BYTES}-byte bound")]
    Oversize,
    #[error("its frame is malformed")]
    Malformed,
    #[error("its frame comes from another build, {0}")]
    Stamp(String),
    #[error("its frame could not be read: {0}")]
    Unreadable(String),
}

impl From<io::Error> for FrameError {
    fn from(error: io::Error) -> Self {
        match error.kind() {
            io::ErrorKind::UnexpectedEof => Self::Truncated,
            _ => Self::Unreadable(error.to_string()),
        }
    }
}

/// What tells this build's frames from another's: its version and commit.
pub(super) fn stamp() -> &'static str {
    caudra_config::user_agent()
}

/// Writes a frame of this build holding `head` and `workbooks`.
pub(super) fn write(out: &mut dyn Write, head: &[u8], workbooks: &[&[u8]]) -> io::Result<()> {
    write_stamped(out, stamp(), head, workbooks)
}

pub(super) fn write_stamped(
    out: &mut dyn Write,
    stamp: &str,
    head: &[u8],
    workbooks: &[&[u8]],
) -> io::Result<()> {
    let count = u8::try_from(workbooks.len()).map_err(io::Error::other)?;
    out.write_all(&MAGIC)?;
    for part in [stamp.as_bytes(), head] {
        write_part(out, part)?;
    }
    out.write_all(&[count])?;
    for workbook in workbooks {
        write_part(out, workbook)?;
    }
    out.flush()
}

fn write_part(out: &mut dyn Write, part: &[u8]) -> io::Result<()> {
    out.write_all(&(part.len() as u64).to_le_bytes())?;
    out.write_all(part)
}

/// The frame that ends `input`, past whatever came before it, read no further than
/// [`MAX_FRAME_BYTES`]. Anything after the frame refuses it.
pub(super) fn read(input: &mut dyn Read) -> Result<Frame, FrameError> {
    let mut chunk = vec![0; READ_CHUNK];
    let start = loop {
        let read = match input.read(&mut chunk) {
            Ok(0) => return Err(FrameError::Missing),
            Ok(read) => read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error.into()),
        };
        if let Some(start) = chunk[..read].iter().position(|&byte| byte == MAGIC[0]) {
            chunk.truncate(read);
            break start;
        }
    };
    let mut input = Cursor::new(&chunk[start..]).chain(input);
    if exact::<{ MAGIC.len() }>(&mut input)? != MAGIC {
        return Err(FrameError::Malformed);
    }
    let stamp = part(&mut input, MAX_STAMP_BYTES)?;
    if stamp != self::stamp().as_bytes() {
        return Err(FrameError::Stamp(
            String::from_utf8_lossy(&stamp).into_owned(),
        ));
    }
    let mut budget = MAX_FRAME_BYTES;
    let head = part(&mut input, MAX_HEAD_BYTES.min(budget))?;
    budget -= head.len();
    let [count] = exact::<1>(&mut input)?;
    if count > MAX_WORKBOOKS {
        return Err(FrameError::Malformed);
    }
    let mut workbooks = Vec::with_capacity(count.into());
    for _ in 0..count {
        let workbook = part(&mut input, budget)?;
        budget -= workbook.len();
        workbooks.push(workbook);
    }
    match input.read(&mut [0])? {
        0 => Ok(Frame { head, workbooks }),
        _ => Err(FrameError::Malformed),
    }
}

fn exact<const N: usize>(input: &mut impl Read) -> Result<[u8; N], FrameError> {
    let mut bytes = [0; N];
    input.read_exact(&mut bytes)?;
    Ok(bytes)
}

/// One length-prefixed part, refused past `bound` bytes before any is read.
fn part(input: &mut impl Read, bound: usize) -> Result<Vec<u8>, FrameError> {
    let length = u64::from_le_bytes(exact::<LENGTH_BYTES>(input)?);
    let length = usize::try_from(length)
        .ok()
        .filter(|length| *length <= bound)
        .ok_or(FrameError::Oversize)?;
    let mut part = Vec::with_capacity(length);
    input.take(length as u64).read_to_end(&mut part)?;
    match part.len() == length {
        true => Ok(part),
        false => Err(FrameError::Truncated),
    }
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    const HEAD: &[u8] = b"{\"job\":1}";
    const WORKBOOK: &[u8] = b"PK\x03\x04 workbook";
    const PRINTED: &[u8] = b"Unexpected date cell\nsheet: \"Q1\" {}\n";
    const OTHER_BUILD: &str = "caudra/0.0.1 (linux; x86_64; 0000000)";

    fn framed(stamp: &str, workbooks: &[&[u8]]) -> Vec<u8> {
        let mut bytes = Vec::new();
        write_stamped(&mut bytes, stamp, HEAD, workbooks).unwrap();
        bytes
    }

    fn read_all(bytes: &[u8]) -> Result<Frame, FrameError> {
        read(&mut Cursor::new(bytes))
    }

    #[test_case(&[] ; "no_workbooks")]
    #[test_case(&[WORKBOOK] ; "one_workbook")]
    #[test_case(&[WORKBOOK, b""] ; "two_workbooks_one_empty")]
    fn a_frame_reads_back_as_written(workbooks: &[&[u8]]) {
        let frame = read_all(&framed(stamp(), workbooks)).unwrap();
        assert_eq!(frame.head, HEAD);
        assert_eq!(frame.workbooks, workbooks);
    }

    #[test]
    fn text_printed_before_a_frame_is_skipped() {
        let noise = PRINTED.repeat(READ_CHUNK / PRINTED.len() + 2);
        let bytes = [noise.as_slice(), &framed(stamp(), &[WORKBOOK])].concat();
        assert_eq!(read_all(&bytes).unwrap().workbooks, [WORKBOOK]);
    }

    #[test]
    fn every_cut_of_a_frame_is_refused() {
        let bytes = framed(stamp(), &[WORKBOOK]);
        for end in 1..bytes.len() {
            assert_eq!(
                read_all(&bytes[..end]),
                Err(FrameError::Truncated),
                "cut at {end}"
            );
        }
    }

    #[test_case(b"" ; "nothing")]
    #[test_case(PRINTED ; "only_text")]
    fn output_without_a_frame_is_refused(bytes: &[u8]) {
        assert_eq!(read_all(bytes), Err(FrameError::Missing));
    }

    #[test]
    fn bytes_after_a_frame_refuse_it() {
        let bytes = [framed(stamp(), &[]).as_slice(), PRINTED].concat();
        assert_eq!(read_all(&bytes), Err(FrameError::Malformed));
    }

    #[test]
    fn a_frame_of_another_build_is_refused_before_its_head() {
        let mut bytes = framed(OTHER_BUILD, &[WORKBOOK]);
        bytes.truncate(MAGIC.len() + LENGTH_BYTES + OTHER_BUILD.len());
        assert_eq!(
            read_all(&bytes),
            Err(FrameError::Stamp(OTHER_BUILD.to_owned()))
        );
    }

    #[test]
    fn a_workbook_past_the_bound_is_refused_before_it_is_read() {
        let mut bytes = framed(stamp(), &[]);
        bytes.truncate(bytes.len() - 1);
        bytes.push(1);
        bytes.extend_from_slice(&(MAX_FRAME_BYTES as u64).to_le_bytes());
        assert_eq!(read_all(&bytes), Err(FrameError::Oversize));
    }

    #[test]
    fn more_workbooks_than_a_frame_carries_are_refused() {
        let mut bytes = framed(stamp(), &[]);
        bytes.truncate(bytes.len() - 1);
        bytes.push(MAX_WORKBOOKS + 1);
        assert_eq!(read_all(&bytes), Err(FrameError::Malformed));
    }
}
