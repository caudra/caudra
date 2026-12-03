//! Requests and answers as they cross between processes: the engine's magic, the stamp of the
//! build that wrote the frame, a JSON head, and the parts it carries as they are.
//!
//! An answer ends the engine's standard output, after whatever the engine's library printed there.
//! A frame starts with 0xFF, which UTF-8 text never holds, so a reader skips everything before
//! that byte. The magic and the stamp keep their layout in every build, so each build tells a
//! frame of another build apart before it reads further.
//!
//! A session engine's frames follow one another on the same pipe, and [`read_next`] reads them
//! one at a time, with nothing between them.

use std::io::{self, BufRead, Cursor, Read, Write};

use thiserror::Error;

/// The first byte of every engine's magic: one no UTF-8 text holds.
pub const MAGIC_START: u8 = 0xFF;
const LENGTH_BYTES: usize = size_of::<u64>();
/// The longest stamp a frame may carry.
const MAX_STAMP_BYTES: usize = 1024;
const READ_CHUNK: usize = 64 * 1024;

/// What one engine's frames look like: the magic that starts them, starting with
/// [`MAGIC_START`], and the bounds a reader holds them to.
#[derive(Clone, Debug)]
pub struct Layout {
    pub magic: [u8; 4],
    /// The largest JSON head a frame carries.
    pub max_head_bytes: usize,
    /// The largest frame a reader takes, head and parts together.
    pub max_frame_bytes: usize,
    /// The most parts one frame carries.
    pub max_parts: u8,
}

/// A frame of this build: its JSON head and its parts.
#[derive(Debug, PartialEq, Eq)]
pub struct Frame {
    pub head: Vec<u8>,
    pub parts: Vec<Vec<u8>>,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum FrameError {
    #[error("it wrote no frame")]
    Missing,
    #[error("its frame was cut short")]
    Truncated,
    #[error("its frame is over the {0}-byte bound")]
    Oversize(usize),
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
pub fn stamp() -> &'static str {
    caudra_proxy::user_agent()
}

/// Writes a frame of this build in `layout` holding `head` and `parts`.
pub fn write(out: &mut dyn Write, layout: &Layout, head: &[u8], parts: &[&[u8]]) -> io::Result<()> {
    write_stamped(out, layout, stamp(), head, parts)
}

pub fn write_stamped(
    out: &mut dyn Write,
    layout: &Layout,
    stamp: &str,
    head: &[u8],
    parts: &[&[u8]],
) -> io::Result<()> {
    let count = u8::try_from(parts.len()).map_err(io::Error::other)?;
    out.write_all(&layout.magic)?;
    for part in [stamp.as_bytes(), head] {
        write_part(out, part)?;
    }
    out.write_all(&[count])?;
    for part in parts {
        write_part(out, part)?;
    }
    out.flush()
}

fn write_part(out: &mut dyn Write, part: &[u8]) -> io::Result<()> {
    out.write_all(&(part.len() as u64).to_le_bytes())?;
    out.write_all(part)
}

/// The frame in `layout` that ends `input`, past whatever came before it, read no further than
/// the layout's bounds. Anything after the frame refuses it.
pub fn read(input: &mut dyn Read, layout: &Layout) -> Result<Frame, FrameError> {
    let mut chunk = vec![0; READ_CHUNK];
    let start = loop {
        let read = match input.read(&mut chunk) {
            Ok(0) => return Err(FrameError::Missing),
            Ok(read) => read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error.into()),
        };
        if let Some(start) = chunk[..read].iter().position(|&byte| byte == MAGIC_START) {
            chunk.truncate(read);
            break start;
        }
    };
    let mut input = Cursor::new(&chunk[start..]).chain(input);
    let frame = decode(&mut input, layout)?;
    match input.read(&mut [0])? {
        0 => Ok(frame),
        _ => Err(FrameError::Malformed),
    }
}

/// The next frame in `layout` that `input` holds right where it stands, read no further than the
/// frame's own end and the layout's bounds, or none when `input` ends before a frame starts. Ends
/// anywhere else, and bytes that start no frame, refuse it.
pub fn read_next(input: &mut impl BufRead, layout: &Layout) -> Result<Option<Frame>, FrameError> {
    let ended = loop {
        match input.fill_buf() {
            Ok(buffered) => break buffered.is_empty(),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error.into()),
        }
    };
    match ended {
        true => Ok(None),
        false => decode(input, layout).map(Some),
    }
}

/// The frame `input` holds from its magic on.
fn decode(input: &mut impl Read, layout: &Layout) -> Result<Frame, FrameError> {
    if exact::<4>(input)? != layout.magic {
        return Err(FrameError::Malformed);
    }
    let stamp = part(input, MAX_STAMP_BYTES, MAX_STAMP_BYTES)?;
    if stamp != self::stamp().as_bytes() {
        return Err(FrameError::Stamp(
            String::from_utf8_lossy(&stamp).into_owned(),
        ));
    }
    let bound = layout.max_frame_bytes;
    let mut budget = bound;
    let head = part(input, layout.max_head_bytes.min(budget), bound)?;
    budget -= head.len();
    let [count] = exact::<1>(input)?;
    if count > layout.max_parts {
        return Err(FrameError::Malformed);
    }
    let mut parts = Vec::with_capacity(count.into());
    for _ in 0..count {
        let part = part(input, budget, bound)?;
        budget -= part.len();
        parts.push(part);
    }
    Ok(Frame { head, parts })
}

fn exact<const N: usize>(input: &mut impl Read) -> Result<[u8; N], FrameError> {
    let mut bytes = [0; N];
    input.read_exact(&mut bytes)?;
    Ok(bytes)
}

/// One length-prefixed part, refused past `allowed` bytes, which leaves it within the frame's
/// `bound`, before any is read.
fn part(input: &mut impl Read, allowed: usize, bound: usize) -> Result<Vec<u8>, FrameError> {
    let length = u64::from_le_bytes(exact::<LENGTH_BYTES>(input)?);
    let length = usize::try_from(length)
        .ok()
        .filter(|length| *length <= allowed)
        .ok_or(FrameError::Oversize(bound))?;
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

    const LAYOUT: Layout = Layout {
        magic: [MAGIC_START, b'T', b'S', b'T'],
        max_head_bytes: 1024,
        max_frame_bytes: 1024 * 1024,
        max_parts: 2,
    };
    const HEAD: &[u8] = b"{\"job\":1}";
    const PART: &[u8] = b"PK\x03\x04 workbook";
    const PRINTED: &[u8] = b"Unexpected date cell\nsheet: \"Q1\" {}\n";
    const OTHER_BUILD: &str = "caudra/0.0.1 (linux; x86_64; 0000000)";
    const OTHER_MAGIC: [u8; 4] = [MAGIC_START, b'O', b'T', b'H'];

    fn framed(stamp: &str, parts: &[&[u8]]) -> Vec<u8> {
        let mut bytes = Vec::new();
        write_stamped(&mut bytes, &LAYOUT, stamp, HEAD, parts).unwrap();
        bytes
    }

    fn read_all(bytes: &[u8]) -> Result<Frame, FrameError> {
        read(&mut Cursor::new(bytes), &LAYOUT)
    }

    #[test_case(&[] ; "no_parts")]
    #[test_case(&[PART] ; "one_part")]
    #[test_case(&[PART, b""] ; "two_parts_one_empty")]
    fn a_frame_reads_back_as_written(parts: &[&[u8]]) {
        let frame = read_all(&framed(stamp(), parts)).unwrap();
        assert_eq!(frame.head, HEAD);
        assert_eq!(frame.parts, parts);
    }

    #[test]
    fn text_printed_before_a_frame_is_skipped() {
        let noise = PRINTED.repeat(READ_CHUNK / PRINTED.len() + 2);
        let bytes = [noise.as_slice(), &framed(stamp(), &[PART])].concat();
        assert_eq!(read_all(&bytes).unwrap().parts, [PART]);
    }

    #[test]
    fn every_cut_of_a_frame_is_refused() {
        let bytes = framed(stamp(), &[PART]);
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
    fn a_frame_of_another_engine_is_refused() {
        let mut bytes = Vec::new();
        let layout = Layout {
            magic: OTHER_MAGIC,
            ..LAYOUT
        };
        write(&mut bytes, &layout, HEAD, &[]).unwrap();
        assert_eq!(read_all(&bytes), Err(FrameError::Malformed));
    }

    #[test]
    fn a_frame_of_another_build_is_refused_before_its_head() {
        let mut bytes = framed(OTHER_BUILD, &[PART]);
        bytes.truncate(LAYOUT.magic.len() + LENGTH_BYTES + OTHER_BUILD.len());
        assert_eq!(
            read_all(&bytes),
            Err(FrameError::Stamp(OTHER_BUILD.to_owned()))
        );
    }

    #[test]
    fn a_head_past_its_bound_is_refused_before_it_is_read() {
        let mut bytes = Vec::new();
        let head = vec![b' '; LAYOUT.max_head_bytes + 1];
        write(&mut bytes, &LAYOUT, &head, &[]).unwrap();
        assert_eq!(
            read_all(&bytes),
            Err(FrameError::Oversize(LAYOUT.max_frame_bytes))
        );
    }

    #[test]
    fn a_part_past_the_bound_is_refused_before_it_is_read() {
        let mut bytes = framed(stamp(), &[]);
        bytes.truncate(bytes.len() - 1);
        bytes.push(1);
        bytes.extend_from_slice(&(LAYOUT.max_frame_bytes as u64).to_le_bytes());
        assert_eq!(
            read_all(&bytes),
            Err(FrameError::Oversize(LAYOUT.max_frame_bytes))
        );
    }

    #[test]
    fn more_parts_than_a_frame_carries_are_refused() {
        let mut bytes = framed(stamp(), &[]);
        bytes.truncate(bytes.len() - 1);
        bytes.push(LAYOUT.max_parts + 1);
        assert_eq!(read_all(&bytes), Err(FrameError::Malformed));
    }

    /// Gives what it holds one byte per read, as a pipe may.
    struct Trickle<'a>(&'a [u8]);

    impl Read for Trickle<'_> {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            let Some((&first, rest)) = self.0.split_first() else {
                return Ok(0);
            };
            match buffer.first_mut() {
                Some(byte) => {
                    *byte = first;
                    self.0 = rest;
                    Ok(1)
                }
                None => Ok(0),
            }
        }
    }

    fn read_each(input: &mut impl BufRead) -> Result<Vec<Frame>, FrameError> {
        let mut frames = Vec::new();
        while let Some(frame) = read_next(input, &LAYOUT)? {
            frames.push(frame);
        }
        Ok(frames)
    }

    fn sequence() -> (Vec<u8>, Vec<Vec<&'static [u8]>>) {
        let written: Vec<Vec<&[u8]>> = vec![vec![], vec![PART], vec![PART, b""]];
        let bytes = written
            .iter()
            .flat_map(|parts| framed(stamp(), parts))
            .collect();
        (bytes, written)
    }

    #[test_case(false ; "read_whole")]
    #[test_case(true ; "read_a_byte_at_a_time")]
    fn frames_one_after_another_read_back_in_turn(trickled: bool) {
        let (bytes, written) = sequence();
        let frames = match trickled {
            true => read_each(&mut io::BufReader::with_capacity(1, Trickle(&bytes))),
            false => read_each(&mut Cursor::new(bytes.as_slice())),
        }
        .unwrap();
        let parts: Vec<Vec<Vec<u8>>> = frames.into_iter().map(|frame| frame.parts).collect();
        assert_eq!(parts, written);
    }

    #[test]
    fn a_stream_cut_anywhere_but_between_frames_is_refused() {
        let (bytes, _) = sequence();
        let first = framed(stamp(), &[]).len();
        for end in 1..bytes.len() {
            let read = read_each(&mut Cursor::new(&bytes[..end]));
            let between = end == first || end == first + framed(stamp(), &[PART]).len();
            assert_eq!(read.is_ok(), between, "cut at {end}");
            if !between {
                assert_eq!(read, Err(FrameError::Truncated), "cut at {end}");
            }
        }
    }

    #[test_case(PRINTED ; "text_before_a_frame")]
    #[test_case(&[MAGIC_START, b'O', b'T', b'H'] ; "another_engines_magic")]
    fn a_stream_that_starts_no_frame_is_refused(start: &[u8]) {
        let bytes = [start, &framed(stamp(), &[])].concat();
        assert_eq!(
            read_next(&mut Cursor::new(bytes.as_slice()), &LAYOUT),
            Err(FrameError::Malformed)
        );
    }

    #[test]
    fn a_part_past_the_bound_is_refused_before_the_next_frame_is_read() {
        let mut bytes = framed(stamp(), &[]);
        bytes.truncate(bytes.len() - 1);
        bytes.push(1);
        bytes.extend_from_slice(&(LAYOUT.max_frame_bytes as u64).to_le_bytes());
        assert_eq!(
            read_next(&mut Cursor::new(bytes.as_slice()), &LAYOUT),
            Err(FrameError::Oversize(LAYOUT.max_frame_bytes))
        );
    }
}
