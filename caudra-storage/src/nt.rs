//! The NT file primitives that private files and anchored folders share:
//! one name opened relative to a directory handle with
//! `FILE_OPEN_REPARSE_POINT`, so no link is ever followed, and renames,
//! deletes and listings done on handles rather than paths.

#[cfg(test)]
use std::ffi::CStr;
use std::ffi::{OsStr, OsString};
use std::io;
use std::mem::{self, MaybeUninit};
use std::ops::ControlFlow;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
#[cfg(test)]
use std::path::{Path, PathBuf};
#[cfg(test)]
use std::process::Command;
use std::time::Duration;
use std::{iter, ptr, thread};
use windows_sys::Wdk::Foundation::OBJECT_ATTRIBUTES;
use windows_sys::Wdk::Storage::FileSystem::{
    FILE_DISPOSITION_DELETE, FILE_DISPOSITION_INFORMATION, FILE_DISPOSITION_INFORMATION_EX,
    FILE_DISPOSITION_POSIX_SEMANTICS, FILE_INFORMATION_CLASS, FILE_OPEN_REPARSE_POINT,
    FILE_RENAME_INFORMATION, FILE_RENAME_INFORMATION_0, FILE_SYNCHRONOUS_IO_NONALERT,
    FileDispositionInformation, FileDispositionInformationEx, NtCreateFile, NtSetInformationFile,
};
use windows_sys::Win32::Foundation::{
    ERROR_NO_MORE_FILES, LocalFree, OBJ_CASE_INSENSITIVE, STATUS_ACCESS_DENIED,
    STATUS_INVALID_INFO_CLASS, STATUS_INVALID_PARAMETER, STATUS_NOT_IMPLEMENTED,
    STATUS_NOT_SUPPORTED, STATUS_OBJECT_NAME_INVALID, STATUS_SHARING_VIOLATION, UNICODE_STRING,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::PSECURITY_DESCRIPTOR;
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_REPARSE_POINT,
    FILE_ATTRIBUTE_TAG_INFO, FILE_FULL_DIR_INFO, FILE_ID_INFO, FILE_INFO_BY_HANDLE_CLASS,
    FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_STANDARD_INFO,
    FileAttributeTagInfo, FileFullDirectoryInfo, FileFullDirectoryRestartInfo, FileIdInfo,
    FileStandardInfo, GetFileInformationByHandleEx, READ_CONTROL, SYNCHRONIZE,
};
use windows_sys::Win32::System::IO::{IO_STATUS_BLOCK, IO_STATUS_BLOCK_0};
#[cfg(test)]
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows_sys::core::NTSTATUS;

use crate::RENAME_ATTEMPTS;

pub(crate) const INSPECT: u32 = FILE_READ_ATTRIBUTES | READ_CONTROL | SYNCHRONIZE;
pub(crate) const SHARE_ALL: u32 = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;
pub(crate) const NO_FOLLOW: u32 = FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT;
/// Reparse tags with this bit redirect name lookup: symbolic links,
/// junctions and mount points. Others, such as cloud placeholders, do not.
const NAME_SURROGATE: u32 = 0x2000_0000;
const UNSUPPORTED_INFORMATION: [NTSTATUS; 4] = [
    STATUS_INVALID_PARAMETER,
    STATUS_INVALID_INFO_CLASS,
    STATUS_NOT_IMPLEMENTED,
    STATUS_NOT_SUPPORTED,
];
/// What a virus scanner holding the target open answers a rename with.
const TRANSIENT_DENIALS: [NTSTATUS; 2] = [STATUS_ACCESS_DENIED, STATUS_SHARING_VIOLATION];
const RESERVED_NAMES: [&str; 6] = ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"];
const NUMBERED_DEVICES: [&str; 2] = ["COM", "LPT"];
const DEVICE_DIGITS: &str = "0123456789¹²³";
const REFUSED_CHARACTERS: [char; 4] = [':', '/', '\\', '\0'];
const REFUSED_ENDINGS: [char; 2] = ['.', ' '];
const LISTING_BUFFER_BYTES: usize = 64 * 1024;
const MALFORMED_LISTING: &str = "a directory listing holds a malformed record";
/// 100-nanosecond intervals from 1601-01-01 to 1970-01-01.
const UNIX_EPOCH_INTERVALS: i64 = 116_444_736_000_000_000;
const INTERVALS_PER_MILLI: i64 = 10_000;
#[cfg(test)]
const NTDLL: &str = "ntdll.dll";
#[cfg(test)]
const WINE_VERSION_EXPORT: &CStr = c"wine_get_version";

pub(crate) struct Request {
    pub(crate) access: u32,
    pub(crate) share: u32,
    pub(crate) options: u32,
}

/// Whether Win32 reads `name` as the plain name it is: not a device, a
/// stream, or a name it trims.
pub(crate) fn plain_name(name: &OsStr) -> bool {
    let Some(name) = name.to_str() else {
        return false;
    };
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end_matches(' ');
    let numbered_device = NUMBERED_DEVICES.iter().any(|device| {
        stem.get(..device.len())
            .is_some_and(|start| start.eq_ignore_ascii_case(device))
            && stem.get(device.len()..).is_some_and(|number| {
                let mut digits = number.chars();
                digits
                    .next()
                    .is_some_and(|digit| DEVICE_DIGITS.contains(digit))
                    && digits.next().is_none()
            })
    });
    let reserved = RESERVED_NAMES
        .iter()
        .any(|reserved| stem.eq_ignore_ascii_case(reserved));
    !(name.is_empty()
        || name.contains(REFUSED_CHARACTERS)
        || name.ends_with(REFUSED_ENDINGS)
        || reserved
        || numbered_device)
}

pub(crate) fn open_handle(
    root: Option<&OwnedHandle>,
    name: &OsStr,
    request: &Request,
    disposition: u32,
    descriptor: Option<&Descriptor>,
) -> Result<OwnedHandle, NTSTATUS> {
    let mut wide: Vec<u16> = name.encode_wide().collect();
    let length =
        u16::try_from(mem::size_of_val(wide.as_slice())).map_err(|_| STATUS_OBJECT_NAME_INVALID)?;
    let object_name = UNICODE_STRING {
        Length: length,
        MaximumLength: length,
        Buffer: wide.as_mut_ptr(),
    };
    let attributes = OBJECT_ATTRIBUTES {
        Length: mem::size_of::<OBJECT_ATTRIBUTES>() as u32,
        RootDirectory: root.map_or(ptr::null_mut(), AsRawHandle::as_raw_handle),
        ObjectName: &object_name,
        Attributes: OBJ_CASE_INSENSITIVE,
        SecurityDescriptor: descriptor.map_or(ptr::null(), |descriptor| descriptor.0.cast()),
        SecurityQualityOfService: ptr::null(),
    };
    let mut handle = ptr::null_mut();
    let mut io_status = io_status_block();
    // SAFETY: every pointer refers to a local or to `root` and
    // `descriptor`, which outlive the call.
    let status = unsafe {
        NtCreateFile(
            &mut handle,
            request.access,
            &attributes,
            &mut io_status,
            ptr::null(),
            FILE_ATTRIBUTE_NORMAL,
            request.share,
            disposition,
            request.options,
            ptr::null(),
            0,
        )
    };
    if status < 0 {
        return Err(status);
    }
    // SAFETY: the handle was just opened, and nothing else owns it.
    Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
}

fn io_status_block() -> IO_STATUS_BLOCK {
    IO_STATUS_BLOCK {
        Anonymous: IO_STATUS_BLOCK_0 { Status: 0 },
        Information: 0,
    }
}

fn set_information<T: ?Sized>(
    handle: &impl AsRawHandle,
    information: &T,
    class: FILE_INFORMATION_CLASS,
) -> Result<(), NTSTATUS> {
    let length =
        u32::try_from(mem::size_of_val(information)).map_err(|_| STATUS_INVALID_PARAMETER)?;
    let mut io_status = io_status_block();
    // SAFETY: `information` holds the `length` bytes `class` reads.
    let status = unsafe {
        NtSetInformationFile(
            handle.as_raw_handle(),
            &mut io_status,
            ptr::from_ref(information).cast(),
            length,
            class,
        )
    };
    if status < 0 { Err(status) } else { Ok(()) }
}

/// Like `set_information`, falling back to `legacy` where the
/// filesystem does not know the extended class.
pub(crate) fn set_information_or<T: ?Sized, U: ?Sized>(
    handle: &impl AsRawHandle,
    extended: (&T, FILE_INFORMATION_CLASS),
    legacy: (&U, FILE_INFORMATION_CLASS),
) -> Result<(), NTSTATUS> {
    match set_information(handle, extended.0, extended.1) {
        Err(status) if UNSUPPORTED_INFORMATION.contains(&status) => {
            set_information(handle, legacy.0, legacy.1)
        }
        result => result,
    }
}

/// Removes the file `handle` is open on from its directory at once, even
/// while readers hold it open. Where the filesystem refuses POSIX semantics,
/// the plain disposition leaves the name delete-pending until the last
/// reader closes it, so creating the file again right away can fail.
pub(crate) fn dispose(handle: &impl AsRawHandle) -> Result<(), NTSTATUS> {
    set_information_or(
        handle,
        (
            &FILE_DISPOSITION_INFORMATION_EX {
                Flags: FILE_DISPOSITION_DELETE | FILE_DISPOSITION_POSIX_SEMANTICS,
            },
            FileDispositionInformationEx,
        ),
        (
            &FILE_DISPOSITION_INFORMATION { DeleteFile: 1 },
            FileDispositionInformation,
        ),
    )
}

/// A `FILE_RENAME_INFORMATION` naming `name` under `directory`, in a
/// buffer aligned for it.
pub(crate) fn rename_information(directory: &OwnedHandle, name: &[u16], flags: u32) -> Vec<u64> {
    let name_bytes = mem::size_of_val(name);
    let length = (mem::offset_of!(FILE_RENAME_INFORMATION, FileName) + name_bytes)
        .max(mem::size_of::<FILE_RENAME_INFORMATION>());
    let mut buffer = vec![0_u64; length.div_ceil(mem::size_of::<u64>())];
    let information = buffer.as_mut_ptr().cast::<FILE_RENAME_INFORMATION>();
    // SAFETY: the buffer is aligned for the header and long enough for
    // it and the name after it.
    unsafe {
        (&raw mut (*information).Anonymous).write(FILE_RENAME_INFORMATION_0 { Flags: flags });
        (&raw mut (*information).RootDirectory).write(directory.as_raw_handle());
        (&raw mut (*information).FileNameLength).write(name_bytes as u32);
        ptr::copy_nonoverlapping(
            name.as_ptr(),
            (&raw mut (*information).FileName).cast::<u16>(),
            name.len(),
        );
    }
    buffer
}

/// Retries `attempt` with Fibonacci backoff while a virus scanner holds
/// the file, as [`crate::durable_rename`] does.
pub(crate) fn retry_denied(
    mut attempt: impl FnMut() -> Result<(), NTSTATUS>,
) -> Result<(), NTSTATUS> {
    let (mut previous, mut delay) = (0, 1);
    for _ in 0..RENAME_ATTEMPTS {
        match attempt() {
            Err(status) if TRANSIENT_DENIALS.contains(&status) => {
                thread::sleep(Duration::from_millis(delay));
                (previous, delay) = (delay, previous + delay);
            }
            result => return result,
        }
    }
    attempt()
}

pub(crate) struct Descriptor(PSECURITY_DESCRIPTOR);

impl Descriptor {
    pub(crate) fn parse(text: &str) -> io::Result<Self> {
        let text: Vec<u16> = text.encode_utf16().chain(iter::once(0)).collect();
        let mut descriptor = ptr::null_mut();
        // SAFETY: the text ends in a zero; the descriptor is freed on drop.
        if unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                text.as_ptr(),
                SDDL_REVISION_1,
                &mut descriptor,
                ptr::null_mut(),
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(descriptor))
    }

    #[cfg(test)]
    pub(crate) fn as_ptr(&self) -> PSECURITY_DESCRIPTOR {
        self.0
    }
}

impl Drop for Descriptor {
    fn drop(&mut self) {
        // SAFETY: the descriptor the system allocated in `parse`.
        unsafe { LocalFree(self.0) };
    }
}

pub(crate) struct Facts {
    pub(crate) attributes: u32,
    reparse_tag: u32,
    pub(crate) links: u32,
    pub(crate) delete_pending: bool,
}

impl Facts {
    pub(crate) fn of(handle: &impl AsRawHandle) -> io::Result<Self> {
        let tag: FILE_ATTRIBUTE_TAG_INFO = file_information(handle, FileAttributeTagInfo)?;
        let standard: FILE_STANDARD_INFO = file_information(handle, FileStandardInfo)?;
        Ok(Self {
            attributes: tag.FileAttributes,
            reparse_tag: tag.ReparseTag,
            links: standard.NumberOfLinks,
            delete_pending: standard.DeletePending != 0,
        })
    }

    pub(crate) fn reparse_point(&self) -> bool {
        self.attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }

    pub(crate) fn redirects(&self) -> bool {
        self.reparse_point() && self.reparse_tag & NAME_SURROGATE != 0
    }

    pub(crate) fn directory(&self) -> bool {
        self.attributes & FILE_ATTRIBUTE_DIRECTORY != 0
    }

    /// Whether a writer replaced or removed the file since it was opened.
    pub(crate) fn replaced(&self) -> bool {
        self.links == 0 || self.delete_pending
    }
}

/// The ID of the file `handle` is open on, which names it within its volume across renames.
pub(crate) fn file_id(handle: &impl AsRawHandle) -> io::Result<u128> {
    let information: FILE_ID_INFO = file_information(handle, FileIdInfo)?;
    Ok(u128::from_le_bytes(information.FileId.Identifier))
}

fn file_information<T: FileInformation>(
    handle: &impl AsRawHandle,
    class: FILE_INFO_BY_HANDLE_CLASS,
) -> io::Result<T> {
    let mut information = MaybeUninit::<T>::uninit();
    // SAFETY: the buffer holds one `T`, which every caller pairs with the
    // class that fills it.
    if unsafe {
        GetFileInformationByHandleEx(
            handle.as_raw_handle(),
            class,
            information.as_mut_ptr().cast(),
            mem::size_of::<T>() as u32,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the call succeeded, so it filled the buffer.
    Ok(unsafe { information.assume_init() })
}

/// Plain data any bytes may fill.
trait FileInformation {}
impl FileInformation for FILE_ATTRIBUTE_TAG_INFO {}
impl FileInformation for FILE_STANDARD_INFO {}
impl FileInformation for FILE_ID_INFO {}

/// One name in a directory as a listing saw it.
#[derive(Debug)]
pub(crate) struct Entry {
    pub(crate) name: OsString,
    attributes: u32,
    pub(crate) size: u64,
    last_write: i64,
}

impl Entry {
    /// A directory itself, not a link or other reparse point to one.
    pub(crate) fn plain_directory(&self) -> bool {
        self.attributes & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT)
            == FILE_ATTRIBUTE_DIRECTORY
    }

    /// A file itself, not a link or other reparse point.
    pub(crate) fn plain_file(&self) -> bool {
        self.attributes & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT) == 0
    }

    /// Milliseconds since the Unix epoch of the last write.
    pub(crate) fn modified_ms(&self) -> i64 {
        self.last_write.saturating_sub(UNIX_EPOCH_INTERVALS) / INTERVALS_PER_MILLI
    }
}

/// What `GetFileInformationByHandleEx` lists into: aligned as the
/// directory information classes require.
#[repr(C, align(8))]
struct Listing([u8; LISTING_BUFFER_BYTES]);

/// Hands `visit` every name in the directory `handle` is open on, without
/// `.` and `..`, reading one buffer at a time, until it breaks. The handle
/// needs list access and synchronous I/O.
pub(crate) fn entries<B>(
    handle: &OwnedHandle,
    mut visit: impl FnMut(Entry) -> ControlFlow<B>,
) -> io::Result<ControlFlow<B>> {
    let mut buffer = Box::new(Listing([0; LISTING_BUFFER_BYTES]));
    let mut class = FileFullDirectoryRestartInfo;
    loop {
        // SAFETY: the buffer holds `LISTING_BUFFER_BYTES` bytes, aligned
        // for the entries the class writes.
        if unsafe {
            GetFileInformationByHandleEx(
                handle.as_raw_handle(),
                class,
                buffer.0.as_mut_ptr().cast(),
                LISTING_BUFFER_BYTES as u32,
            )
        } == 0
        {
            let error = io::Error::last_os_error();
            if error.raw_os_error() == Some(ERROR_NO_MORE_FILES as i32) {
                return Ok(ControlFlow::Continue(()));
            }
            return Err(error);
        }
        class = FileFullDirectoryInfo;
        if let ControlFlow::Break(stop) = parse_entries(&buffer.0, &mut visit)? {
            return Ok(ControlFlow::Break(stop));
        }
    }
}

fn malformed() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, MALFORMED_LISTING)
}

fn field<const N: usize>(record: &[u8], at: usize) -> io::Result<[u8; N]> {
    at.checked_add(N)
        .and_then(|end| record.get(at..end))
        .and_then(|bytes| bytes.try_into().ok())
        .ok_or_else(malformed)
}

/// Hands `visit` each `FILE_FULL_DIR_INFO` record chained in `buffer`,
/// without `.` and `..`, until it breaks. Refuses a record whose fixed
/// part or name runs past the buffer, a name of an odd byte length, and a
/// next record that does not start past the end of this one's name.
fn parse_entries<B>(
    buffer: &[u8],
    visit: &mut impl FnMut(Entry) -> ControlFlow<B>,
) -> io::Result<ControlFlow<B>> {
    let name_start = mem::offset_of!(FILE_FULL_DIR_INFO, FileName);
    let mut offset = 0;
    loop {
        let record = buffer.get(offset..).ok_or_else(malformed)?;
        let read_u32 = |at| field(record, at).map(u32::from_ne_bytes);
        let read_i64 = |at| field(record, at).map(i64::from_ne_bytes);
        let name_length = read_u32(mem::offset_of!(FILE_FULL_DIR_INFO, FileNameLength))? as usize;
        if !name_length.is_multiple_of(mem::size_of::<u16>()) {
            return Err(malformed());
        }
        let name_end = name_start.checked_add(name_length).ok_or_else(malformed)?;
        let name: Vec<u16> = record
            .get(name_start..name_end)
            .ok_or_else(malformed)?
            .as_chunks()
            .0
            .iter()
            .map(|unit| u16::from_ne_bytes(*unit))
            .collect();
        let next = read_u32(mem::offset_of!(FILE_FULL_DIR_INFO, NextEntryOffset))? as usize;
        let name = OsString::from_wide(&name);
        if name != "." && name != ".." {
            let entry = Entry {
                name,
                attributes: read_u32(mem::offset_of!(FILE_FULL_DIR_INFO, FileAttributes))?,
                size: u64::try_from(read_i64(mem::offset_of!(FILE_FULL_DIR_INFO, EndOfFile))?)
                    .unwrap_or(u64::MAX),
                last_write: read_i64(mem::offset_of!(FILE_FULL_DIR_INFO, LastWriteTime))?,
            };
            if let ControlFlow::Break(stop) = visit(entry) {
                return Ok(ControlFlow::Break(stop));
            }
        }
        if next == 0 {
            return Ok(ControlFlow::Continue(()));
        }
        if next < name_end {
            return Err(malformed());
        }
        offset = offset.checked_add(next).ok_or_else(malformed)?;
    }
}

/// Wine, which runs the tests on Linux, keeps no DACL of its own: it
/// derives one from the Unix mode, which drops entries for groups and
/// turns write access into write and delete. Its NT layer has no reparse
/// points, follows Unix symbolic links, and refuses to rename a file over
/// one that is open.
#[cfg(test)]
pub(crate) fn under_wine() -> bool {
    let ntdll: Vec<u16> = NTDLL.encode_utf16().chain(iter::once(0)).collect();
    // SAFETY: both names end in a zero, and ntdll is loaded in every process.
    unsafe {
        GetProcAddress(
            GetModuleHandleW(ntdll.as_ptr()),
            WINE_VERSION_EXPORT.as_ptr().cast(),
        )
    }
    .is_some()
}

/// A junction at `link` to `target`, both spelled with backslashes alone, since `cmd` reads what
/// follows a `/` as a switch.
#[cfg(test)]
pub(crate) fn junction(link: &Path, target: &Path) {
    let native = |path: &Path| path.components().collect::<PathBuf>();
    let created = Command::new("cmd")
        .arg("/C")
        .arg("mklink")
        .arg("/J")
        .arg(native(link))
        .arg(native(target))
        .output()
        .unwrap();
    assert!(created.status.success(), "{created:?}");
}

#[cfg(test)]
mod tests {
    use std::io::{self, ErrorKind};
    use std::mem;
    use std::ops::ControlFlow;

    use test_case::test_case;
    use windows_sys::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_DIRECTORY, FILE_FULL_DIR_INFO};

    use super::{Entry, MALFORMED_LISTING, parse_entries};

    const RECORD_ALIGNMENT: usize = 8;
    const NOTE: &str = "deploy.md";
    const NOTE_SIZE: i64 = 42;

    fn put(record: &mut [u8], at: usize, bytes: &[u8]) {
        record[at..at + bytes.len()].copy_from_slice(bytes);
    }

    /// One record named `name`, padded so the next one starts aligned.
    fn record(name: &str, attributes: u32, last: bool) -> Vec<u8> {
        let name: Vec<u8> = name.encode_utf16().flat_map(u16::to_ne_bytes).collect();
        let name_start = mem::offset_of!(FILE_FULL_DIR_INFO, FileName);
        let length = (name_start + name.len()).next_multiple_of(RECORD_ALIGNMENT);
        let mut record = vec![0; length];
        let next = if last { 0 } else { length as u32 };
        put(
            &mut record,
            mem::offset_of!(FILE_FULL_DIR_INFO, NextEntryOffset),
            &next.to_ne_bytes(),
        );
        put(
            &mut record,
            mem::offset_of!(FILE_FULL_DIR_INFO, EndOfFile),
            &NOTE_SIZE.to_ne_bytes(),
        );
        put(
            &mut record,
            mem::offset_of!(FILE_FULL_DIR_INFO, FileAttributes),
            &attributes.to_ne_bytes(),
        );
        put(
            &mut record,
            mem::offset_of!(FILE_FULL_DIR_INFO, FileNameLength),
            &(name.len() as u32).to_ne_bytes(),
        );
        put(&mut record, name_start, &name);
        record
    }

    fn listing() -> Vec<u8> {
        [
            record(".", FILE_ATTRIBUTE_DIRECTORY, false),
            record("ops", FILE_ATTRIBUTE_DIRECTORY, false),
            record(NOTE, 0, true),
        ]
        .concat()
    }

    fn listed(buffer: &[u8]) -> io::Result<Vec<Entry>> {
        let mut entries = Vec::new();
        let flow = parse_entries(buffer, &mut |entry| {
            entries.push(entry);
            ControlFlow::<()>::Continue(())
        })?;
        assert!(flow.is_continue());
        Ok(entries)
    }

    fn last_record(buffer: &[u8]) -> usize {
        buffer.len() - record(NOTE, 0, true).len()
    }

    fn with_u32(mut buffer: Vec<u8>, at: usize, value: u32) -> Vec<u8> {
        put(&mut buffer, at, &value.to_ne_bytes());
        buffer
    }

    fn truncated_fixed_part(mut buffer: Vec<u8>) -> Vec<u8> {
        buffer.truncate(last_record(&buffer) + mem::offset_of!(FILE_FULL_DIR_INFO, FileNameLength));
        buffer
    }

    fn name_past_the_end(buffer: Vec<u8>) -> Vec<u8> {
        let at = last_record(&buffer) + mem::offset_of!(FILE_FULL_DIR_INFO, FileNameLength);
        with_u32(buffer, at, u32::MAX - 1)
    }

    fn odd_name_length(buffer: Vec<u8>) -> Vec<u8> {
        with_u32(
            buffer,
            mem::offset_of!(FILE_FULL_DIR_INFO, FileNameLength),
            1,
        )
    }

    fn next_inside_this_record(buffer: Vec<u8>) -> Vec<u8> {
        with_u32(
            buffer,
            mem::offset_of!(FILE_FULL_DIR_INFO, NextEntryOffset),
            4,
        )
    }

    fn next_past_the_end(buffer: Vec<u8>) -> Vec<u8> {
        with_u32(
            buffer,
            mem::offset_of!(FILE_FULL_DIR_INFO, NextEntryOffset),
            u32::MAX,
        )
    }

    #[test]
    fn a_listing_yields_each_record_but_the_dot_entries() {
        let seen: Vec<_> = listed(&listing())
            .unwrap()
            .into_iter()
            .map(|entry| {
                (
                    entry.plain_directory(),
                    entry.plain_file(),
                    entry.size,
                    entry.name.into_string().unwrap(),
                )
            })
            .collect();
        assert_eq!(
            seen,
            [
                (true, false, NOTE_SIZE as u64, "ops".to_owned()),
                (false, true, NOTE_SIZE as u64, NOTE.to_owned()),
            ]
        );
    }

    #[test]
    fn a_visitor_that_breaks_stops_the_listing() {
        let mut seen = 0;
        let flow = parse_entries(&listing(), &mut |_| {
            seen += 1;
            ControlFlow::Break(seen)
        })
        .unwrap();
        assert_eq!(flow, ControlFlow::Break(1));
    }

    #[test_case(truncated_fixed_part; "truncated_fixed_part")]
    #[test_case(name_past_the_end; "name_past_the_end")]
    #[test_case(odd_name_length; "odd_name_length")]
    #[test_case(next_inside_this_record; "next_inside_this_record")]
    #[test_case(next_past_the_end; "next_past_the_end")]
    fn a_malformed_listing_is_refused(corrupt: fn(Vec<u8>) -> Vec<u8>) {
        let error = listed(&corrupt(listing())).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::InvalidData);
        assert_eq!(error.to_string(), MALFORMED_LISTING);
    }
}
