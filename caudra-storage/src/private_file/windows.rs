//! Every open is one name relative to a directory handle this walk holds,
//! made by `NtCreateFile` with `FILE_OPEN_REPARSE_POINT`, so no link is ever
//! followed and no path is resolved again after it was checked. The walk
//! keeps every directory on the path open without `FILE_SHARE_DELETE`, so
//! none of them can be renamed or removed until the operation ends.
//!
//! As on Unix, every process running as the same user is trusted, including
//! ones at a lower integrity level, and files get the default (medium) label.
//!
//! A drive letter that `subst` or a mapped network drive points elsewhere
//! hides the folders above its target, so the walk asks Windows where the
//! drive's root really is and walks from that root instead. UNC paths are
//! checked from the share root down; what the server keeps above the share,
//! or where a DFS link leads, is out of reach.

#[cfg(test)]
use super::AFTER_OPEN;
use super::{PrivateFileError, REPLACED_SETTLE, now};
use crate::RENAME_ATTEMPTS;
use std::ffi::{OsStr, OsString};
use std::fs::{File, TryLockError};
use std::io::{self, Read, Write};
use std::mem::{self, MaybeUninit};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Component, Path, PathBuf, Prefix};
use std::time::Duration;
use std::{iter, ptr, slice, thread};
use windows_sys::Wdk::Foundation::OBJECT_ATTRIBUTES;
use windows_sys::Wdk::Storage::FileSystem::{
    FILE_CREATE, FILE_DIRECTORY_FILE, FILE_DISPOSITION_DELETE, FILE_DISPOSITION_INFORMATION,
    FILE_DISPOSITION_INFORMATION_EX, FILE_DISPOSITION_POSIX_SEMANTICS, FILE_INFORMATION_CLASS,
    FILE_NON_DIRECTORY_FILE, FILE_OPEN, FILE_OPEN_IF, FILE_OPEN_REPARSE_POINT,
    FILE_RENAME_INFORMATION, FILE_RENAME_INFORMATION_0, FILE_RENAME_POSIX_SEMANTICS,
    FILE_RENAME_REPLACE_IF_EXISTS, FILE_SYNCHRONOUS_IO_NONALERT, FileDispositionInformation,
    FileDispositionInformationEx, FileRenameInformation, FileRenameInformationEx, NtCreateFile,
    NtSetInformationFile,
};
use windows_sys::Win32::Foundation::{
    ERROR_SUCCESS, GENERIC_ALL, GENERIC_EXECUTE, GENERIC_READ, GENERIC_WRITE, LocalFree,
    OBJ_CASE_INSENSITIVE, RtlNtStatusToDosError, STATUS_ACCESS_DENIED, STATUS_FILE_IS_A_DIRECTORY,
    STATUS_INVALID_INFO_CLASS, STATUS_INVALID_PARAMETER, STATUS_NOT_A_DIRECTORY,
    STATUS_NOT_IMPLEMENTED, STATUS_NOT_SUPPORTED, STATUS_OBJECT_NAME_INVALID,
    STATUS_OBJECT_NAME_NOT_FOUND, STATUS_REPARSE_POINT_ENCOUNTERED, STATUS_SHARING_VIOLATION,
    STATUS_STOPPED_ON_SYMLINK, UNICODE_STRING,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, GetSecurityInfo, SDDL_REVISION_1,
    SE_FILE_OBJECT,
};
use windows_sys::Win32::Security::{
    ACL, DACL_SECURITY_INFORMATION, GetLengthSid, GetTokenInformation, INHERIT_ONLY_ACE,
    OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID, TOKEN_INFORMATION_CLASS, TOKEN_OWNER,
    TOKEN_QUERY, TOKEN_USER, TokenOwner, TokenUser,
};
use windows_sys::Win32::Storage::FileSystem::{
    DELETE, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_REPARSE_POINT,
    FILE_ATTRIBUTE_TAG_INFO, FILE_DELETE_CHILD, FILE_EXECUTE, FILE_INFO_BY_HANDLE_CLASS,
    FILE_LIST_DIRECTORY, FILE_NAME_NORMALIZED, FILE_READ_ATTRIBUTES, FILE_READ_DATA, FILE_READ_EA,
    FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_STANDARD_INFO, FILE_TRAVERSE,
    FILE_WRITE_DATA, FileAttributeTagInfo, FileStandardInfo, GetFileInformationByHandleEx,
    GetFinalPathNameByHandleW, READ_CONTROL, SYNCHRONIZE, VOLUME_NAME_DOS, WRITE_DAC, WRITE_OWNER,
};
use windows_sys::Win32::System::IO::{IO_STATUS_BLOCK, IO_STATUS_BLOCK_0};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows_sys::core::NTSTATUS;

const SID_REVISION: u8 = 1;
const SID_HEADER_BYTES: usize = 8;
const SUBAUTHORITY_BYTES: usize = 4;
const NT_AUTHORITY: [u8; 6] = [0, 0, 0, 0, 0, 5];
const LOCAL_SYSTEM: &[u32] = &[18];
const ADMINISTRATORS: &[u32] = &[32, 544];
const TRUSTED_INSTALLER: &[u32] = &[
    80,
    956_008_885,
    3_418_522_649,
    1_831_038_044,
    1_853_292_631,
    2_271_478_464,
];
const ACL_HEADER_BYTES: usize = 8;
const ACL_REVISIONS: [u8; 2] = [2, 4];
const ACE_HEADER_BYTES: usize = 4;
const ACE_SID_OFFSET: usize = 8;
const ACCESS_ALLOWED_ACE: u8 = 0;
const ACCESS_ALLOWED_CALLBACK_ACE: u8 = 9;
/// Entry types that grant nothing: deny entries (1, 6, 10, 12), audit and
/// alarm entries (2, 3, 7, 8, 13 to 16), and the mandatory label, resource
/// attribute, scoped policy, process trust label and access filter entries
/// (17 to 21), which can only narrow what the allow entries grant.
const NON_GRANTING_ACES: [u8; 17] = [1, 2, 3, 6, 7, 8, 10, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21];
/// What an ACE this walk cannot read is taken to grant.
const ANY_ACCESS: u32 = u32::MAX;
const FINAL_PATH_CAPACITY: usize = 260;
const READ_ONLY: u32 = READ_CONTROL
    | SYNCHRONIZE
    | FILE_READ_DATA
    | FILE_READ_EA
    | FILE_EXECUTE
    | FILE_READ_ATTRIBUTES
    | GENERIC_READ
    | GENERIC_EXECUTE;
/// What lets another account rename, remove or re-permission a directory
/// above the file. Adding entries is allowed, as a sticky directory
/// allows it on Unix, so `C:\` and `C:\Users` pass.
const ANCESTOR_TAMPERING: u32 =
    DELETE | FILE_DELETE_CHILD | WRITE_DAC | WRITE_OWNER | GENERIC_WRITE | GENERIC_ALL;
/// Reparse tags with this bit redirect name lookup: symbolic links,
/// junctions and mount points. Others, such as cloud placeholders, do not.
const NAME_SURROGATE: u32 = 0x2000_0000;
const INSPECT: u32 = FILE_READ_ATTRIBUTES | READ_CONTROL | SYNCHRONIZE;
const SHARE_ALL: u32 = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;
const NO_FOLLOW: u32 = FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT;
/// Holding list access with no delete sharing is what stops another
/// process opening the directory to rename it: a handle with no data
/// access records no share mode.
const DIRECTORY: Request = Request {
    access: FILE_LIST_DIRECTORY | FILE_TRAVERSE | INSPECT,
    share: FILE_SHARE_READ | FILE_SHARE_WRITE,
    options: FILE_DIRECTORY_FILE | NO_FOLLOW,
};
const READ: Request = Request {
    access: FILE_READ_DATA | INSPECT,
    share: SHARE_ALL,
    options: NO_FOLLOW,
};
const LOCK: Request = Request {
    access: FILE_READ_DATA | FILE_WRITE_DATA | INSPECT,
    share: SHARE_ALL,
    options: NO_FOLLOW,
};
const TEMPORARY: Request = Request {
    access: FILE_WRITE_DATA | DELETE | INSPECT,
    share: SHARE_ALL,
    options: FILE_NON_DIRECTORY_FILE | NO_FOLLOW,
};
const REMOVE: Request = Request {
    access: DELETE | INSPECT,
    share: SHARE_ALL,
    options: NO_FOLLOW,
};
const FILE_INHERITANCE: &str = "";
const DIRECTORY_INHERITANCE: &str = "OICI";
const NT_DOS_DEVICES: &str = r"\??\";
const NT_UNC: &str = r"\??\UNC\";
const SEPARATOR: &str = r"\";
const RESERVED_NAMES: [&str; 6] = ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"];
const NUMBERED_DEVICES: [&str; 2] = ["COM", "LPT"];
const DEVICE_DIGITS: &str = "0123456789¹²³";
const REFUSED_CHARACTERS: [char; 4] = [':', '/', '\\', '\0'];
const REFUSED_ENDINGS: [char; 2] = ['.', ' '];
const UNSUPPORTED_INFORMATION: [NTSTATUS; 4] = [
    STATUS_INVALID_PARAMETER,
    STATUS_INVALID_INFO_CLASS,
    STATUS_NOT_IMPLEMENTED,
    STATUS_NOT_SUPPORTED,
];
/// What a virus scanner holding the target open answers a rename with.
const TRANSIENT_DENIALS: [NTSTATUS; 2] = [STATUS_ACCESS_DENIED, STATUS_SHARING_VIOLATION];

struct Request {
    access: u32,
    share: u32,
    options: u32,
}

/// The root of `path` as an NT path, that root as `path` spells it, and
/// the names below it. Refuses what Win32 would read as something else
/// than a plain name: a device, a stream, or a name it trims.
pub(super) fn split(path: &Path) -> Result<(OsString, PathBuf, Vec<&OsStr>), PrivateFileError> {
    let mut components = path.components();
    let (Some(Component::Prefix(prefix)), Some(Component::RootDir)) =
        (components.next(), components.next())
    else {
        return Err(PrivateFileError::UnsafePath);
    };
    let root = match prefix.kind() {
        Prefix::Disk(drive) | Prefix::VerbatimDisk(drive) if drive.is_ascii_alphabetic() => {
            OsString::from(format!("{NT_DOS_DEVICES}{}:{SEPARATOR}", char::from(drive)))
        }
        Prefix::UNC(server, share) | Prefix::VerbatimUNC(server, share) => {
            check_name(server)?;
            check_name(share)?;
            let mut root = OsString::from(NT_UNC);
            for part in [server, share] {
                root.push(part);
                root.push(SEPARATOR);
            }
            root
        }
        _ => return Err(PrivateFileError::UnsafePath),
    };
    let mut walked = PathBuf::from(prefix.as_os_str());
    walked.push(Component::RootDir);
    let names = components
        .map(|component| match component {
            Component::Normal(name) => check_name(name).map(|()| name),
            _ => Err(PrivateFileError::UnsafePath),
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok((root, walked, names))
}

fn check_name(name: &OsStr) -> Result<(), PrivateFileError> {
    let name = name.to_str().ok_or(PrivateFileError::UnsafePath)?;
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
    if name.is_empty()
        || name.contains(REFUSED_CHARACTERS)
        || name.ends_with(REFUSED_ENDINGS)
        || reserved
        || numbered_device
    {
        return Err(PrivateFileError::UnsafePath);
    }
    Ok(())
}

fn status_error(status: NTSTATUS) -> PrivateFileError {
    match status {
        STATUS_NOT_A_DIRECTORY | STATUS_STOPPED_ON_SYMLINK | STATUS_REPARSE_POINT_ENCOUNTERED => {
            PrivateFileError::UnsafePath
        }
        STATUS_FILE_IS_A_DIRECTORY => PrivateFileError::NotRegular,
        // SAFETY: a pure lookup with no pointers.
        _ => io::Error::from_raw_os_error(unsafe { RtlNtStatusToDosError(status) } as i32).into(),
    }
}

fn open_handle(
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
fn set_information_or<T: ?Sized, U: ?Sized>(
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
fn dispose(handle: &impl AsRawHandle) -> Result<(), NTSTATUS> {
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
fn rename_information(directory: &OwnedHandle, name: &[u16], flags: u32) -> Vec<u64> {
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
fn retry_denied(mut attempt: impl FnMut() -> Result<(), NTSTATUS>) -> Result<(), NTSTATUS> {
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

fn is_nt_sid(sid: &[u8], subauthorities: &[u32]) -> bool {
    sid.len() == SID_HEADER_BYTES + SUBAUTHORITY_BYTES * subauthorities.len()
        && sid[0] == SID_REVISION
        && usize::from(sid[1]) == subauthorities.len()
        && sid[2..SID_HEADER_BYTES] == NT_AUTHORITY
        && sid_subauthorities(sid).eq(subauthorities.iter().copied())
}

fn sid_subauthorities(sid: &[u8]) -> impl Iterator<Item = u32> {
    sid[SID_HEADER_BYTES..]
        .as_chunks::<SUBAUTHORITY_BYTES>()
        .0
        .iter()
        .map(|&part| u32::from_le_bytes(part))
}

/// The SID at the start of `bytes`, if they hold a whole one.
fn leading_sid(bytes: &[u8]) -> Option<&[u8]> {
    let subauthorities = usize::from(*bytes.get(1)?);
    bytes.get(..SID_HEADER_BYTES + SUBAUTHORITY_BYTES * subauthorities)
}

pub(super) fn sid_string(sid: &[u8]) -> String {
    let authority = sid[2..SID_HEADER_BYTES]
        .iter()
        .fold(0_u64, |authority, &byte| authority << 8 | u64::from(byte));
    let authority = if authority >> u32::BITS == 0 {
        authority.to_string()
    } else {
        format!("0x{authority:012X}")
    };
    sid_subauthorities(sid).fold(format!("S-{}-{authority}", sid[0]), |text, part| {
        format!("{text}-{part}")
    })
}

/// The union of the access that allow entries applying to the object
/// itself grant SIDs `trusted` refuses. An entry this cannot read, of a
/// type it does not know, or that grants by object type, and an ACL whose
/// header does not match its bytes, count as granting everything.
pub(super) fn untrusted_access(dacl: &[u8], trusted: impl Fn(&[u8]) -> bool) -> u32 {
    let Some(
        &[
            revision,
            _,
            size_low,
            size_high,
            count_low,
            count_high,
            _,
            _,
        ],
    ) = dacl.get(..ACL_HEADER_BYTES)
    else {
        return ANY_ACCESS;
    };
    let size = usize::from(u16::from_le_bytes([size_low, size_high]));
    let Some(mut rest) = dacl
        .get(ACL_HEADER_BYTES..size)
        .filter(|_| ACL_REVISIONS.contains(&revision))
    else {
        return ANY_ACCESS;
    };
    let mut granted = 0;
    for _ in 0..u16::from_le_bytes([count_low, count_high]) {
        let Some(&[kind, flags, low, high]) = rest.get(..ACE_HEADER_BYTES) else {
            return ANY_ACCESS;
        };
        let size = usize::from(u16::from_le_bytes([low, high]));
        let Some(ace) = rest.get(..size).filter(|_| size >= ACE_HEADER_BYTES) else {
            return ANY_ACCESS;
        };
        rest = &rest[size..];
        if u32::from(flags) & INHERIT_ONLY_ACE != 0 || NON_GRANTING_ACES.contains(&kind) {
            continue;
        }
        if !matches!(kind, ACCESS_ALLOWED_ACE | ACCESS_ALLOWED_CALLBACK_ACE) {
            return ANY_ACCESS;
        }
        let mask = ace
            .get(ACE_HEADER_BYTES..ACE_SID_OFFSET)
            .map(|mask| u32::from_le_bytes([mask[0], mask[1], mask[2], mask[3]]));
        match (mask, ace.get(ACE_SID_OFFSET..).and_then(leading_sid)) {
            (Some(mask), Some(sid)) if !trusted(sid) => granted |= mask,
            (Some(_), Some(_)) => {}
            _ => return ANY_ACCESS,
        }
    }
    granted
}

/// Where `handle` is open, as Windows names it with its drive letter, or as
/// a UNC path.
fn final_path(handle: &impl AsRawHandle) -> io::Result<PathBuf> {
    let mut buffer = vec![0_u16; FINAL_PATH_CAPACITY];
    loop {
        // SAFETY: the buffer holds `buffer.len()` units.
        let length = unsafe {
            GetFinalPathNameByHandleW(
                handle.as_raw_handle(),
                buffer.as_mut_ptr(),
                buffer.len() as u32,
                VOLUME_NAME_DOS | FILE_NAME_NORMALIZED,
            )
        } as usize;
        match length {
            0 => return Err(io::Error::last_os_error()),
            length if length < buffer.len() => {
                buffer.truncate(length);
                return Ok(OsString::from_wide(&buffer).into());
            }
            length => buffer.resize(length, 0),
        }
    }
}

/// The account this process runs as, and the owner Windows gives what
/// it creates: the same account, or Administrators in an elevated
/// administrator's process.
pub(super) struct Identity {
    pub(super) user: Vec<u8>,
    default_owner: Vec<u8>,
}

impl Identity {
    pub(super) fn current() -> Result<Self, PrivateFileError> {
        let mut token = ptr::null_mut();
        // SAFETY: the pseudo-handle of this process, never closed; the
        // token handle is ours.
        if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
            return Err(io::Error::last_os_error().into());
        }
        // SAFETY: the token was just opened, and nothing else owns it.
        let token = unsafe { OwnedHandle::from_raw_handle(token) };
        let user = token_information(&token, TokenUser)?;
        let owner = token_information(&token, TokenOwner)?;
        // SAFETY: each buffer holds the structure its class names, whose
        // SID points into the same buffer.
        Ok(unsafe {
            Self {
                user: sid_bytes((*user.as_ptr().cast::<TOKEN_USER>()).User.Sid).to_vec(),
                default_owner: sid_bytes((*owner.as_ptr().cast::<TOKEN_OWNER>()).Owner).to_vec(),
            }
        })
    }

    fn owns(&self, sid: &[u8]) -> bool {
        sid == self.user || sid == self.default_owner
    }

    pub(super) fn trusts(&self, sid: &[u8], ancestor: bool) -> bool {
        sid == self.user
            || is_nt_sid(sid, LOCAL_SYSTEM)
            || is_nt_sid(sid, ADMINISTRATORS)
            || (ancestor && is_nt_sid(sid, TRUSTED_INSTALLER))
    }
}

fn token_information(token: &OwnedHandle, class: TOKEN_INFORMATION_CLASS) -> io::Result<Vec<u64>> {
    let mut length = 0;
    // SAFETY: asks only how long the information is.
    unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            class,
            ptr::null_mut(),
            0,
            &mut length,
        )
    };
    let mut buffer = vec![0_u64; (length as usize).div_ceil(mem::size_of::<u64>())];
    // SAFETY: `buffer` holds `length` bytes, aligned for every class.
    if unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            class,
            buffer.as_mut_ptr().cast(),
            length,
            &mut length,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(buffer)
}

/// # Safety
///
/// `sid` is null or points at a valid SID that outlives `'a`.
unsafe fn sid_bytes<'a>(sid: PSID) -> &'a [u8] {
    if sid.is_null() {
        return &[];
    }
    // SAFETY: the caller's.
    unsafe { slice::from_raw_parts(sid.cast::<u8>(), GetLengthSid(sid) as usize) }
}

pub(super) struct Descriptor(PSECURITY_DESCRIPTOR);

impl Descriptor {
    pub(super) fn parse(text: &str) -> io::Result<Self> {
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

    /// Owned by `user`, with access for it, the system and
    /// administrators alone, and nothing inherited from the parent.
    fn owner_only(user: &[u8], inheritance: &str) -> io::Result<Self> {
        let user = sid_string(user);
        Self::parse(&format!(
            "O:{user}D:P(A;{inheritance};FA;;;{user})(A;{inheritance};FA;;;SY)(A;{inheritance};FA;;;BA)"
        ))
    }

    #[cfg(test)]
    pub(super) fn as_ptr(&self) -> PSECURITY_DESCRIPTOR {
        self.0
    }
}

impl Drop for Descriptor {
    fn drop(&mut self) {
        // SAFETY: the descriptor the system allocated in `parse`.
        unsafe { LocalFree(self.0) };
    }
}

pub(super) struct Security {
    descriptor: PSECURITY_DESCRIPTOR,
    owner: PSID,
    dacl: *mut ACL,
}

impl Security {
    pub(super) fn of(handle: &impl AsRawHandle) -> io::Result<Self> {
        let (mut owner, mut dacl, mut descriptor) =
            (ptr::null_mut(), ptr::null_mut(), ptr::null_mut());
        // SAFETY: `handle` is open with READ_CONTROL; the owner and DACL
        // point into the descriptor, which is freed on drop.
        let status = unsafe {
            GetSecurityInfo(
                handle.as_raw_handle(),
                SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
                &mut owner,
                ptr::null_mut(),
                &mut dacl,
                ptr::null_mut(),
                &mut descriptor,
            )
        };
        if status != ERROR_SUCCESS {
            return Err(io::Error::from_raw_os_error(status as i32));
        }
        Ok(Self {
            descriptor,
            owner,
            dacl,
        })
    }

    pub(super) fn owner(&self) -> &[u8] {
        // SAFETY: the owner lives in the descriptor `self` holds.
        unsafe { sid_bytes(self.owner) }
    }

    /// `None` for a null DACL, which grants everyone everything.
    pub(super) fn dacl(&self) -> Option<&[u8]> {
        // SAFETY: a non-null DACL lives in the descriptor `self` holds
        // and is `AclSize` bytes long.
        (!self.dacl.is_null()).then(|| unsafe {
            slice::from_raw_parts(self.dacl.cast::<u8>(), usize::from((*self.dacl).AclSize))
        })
    }

    /// Whether `identity` owns the object and no other account holds
    /// access beyond `permitted`.
    fn private(
        &self,
        identity: &Identity,
        owner_trusted: bool,
        ancestor: bool,
        permitted: u32,
    ) -> bool {
        owner_trusted
            && self.dacl().is_some_and(|dacl| {
                untrusted_access(dacl, |sid| identity.trusts(sid, ancestor)) & !permitted == 0
            })
    }
}

impl Drop for Security {
    fn drop(&mut self) {
        // SAFETY: the descriptor the system allocated in `of`.
        unsafe { LocalFree(self.descriptor) };
    }
}

struct Facts {
    attributes: u32,
    reparse_tag: u32,
    links: u32,
    delete_pending: bool,
}

impl Facts {
    fn of(handle: &impl AsRawHandle) -> io::Result<Self> {
        let tag: FILE_ATTRIBUTE_TAG_INFO = file_information(handle, FileAttributeTagInfo)?;
        let standard: FILE_STANDARD_INFO = file_information(handle, FileStandardInfo)?;
        Ok(Self {
            attributes: tag.FileAttributes,
            reparse_tag: tag.ReparseTag,
            links: standard.NumberOfLinks,
            delete_pending: standard.DeletePending != 0,
        })
    }

    fn reparse_point(&self) -> bool {
        self.attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }

    fn redirects(&self) -> bool {
        self.reparse_point() && self.reparse_tag & NAME_SURROGATE != 0
    }

    /// Whether a writer replaced or removed the file since it was opened.
    fn replaced(&self) -> bool {
        self.links == 0 || self.delete_pending
    }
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

fn validate_directory(
    handle: &OwnedHandle,
    path: &Path,
    leaf: bool,
    identity: &Identity,
) -> Result<(), PrivateFileError> {
    if Facts::of(handle)?.redirects() {
        return Err(PrivateFileError::UnsafePath);
    }
    let security = Security::of(handle)?;
    let owner = security.owner();
    let (owner_trusted, permitted) = if leaf {
        (identity.owns(owner), READ_ONLY)
    } else {
        (
            identity.owns(owner) || identity.trusts(owner, true),
            !ANCESTOR_TAMPERING,
        )
    };
    if !security.private(identity, owner_trusted, !leaf, permitted) {
        return Err(PrivateFileError::DirectoryAccess {
            path: path.to_path_buf(),
        });
    }
    Ok(())
}

/// `path` is the validated parent directory, kept so a refusal can name
/// the file it is about. `_ancestors` pins every directory above it.
pub(super) struct Directory {
    handle: OwnedHandle,
    _ancestors: Vec<OwnedHandle>,
    path: PathBuf,
    name: OsString,
    public_read: bool,
    identity: Identity,
}

impl Directory {
    pub(super) fn open(
        path: &Path,
        create: bool,
        public_read: bool,
    ) -> Result<Option<Self>, PrivateFileError> {
        let (root, walked, names) = split(path)?;
        let (name, parents) = names.split_last().ok_or(PrivateFileError::UnsafePath)?;
        let identity = Identity::current()?;
        let drive = open_handle(None, &root, &DIRECTORY, FILE_OPEN, None).map_err(status_error)?;
        let backing = final_path(&drive)?;
        let (backing_root, backing_walked, backing_names) = split(&backing)?;
        let (mut directory, mut walked, parents) =
            if backing_names.is_empty() && backing_root.eq_ignore_ascii_case(&root) {
                (drive, walked, parents.to_vec())
            } else {
                (
                    open_handle(None, &backing_root, &DIRECTORY, FILE_OPEN, None)
                        .map_err(status_error)?,
                    backing_walked,
                    backing_names
                        .into_iter()
                        .chain(parents.iter().copied())
                        .collect(),
                )
            };
        let mut ancestors = Vec::with_capacity(parents.len());
        let mut descriptor = None;
        for parent in &parents {
            validate_directory(&directory, &walked, false, &identity)?;
            let child = match open_handle(Some(&directory), parent, &DIRECTORY, FILE_OPEN, None) {
                Ok(child) => child,
                Err(STATUS_OBJECT_NAME_NOT_FOUND) if create => {
                    if descriptor.is_none() {
                        descriptor = Some(Descriptor::owner_only(
                            &identity.user,
                            DIRECTORY_INHERITANCE,
                        )?);
                    }
                    open_handle(
                        Some(&directory),
                        parent,
                        &DIRECTORY,
                        FILE_OPEN_IF,
                        descriptor.as_ref(),
                    )
                    .map_err(status_error)?
                }
                Err(STATUS_OBJECT_NAME_NOT_FOUND) => return Ok(None),
                Err(status) => return Err(status_error(status)),
            };
            ancestors.push(mem::replace(&mut directory, child));
            walked.push(parent);
        }
        validate_directory(&directory, &walked, true, &identity)?;
        Ok(Some(Self {
            handle: directory,
            _ancestors: ancestors,
            path: walked,
            name: (*name).to_owned(),
            public_read,
            identity,
        }))
    }

    fn open_file(
        &self,
        name: &OsStr,
        request: &Request,
        disposition: u32,
    ) -> Result<Option<File>, PrivateFileError> {
        let descriptor = (disposition != FILE_OPEN)
            .then(|| Descriptor::owner_only(&self.identity.user, FILE_INHERITANCE))
            .transpose()?;
        let settled_by = now() + REPLACED_SETTLE;
        loop {
            let opened_at = now();
            let file = match open_handle(
                Some(&self.handle),
                name,
                request,
                disposition,
                descriptor.as_ref(),
            ) {
                Ok(handle) => File::from(handle),
                Err(STATUS_OBJECT_NAME_NOT_FOUND) => return Ok(None),
                Err(status) => return Err(status_error(status)),
            };
            #[cfg(test)]
            AFTER_OPEN.with_borrow_mut(|replace| replace.as_mut().map(|replace| replace()));
            let facts = Facts::of(&file)?;
            if facts.replaced() && opened_at < settled_by {
                continue;
            }
            self.validate_file(&file, &facts, name)?;
            return Ok(Some(file));
        }
    }

    fn validate_file(
        &self,
        file: &File,
        facts: &Facts,
        name: &OsStr,
    ) -> Result<(), PrivateFileError> {
        if facts.reparse_point() {
            return Err(PrivateFileError::UnsafePath);
        }
        if facts.attributes & FILE_ATTRIBUTE_DIRECTORY != 0
            || facts.links != 1
            || facts.delete_pending
        {
            return Err(PrivateFileError::NotRegular);
        }
        let permitted = if self.public_read && name == self.name {
            READ_ONLY
        } else {
            0
        };
        let security = Security::of(file)?;
        if !security.private(
            &self.identity,
            self.identity.owns(security.owner()),
            false,
            permitted,
        ) {
            return Err(PrivateFileError::Access {
                path: self.path.join(name),
            });
        }
        Ok(())
    }

    pub(super) fn read(&self, max_bytes: usize) -> Result<Option<Vec<u8>>, PrivateFileError> {
        let Some(file) = self.open_file(&self.name, &READ, FILE_OPEN)? else {
            return Ok(None);
        };
        if file.metadata()?.len() > max_bytes as u64 {
            return Err(PrivateFileError::TooLarge);
        }
        let mut data = Vec::new();
        file.take(max_bytes as u64 + 1).read_to_end(&mut data)?;
        if data.len() > max_bytes {
            return Err(PrivateFileError::TooLarge);
        }
        Ok(Some(data))
    }

    pub(super) fn lock(&self) -> Result<File, PrivateFileError> {
        self.lease(true)
    }

    pub(super) fn lease(&self, exclusive: bool) -> Result<File, PrivateFileError> {
        let mut name = self.name.clone();
        name.push(".lock");
        let file = self
            .open_file(&name, &LOCK, FILE_OPEN_IF)?
            .ok_or(PrivateFileError::UnsafePath)?;
        (if exclusive {
            file.try_lock()
        } else {
            file.try_lock_shared()
        })
        .map_err(|error| match error {
            TryLockError::WouldBlock => PrivateFileError::Busy,
            TryLockError::Error(error) => PrivateFileError::LockUnavailable(error.kind()),
        })?;
        Ok(file)
    }

    /// Renames by handle relative to the pinned directory with POSIX
    /// semantics, so readers holding the old file keep reading it. Where the
    /// filesystem refuses them, the plain replace fails while a reader holds
    /// the old file, and the rename retries for about 18 seconds, as it does
    /// for a virus scanner.
    /// Windows cannot flush a directory, so durability rests on flushing the
    /// file before and after the rename, not on its directory entry.
    pub(super) fn publish(&self, contents: Option<&[u8]>) -> Result<(), PrivateFileError> {
        let Some(contents) = contents else {
            let file = self
                .open_file(&self.name, &REMOVE, FILE_OPEN)?
                .ok_or(PrivateFileError::Io(io::ErrorKind::NotFound))?;
            return dispose(&file).map_err(status_error);
        };
        let mut random = [0; 16];
        getrandom::fill(&mut random).map_err(|_| PrivateFileError::Io(io::ErrorKind::Other))?;
        let temporary = format!(".private-{:032x}.tmp", u128::from_le_bytes(random));
        let mut file = self
            .open_file(OsStr::new(&temporary), &TEMPORARY, FILE_CREATE)?
            .ok_or(PrivateFileError::UnsafePath)?;
        let name: Vec<u16> = self.name.encode_wide().collect();
        let posix = rename_information(
            &self.handle,
            &name,
            FILE_RENAME_REPLACE_IF_EXISTS | FILE_RENAME_POSIX_SEMANTICS,
        );
        let legacy = rename_information(&self.handle, &name, FILE_RENAME_REPLACE_IF_EXISTS);
        let result = file
            .write_all(contents)
            .and_then(|()| file.sync_all())
            .map_err(PrivateFileError::from)
            .and_then(|()| {
                retry_denied(|| {
                    set_information_or(
                        &file,
                        (posix.as_slice(), FileRenameInformationEx),
                        (legacy.as_slice(), FileRenameInformation),
                    )
                })
                .map_err(status_error)
            });
        if result.is_err() {
            let _ = dispose(&file);
        }
        result?;
        file.sync_all()
            .map_err(|_| PrivateFileError::DurabilityUnknown)
    }
}
