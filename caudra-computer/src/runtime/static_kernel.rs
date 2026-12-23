//! The guest kernel for a static executable, such as the Linux release builds. musl gives those no
//! `dlopen`, so the VMM asks [`krunfw_get_kernel`] for the image, which stays in the libkrunfw
//! file the user downloaded.

use std::ops::Range;

use object::read::elf::ElfFile64;
use object::{Endianness, Object as _, ObjectSegment as _, ObjectSymbol as _};

const IMAGE_SYMBOL: &[u8] = b"KERNEL_BUNDLE";
/// libkrunfw aligns the image for the largest page size a Linux host has.
const IMAGE_ALIGN: u64 = 64 * 1024;

/// Where the image lies in the libkrunfw file. libkrunfw stores it as a C string, whose closing
/// NUL is no part of the image.
fn find_image(library: &[u8]) -> Option<Range<usize>> {
    let elf = ElfFile64::<Endianness>::parse(library).ok()?;
    let symbol = elf
        .dynamic_symbols()
        .find(|symbol| symbol.name_bytes() == Ok(IMAGE_SYMBOL))?;
    let size = symbol.size().checked_sub(1).filter(|size| *size > 0)?;
    let start = elf.segments().find_map(|segment| {
        let (offset, stored) = segment.file_range();
        let within = symbol.address().checked_sub(segment.address())?;
        (within.checked_add(size)? <= stored).then_some(offset.checked_add(within)?)
    })?;
    if !start.is_multiple_of(IMAGE_ALIGN) || !size.is_multiple_of(IMAGE_ALIGN) {
        return None;
    }
    let start = usize::try_from(start).ok()?;
    let range = start..start.checked_add(usize::try_from(size).ok()?)?;
    library.get(range.clone()).map(|_| range)
}

#[cfg(target_env = "musl")]
pub use loader::krunfw_get_kernel;

#[cfg(target_env = "musl")]
#[allow(unsafe_code)]
mod loader {
    use std::ffi::{CStr, OsStr, c_char};
    use std::fs::File;
    use std::io;
    use std::os::unix::ffi::OsStrExt as _;
    use std::path::Path;
    use std::ptr::null_mut;
    use std::slice;

    use rustix::mm::{MapFlags, ProtFlags, mmap};

    use super::find_image;

    /// Where the pinned kernel is loaded and entered in guest memory.
    #[cfg(target_arch = "x86_64")]
    const LOAD: u64 = 0x100_0000;
    #[cfg(target_arch = "x86_64")]
    const ENTRY: u64 = 0x100_0123;
    #[cfg(target_arch = "aarch64")]
    const LOAD: u64 = 0x8000_0000;
    #[cfg(target_arch = "aarch64")]
    const ENTRY: u64 = LOAD;

    /// The VMM's `static-krunfw` callback. A null answer refuses the VM.
    ///
    /// # Safety
    ///
    /// `path` is null or a NUL-terminated string, and the other pointers are valid for writes.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn krunfw_get_kernel(
        path: *const c_char,
        guest_addr: *mut u64,
        entry_addr: *mut u64,
        size: *mut usize,
    ) -> *mut c_char {
        if path.is_null() {
            return null_mut();
        }
        // SAFETY: the caller passes a NUL-terminated string.
        let path = Path::new(OsStr::from_bytes(
            unsafe { CStr::from_ptr(path) }.to_bytes(),
        ));
        match map_image(path) {
            Ok(image) => {
                // SAFETY: the caller passes pointers it can write through.
                unsafe {
                    guest_addr.write(LOAD);
                    entry_addr.write(ENTRY);
                    size.write(image.len());
                }
                image.as_mut_ptr().cast()
            }
            Err(error) => {
                tracing::error!(path = %path.display(), %error, "cannot read the guest kernel");
                null_mut()
            }
        }
    }

    /// Maps the file privately for the rest of the process, as `dlopen` would: the guest may write
    /// to its kernel, and VMs share the pages they leave alone.
    fn map_image(path: &Path) -> io::Result<&'static mut [u8]> {
        let file = File::open(path)?;
        let length = usize::try_from(file.metadata()?.len()).map_err(io::Error::other)?;
        // SAFETY: the kernel picks an unused address. The mapping is never removed, and an
        // installed kernel is replaced by a rename, never changed in place.
        let library = unsafe {
            let start = mmap(
                null_mut(),
                length,
                ProtFlags::READ | ProtFlags::WRITE,
                MapFlags::PRIVATE,
                &file,
                0,
            )?;
            slice::from_raw_parts_mut(start.cast::<u8>(), length)
        };
        let image = find_image(library)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "not a libkrunfw build"))?;
        Ok(&mut library[image])
    }
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::{IMAGE_ALIGN, IMAGE_SYMBOL, find_image};

    const HEADER: u16 = 64;
    const PROGRAM_HEADER: u16 = 56;
    const SECTION_HEADER: u16 = 64;
    const SYMBOL: u64 = 24;
    const SYMBOLS_AT: u64 = 0x200;
    const NAMES_AT: u64 = 0x300;
    const SECTIONS_AT: u64 = 0x400;
    const LOADED_AT: u64 = 0x30_0000;
    const SIZE: u64 = 2 * IMAGE_ALIGN;

    /// A shared library whose one segment starts at `offset` and holds only the named image.
    fn library(name: &[u8], offset: u64, symbol_size: u64) -> Vec<u8> {
        let mut file = vec![0; (offset + SIZE + 1) as usize];
        let mut put = |at: u64, fields: &[&[u8]]| {
            let bytes = fields.concat();
            file[at as usize..][..bytes.len()].copy_from_slice(&bytes);
        };
        let [half, word, long] = [
            |n: u64| (n as u16).to_le_bytes().to_vec(),
            |n: u64| (n as u32).to_le_bytes().to_vec(),
            |n: u64| n.to_le_bytes().to_vec(),
        ];
        put(0, &[b"\x7fELF\x02\x01\x01"]);
        put(16, &[&half(3), &half(62), &word(1), &long(0)]);
        put(32, &[&long(HEADER.into()), &long(SECTIONS_AT), &word(0)]);
        put(
            52,
            &[HEADER, PROGRAM_HEADER, 1, SECTION_HEADER, 3, 2]
                .map(u16::to_le_bytes)
                .each_ref()
                .map(|b| &b[..]),
        );
        put(
            HEADER.into(),
            &[
                &word(1),
                &word(6),
                &long(offset),
                &long(LOADED_AT),
                &long(LOADED_AT),
            ],
        );
        put(
            u64::from(HEADER) + 32,
            &[&long(SIZE + 1), &long(SIZE + 1), &long(IMAGE_ALIGN)],
        );
        put(
            SYMBOLS_AT + SYMBOL,
            &[
                &word(1),
                &[0x11, 0],
                &half(1),
                &long(LOADED_AT),
                &long(symbol_size),
            ],
        );
        put(NAMES_AT + 1, &[name]);
        let sections = [
            (11, SYMBOLS_AT, 2 * SYMBOL, 2, SYMBOL),
            (3, NAMES_AT, 0x40, 0, 0),
        ];
        for (index, (kind, at, size, link, entry)) in (1..).zip(sections) {
            put(
                SECTIONS_AT + index * u64::from(SECTION_HEADER),
                &[
                    &word(0),
                    &word(kind),
                    &long(0),
                    &long(0),
                    &long(at),
                    &long(size),
                    &word(link),
                    &word(1),
                    &long(8),
                    &long(entry),
                ],
            );
        }
        file
    }

    #[test_case(IMAGE_ALIGN; "one page before it")]
    #[test_case(3 * IMAGE_ALIGN; "three pages before it")]
    fn finds_the_image_without_its_closing_nul(offset: u64) {
        let start = offset as usize;
        assert_eq!(
            find_image(&library(IMAGE_SYMBOL, offset, SIZE + 1)),
            Some(start..start + SIZE as usize)
        );
    }

    #[test_case(library(b"OTHER", IMAGE_ALIGN, SIZE + 1); "no image")]
    #[test_case(library(IMAGE_SYMBOL, IMAGE_ALIGN + 4096, SIZE + 1); "unaligned image")]
    #[test_case(library(IMAGE_SYMBOL, IMAGE_ALIGN, SIZE); "partial page")]
    #[test_case(library(IMAGE_SYMBOL, IMAGE_ALIGN, SIZE + IMAGE_ALIGN + 1); "larger than its segment")]
    #[test_case(library(IMAGE_SYMBOL, IMAGE_ALIGN, 0); "empty image")]
    #[test_case(b"not a library".to_vec(); "not a library")]
    fn refuses_a_file_without_a_whole_image(library: Vec<u8>) {
        assert_eq!(find_image(&library), None);
    }
}
