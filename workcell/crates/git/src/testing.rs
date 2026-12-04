//! Packs whose objects are rebuilt through delta chains of any shape, for tests that read them.

use std::fs;
use std::io::{self, Read, Write};
use std::path::Path;

use gix::ObjectId;
use gix::hash::{Kind as HashKind, hasher};
use gix::objs::{Kind, compute_hash};
use gix::zlib::Compression;
use gix::zlib::stream::deflate;

const PACK_SIGNATURE: &[u8] = b"PACK";
const INDEX_SIGNATURE: &[u8] = b"\xfftOc";
const FORMAT_VERSION: u32 = 2;
const COMMIT_TYPE: u8 = 1;
const TREE_TYPE: u8 = 2;
const BLOB_TYPE: u8 = 3;
const TAG_TYPE: u8 = 4;
const OFS_DELTA_TYPE: u8 = 6;
const MAX_INSERT: usize = 0x7f;
const MAX_COPY: u64 = 0x80_0000;

/// One link of a delta chain, over the object the link before it rebuilt.
#[derive(Clone)]
pub enum Link {
    /// An object holding exactly these bytes.
    Insert(&'static [u8]),
    /// The object before, twice over.
    Double,
}

/// Writes a pack and its index into `objects`: a blob of `base_size` zero bytes, then one
/// offset delta per link of `chain`, each over the entry before it. The index lists only the
/// object the last link rebuilds, which must be an [`Link::Insert`]; every other entry is
/// reached by its offset, as a read of that object reaches it. Returns its id.
pub fn write_pack(objects: &Path, base_size: u64, chain: &[Link]) -> ObjectId {
    write_pack_of(objects, Kind::Blob, base_size, chain)
}

/// [`write_pack`] for an object of `kind`, which every entry of the chain shares.
pub fn write_pack_of(objects: &Path, kind: Kind, base_size: u64, chain: &[Link]) -> ObjectId {
    let Some(Link::Insert(tip)) = chain.last() else {
        panic!("the chain must end in an insert");
    };
    let entries = u32::try_from(chain.len() + 1).unwrap();
    let mut pack = PACK_SIGNATURE.to_vec();
    pack.extend(FORMAT_VERSION.to_be_bytes());
    pack.extend(entries.to_be_bytes());

    let mut previous = pack.len() as u64;
    pack.extend(entry_header(pack_type(kind), base_size));
    pack.extend(compressed(io::repeat(0).take(base_size)));
    let mut size = base_size;
    for link in chain {
        let delta = delta(size, link);
        let offset = pack.len() as u64;
        pack.extend(entry_header(OFS_DELTA_TYPE, delta.len() as u64));
        pack.extend(base_distance(offset - previous));
        pack.extend(compressed(delta.as_slice()));
        size = match link {
            Link::Insert(bytes) => bytes.len() as u64,
            Link::Double => size * 2,
        };
        previous = offset;
    }
    let crc = crc32(&pack[usize::try_from(previous).unwrap()..]);
    let pack_checksum = checksum(&pack);
    pack.extend(pack_checksum.as_bytes());

    let tip_id = compute_hash(HashKind::Sha1, kind, tip).unwrap();
    let directory = objects.join("pack");
    fs::create_dir_all(&directory).unwrap();
    let name = format!("pack-{pack_checksum}");
    fs::write(directory.join(format!("{name}.pack")), &pack).unwrap();
    fs::write(
        directory.join(format!("{name}.idx")),
        index(tip_id, crc, previous, pack_checksum),
    )
    .unwrap();
    tip_id
}

fn pack_type(kind: Kind) -> u8 {
    match kind {
        Kind::Commit => COMMIT_TYPE,
        Kind::Tree => TREE_TYPE,
        Kind::Blob => BLOB_TYPE,
        Kind::Tag => TAG_TYPE,
    }
}

fn delta(base_size: u64, link: &Link) -> Vec<u8> {
    let mut delta = varint(base_size);
    match link {
        Link::Insert(bytes) => {
            delta.extend(varint(bytes.len() as u64));
            for chunk in bytes.chunks(MAX_INSERT) {
                delta.push(chunk.len() as u8);
                delta.extend(chunk);
            }
        }
        Link::Double => {
            delta.extend(varint(base_size * 2));
            for _ in 0..2 {
                copy(&mut delta, base_size);
            }
        }
    }
    delta
}

/// Copy instructions for the whole base, in pieces a copy can name.
fn copy(delta: &mut Vec<u8>, base_size: u64) {
    let mut start = 0;
    while start < base_size {
        let length = MAX_COPY.min(base_size - start);
        let mut flags = 0x80u8;
        let mut operands = Vec::new();
        for (bit, byte) in start.to_le_bytes()[..4].iter().enumerate() {
            if *byte != 0 {
                flags |= 1 << bit;
                operands.push(*byte);
            }
        }
        for (bit, byte) in length.to_le_bytes()[..3].iter().enumerate() {
            if *byte != 0 {
                flags |= 1 << (4 + bit);
                operands.push(*byte);
            }
        }
        delta.push(flags);
        delta.extend(operands);
        start += length;
    }
}

fn varint(mut value: u64) -> Vec<u8> {
    let mut bytes = Vec::new();
    loop {
        let byte = (value & 0x7f) as u8;
        value >>= 7;
        if value == 0 {
            bytes.push(byte);
            return bytes;
        }
        bytes.push(byte | 0x80);
    }
}

fn entry_header(kind: u8, mut size: u64) -> Vec<u8> {
    let mut first = (kind << 4) | (size & 0x0f) as u8;
    size >>= 4;
    let mut bytes = Vec::new();
    while size != 0 {
        bytes.push(first | 0x80);
        first = (size & 0x7f) as u8;
        size >>= 7;
    }
    bytes.push(first);
    bytes
}

fn base_distance(mut distance: u64) -> Vec<u8> {
    let mut bytes = vec![(distance & 0x7f) as u8];
    distance >>= 7;
    while distance != 0 {
        distance -= 1;
        bytes.insert(0, 0x80 | (distance & 0x7f) as u8);
        distance >>= 7;
    }
    bytes
}

/// `bytes` compressed as they stream, so a huge base is never held.
fn compressed(mut bytes: impl Read) -> Vec<u8> {
    let mut writer = deflate::Write::new(Vec::new(), Compression::BEST_SPEED);
    io::copy(&mut bytes, &mut writer).unwrap();
    writer.flush().unwrap();
    writer.into_inner()
}

fn checksum(bytes: &[u8]) -> ObjectId {
    let mut hash = hasher(HashKind::Sha1);
    hash.update(bytes);
    hash.try_finalize().unwrap()
}

fn index(id: ObjectId, crc: u32, offset: u64, pack_checksum: ObjectId) -> Vec<u8> {
    let mut index = INDEX_SIGNATURE.to_vec();
    index.extend(FORMAT_VERSION.to_be_bytes());
    let first = id.as_bytes()[0];
    for byte in 0..=u8::MAX {
        index.extend(u32::from(byte >= first).to_be_bytes());
    }
    index.extend(id.as_bytes());
    index.extend(crc.to_be_bytes());
    index.extend(u32::try_from(offset).unwrap().to_be_bytes());
    index.extend(pack_checksum.as_bytes());
    let index_checksum = checksum(&index);
    index.extend(index_checksum.as_bytes());
    index
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = !0u32;
    for byte in bytes {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xedb8_8320 & (crc & 1).wrapping_neg());
        }
    }
    !crc
}
