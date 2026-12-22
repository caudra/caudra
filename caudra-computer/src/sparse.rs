//! A disk image written as the ranges that hold data, so a mostly empty disk is sent and stored
//! at the size of its data. Holes and all-zero blocks are left out, and come back as holes.

use std::fs::File;
use std::io::{self, BufWriter, ErrorKind, Read, Write};
use std::os::unix::fs::FileExt;

use rustix::fs::{SeekFrom, seek};
use rustix::io::Errno;

/// Names the layout, so a reader refuses a file from another one.
const MAGIC: &[u8; 8] = b"cdrsprs1";
const BLOCK: usize = 128 * 1024;
const WORD: usize = size_of::<u64>();
const INVALID: &str = "the disk image is damaged";

/// Writes `source` as its size, then an offset, a length and the bytes of each block that
/// holds data, in order.
pub(crate) fn encode(source: &File, output: &File) -> io::Result<()> {
    let size = source.metadata()?.len();
    let mut output = BufWriter::new(output);
    output.write_all(MAGIC)?;
    output.write_all(&size.to_le_bytes())?;
    let mut buffer = vec![0; BLOCK];
    let mut offset = 0;
    while offset < size {
        let start = match seek(source, SeekFrom::Data(offset)) {
            Ok(start) => start,
            Err(Errno::NXIO) => break,
            Err(error) => return Err(error.into()),
        };
        let end = seek(source, SeekFrom::Hole(start))?.min(size);
        let mut position = start;
        while position < end {
            let length = usize::try_from(end - position).map_or(BLOCK, |left| left.min(BLOCK));
            let block = &mut buffer[..length];
            source.read_exact_at(block, position)?;
            if block.iter().any(|&byte| byte != 0) {
                output.write_all(&position.to_le_bytes())?;
                output.write_all(&(length as u64).to_le_bytes())?;
                output.write_all(block)?;
            }
            position += length as u64;
        }
        offset = end;
    }
    output.flush()
}

/// Writes what [`encode`] wrote into the empty `output`, leaving holes where it wrote nothing.
/// Refuses a disk larger than `limit` or blocks that overlap or run past its end.
pub(crate) fn decode(mut input: impl Read, output: &File, limit: u64) -> io::Result<()> {
    let mut magic = [0; MAGIC.len()];
    input.read_exact(&mut magic)?;
    let size = word(&mut input)?.ok_or_else(invalid)?;
    if &magic != MAGIC || size > limit {
        return Err(invalid());
    }
    output.set_len(size)?;
    let mut buffer = vec![0; BLOCK];
    let mut end = 0;
    while let Some(offset) = word(&mut input)? {
        let length = word(&mut input)?.ok_or_else(invalid)?;
        let block = usize::try_from(length)
            .ok()
            .filter(|&length| length > 0 && length <= BLOCK)
            .map(|length| &mut buffer[..length])
            .ok_or_else(invalid)?;
        if offset < end || offset.checked_add(length).is_none_or(|last| last > size) {
            return Err(invalid());
        }
        input.read_exact(block)?;
        output.write_all_at(block, offset)?;
        end = offset + length;
    }
    Ok(())
}

/// The next little-endian word, or none at the end of the input.
fn word(input: &mut impl Read) -> io::Result<Option<u64>> {
    let mut bytes = [0; WORD];
    let mut filled = 0;
    while filled < WORD {
        match input.read(&mut bytes[filled..]) {
            Ok(0) if filled == 0 => return Ok(None),
            Ok(0) => return Err(invalid()),
            Ok(read) => filled += read,
            Err(error) if error.kind() == ErrorKind::Interrupted => (),
            Err(error) => return Err(error),
        }
    }
    Ok(Some(u64::from_le_bytes(bytes)))
}

fn invalid() -> io::Error {
    io::Error::new(ErrorKind::InvalidData, INVALID)
}

#[cfg(test)]
mod tests {
    use std::fs::File;
    use std::io::{Seek, SeekFrom};
    use std::os::unix::fs::{FileExt, MetadataExt};

    use tempfile::tempfile;
    use test_case::test_case;

    use super::{BLOCK, MAGIC, decode, encode};

    const SIZE: u64 = 1 << 30;
    const STAT_BLOCK_BYTES: u64 = 512;
    const DATA: &[u8] = b"data";
    const AT: [u64; 3] = [0, 300 << 20, SIZE - DATA.len() as u64];
    const ZEROS_AT: u64 = 600 << 20;
    /// The magic and size, or a block's offset and length.
    const HEADER: u64 = 16;

    fn encoded(source: &File) -> File {
        let output = tempfile().unwrap();
        encode(source, &output).unwrap();
        output
    }

    fn decoded(mut input: File, limit: u64) -> std::io::Result<File> {
        input.seek(SeekFrom::Start(0)).unwrap();
        let output = tempfile().unwrap();
        decode(input, &output, limit).map(|()| output)
    }

    #[test]
    fn a_mostly_empty_disk_is_sent_small_and_lands_sparse() {
        let source = tempfile().unwrap();
        source.set_len(SIZE).unwrap();
        for offset in AT {
            source.write_all_at(DATA, offset).unwrap();
        }
        source.write_all_at(&[0; BLOCK], ZEROS_AT).unwrap();
        let input = encoded(&source);
        assert!(
            input.metadata().unwrap().len() <= HEADER + AT.len() as u64 * (HEADER + BLOCK as u64)
        );
        let output = decoded(input, SIZE).unwrap();
        let metadata = output.metadata().unwrap();
        assert_eq!(metadata.len(), SIZE);
        assert!(metadata.blocks() * STAT_BLOCK_BYTES <= (AT.len() * BLOCK) as u64);
        for offset in AT {
            let mut read = [0; DATA.len()];
            output.read_exact_at(&mut read, offset).unwrap();
            assert_eq!(read, DATA);
        }
    }

    #[test_case(SIZE - 1, |all| all; "larger_than_allowed")]
    #[test_case(SIZE, |all| all - 1; "cut_inside_a_block")]
    #[test_case(SIZE, |_| HEADER + 4; "cut_inside_a_block_header")]
    #[test_case(SIZE, |_| HEADER - 4; "cut_inside_the_size")]
    fn refuses_a_damaged_or_oversized_disk(limit: u64, kept: fn(u64) -> u64) {
        let source = tempfile().unwrap();
        source.set_len(SIZE).unwrap();
        source.write_all_at(DATA, 0).unwrap();
        let input = encoded(&source);
        input
            .set_len(kept(input.metadata().unwrap().len()))
            .unwrap();
        assert!(decoded(input, limit).is_err());
    }

    #[test]
    fn refuses_overlapping_blocks() {
        let input = tempfile().unwrap();
        let mut bytes = MAGIC.to_vec();
        bytes.extend(SIZE.to_le_bytes());
        for _ in 0..2 {
            bytes.extend(0u64.to_le_bytes());
            bytes.extend((DATA.len() as u64).to_le_bytes());
            bytes.extend(DATA);
        }
        input.write_all_at(&bytes, 0).unwrap();
        assert!(decoded(input, SIZE).is_err());
    }
}
