//! The Windows follow channel: a named pipe only its user may open, and the
//! checks either end makes of the process at the other before it trusts it.
//! Overlapped I/O lets a read or a write wait at most its timeout, and a
//! shutdown cancel the read another thread waits in.

use std::ffi::{OsStr, c_void};
use std::fs::{File, OpenOptions};
use std::io::{self, ErrorKind, Read, Write};
use std::iter;
use std::mem;
use std::net::Shutdown;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr;
use std::slice;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use windows_sys::Win32::Foundation::{
    ERROR_BROKEN_PIPE, ERROR_IO_INCOMPLETE, ERROR_IO_PENDING, ERROR_OPERATION_ABORTED,
    ERROR_SUCCESS, HANDLE, LocalFree, WAIT_TIMEOUT,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, GetSecurityInfo,
    SDDL_REVISION_1, SE_KERNEL_OBJECT,
};
use windows_sys::Win32::Security::{
    EqualSid, GetTokenInformation, OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID,
    SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER, TokenUser,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_FLAG_OVERLAPPED, ReadFile, SECURITY_IDENTIFICATION, WriteFile,
};
use windows_sys::Win32::System::IO::{
    CancelIoEx, GetOverlappedResult, GetOverlappedResultEx, OVERLAPPED,
};
use windows_sys::Win32::System::Pipes::{GetNamedPipeClientProcessId, GetNamedPipeServerProcessId};
use windows_sys::Win32::System::Threading::{
    CreateEventW, GetCurrentProcess, INFINITE, OpenProcess, OpenProcessToken,
    PROCESS_QUERY_LIMITED_INFORMATION,
};

use super::{PeerMismatch, PipeMismatch, is_follow_pipe, pipe_mismatch, user_only_descriptor};

const NOT_A_FOLLOW_PIPE: &str = "serve.json names no follow pipe";
const OTHER_OWNER: &str = "another user created the pipe serve.json names";
const CLOSED: &str = "the follow pipe was shut down";

/// One end of a follow pipe, of which each clone waits on its own I/O.
pub struct PipeStream {
    pipe: Arc<File>,
    closed: Arc<AtomicBool>,
    /// Signalled as this clone's own I/O completes.
    event: OwnedHandle,
    read_timeout: Option<Duration>,
    write_timeout: Option<Duration>,
}

impl PipeStream {
    /// Opens the follow pipe `name`, letting its server identify this
    /// process but never act as it.
    pub fn open(name: &str) -> io::Result<Self> {
        if !is_follow_pipe(name) {
            return Err(io::Error::new(ErrorKind::InvalidInput, NOT_A_FOLLOW_PIPE));
        }
        // Takes no deadline because it cannot wait: opening a pipe whose
        // instances are all busy fails at once with ERROR_PIPE_BUSY, and only
        // WaitNamedPipe, never called here, waits for one ("Named Pipe
        // Client", Microsoft Learn).
        let pipe = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(FILE_FLAG_OVERLAPPED)
            .security_qos_flags(SECURITY_IDENTIFICATION)
            .open(name)?;
        Self::sharing(Arc::new(pipe), Arc::default())
    }

    fn sharing(pipe: Arc<File>, closed: Arc<AtomicBool>) -> io::Result<Self> {
        // SAFETY: no attributes and no name; a manual-reset event, unset.
        let event = unsafe { CreateEventW(ptr::null(), 1, 0, ptr::null()) };
        if event.is_null() {
            return Err(io::Error::last_os_error());
        }
        Ok(Self {
            pipe,
            closed,
            // SAFETY: the event was just created, and nothing else owns it.
            event: unsafe { OwnedHandle::from_raw_handle(event) },
            read_timeout: None,
            write_timeout: None,
        })
    }

    /// The process serving the other end.
    pub fn server_pid(&self) -> io::Result<u32> {
        let mut pid = 0;
        // SAFETY: the handle is this pipe's, open while `self` lives.
        if unsafe { GetNamedPipeServerProcessId(self.handle(), &mut pid) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(pid)
    }

    pub fn set_read_timeout(&mut self, timeout: Option<Duration>) -> io::Result<()> {
        self.read_timeout = timeout;
        Ok(())
    }

    pub fn set_write_timeout(&mut self, timeout: Option<Duration>) -> io::Result<()> {
        self.write_timeout = timeout;
        Ok(())
    }

    /// Another end of the same pipe, for another thread.
    pub fn try_clone(&self) -> io::Result<Self> {
        Self::sharing(Arc::clone(&self.pipe), Arc::clone(&self.closed))
    }

    /// Ends what every end of this pipe waits on, and all they would do
    /// next. The pipe closes as its last end goes.
    pub fn shutdown(&self, _: Shutdown) -> io::Result<()> {
        self.closed.store(true, Ordering::SeqCst);
        // SAFETY: cancels this process's I/O on a handle open while `self`
        // lives; each wait sees its I/O end.
        unsafe { CancelIoEx(self.handle(), ptr::null()) };
        Ok(())
    }

    fn handle(&self) -> HANDLE {
        self.pipe.as_raw_handle()
    }

    /// Runs the overlapped I/O `start` begins and waits up to `timeout` for
    /// it, cancelling it past that. A shutdown before or while it runs ends
    /// it: it either sees `closed`, or its I/O began before the cancel.
    fn complete(
        &self,
        timeout: Option<Duration>,
        start: impl FnOnce(HANDLE, *mut OVERLAPPED) -> i32,
    ) -> io::Result<usize> {
        if self.closed.load(Ordering::SeqCst) {
            return Err(io::Error::new(ErrorKind::NotConnected, CLOSED));
        }
        let handle = self.handle();
        // SAFETY: all zeroes is an OVERLAPPED at offset zero, with no event.
        let mut overlapped: OVERLAPPED = unsafe { mem::zeroed() };
        overlapped.hEvent = self.event.as_raw_handle();
        if start(handle, &mut overlapped) == 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() != Some(ERROR_IO_PENDING as i32) {
                return Err(error);
            }
        }
        if self.closed.load(Ordering::SeqCst) {
            // SAFETY: cancels the I/O just begun on this open handle.
            unsafe { CancelIoEx(handle, &overlapped) };
        }
        let millis = timeout.map_or(INFINITE, |timeout| {
            u32::try_from(timeout.as_millis())
                .unwrap_or(INFINITE - 1)
                .max(1)
        });
        let mut transferred = 0;
        // SAFETY: `overlapped` and the buffer `start` handed over outlive
        // the I/O: every path below returns only once it ended.
        if unsafe { GetOverlappedResultEx(handle, &overlapped, &mut transferred, millis, 0) } != 0 {
            return Ok(transferred as usize);
        }
        let waited = io::Error::last_os_error();
        // The wait for the cancelled I/O takes no deadline: the system may
        // write into `overlapped` and the buffer until the I/O ended, so
        // returning sooner would hand them back while it still may (CancelIoEx,
        // Microsoft Learn; std's AsyncPipe drop waits the same way). A pipe
        // read or write still pending waits in the pipe's queue, from which
        // the pipe file system takes it at once on a cancel, as CancelIoEx
        // says most operations are.
        // SAFETY: however the wait failed, the I/O may still run: this
        // cancels it if it does, and waits until it ended either way.
        unsafe { CancelIoEx(handle, &overlapped) };
        if unsafe { GetOverlappedResult(handle, &overlapped, &mut transferred, 1) } != 0 {
            return Ok(transferred as usize);
        }
        let ended = io::Error::last_os_error();
        let timed_out = [WAIT_TIMEOUT, ERROR_IO_INCOMPLETE]
            .map(|code| Some(code as i32))
            .contains(&waited.raw_os_error());
        if timed_out && ended.raw_os_error() == Some(ERROR_OPERATION_ABORTED as i32) {
            return Err(io::Error::from(ErrorKind::TimedOut));
        }
        Err(ended)
    }
}

impl Read for PipeStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let length = u32::try_from(buf.len()).unwrap_or(u32::MAX);
        let buffer = buf.as_mut_ptr();
        // SAFETY: `buffer` holds `length` bytes, and `complete` waits until
        // the read into it ended.
        let read = self.complete(self.read_timeout, |handle, overlapped| unsafe {
            ReadFile(handle, buffer, length, ptr::null_mut(), overlapped)
        });
        match read {
            Err(error) if error.raw_os_error() == Some(ERROR_BROKEN_PIPE as i32) => Ok(0),
            read => read,
        }
    }
}

impl Write for PipeStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let length = u32::try_from(buf.len()).unwrap_or(u32::MAX);
        let buffer = buf.as_ptr();
        // SAFETY: `buffer` holds `length` bytes, and `complete` waits until
        // the write from it ended.
        self.complete(self.write_timeout, |handle, overlapped| unsafe {
            WriteFile(handle, buffer, length, ptr::null_mut(), overlapped)
        })
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Refuses a pipe another user created, that `named`, the server the record
/// names, does not serve, or whose server runs as another user.
///
/// It takes no deadline: each call asks the system about the pipe's handle
/// or a process object, which it answers itself, and none of them waits on
/// the process at the other end. The server's pid comes from the client's
/// handle, which Microsoft documents only for a server's handle; Wine's
/// conformance tests, run on Windows, check it from a client's handle too,
/// and it fails on a pipe no longer connected, which refuses it here.
pub fn check_server(stream: &PipeStream, named: u32) -> Result<(), String> {
    let server = stream.server_pid().map_err(|error| error.to_string())?;
    let owned = owned_by_user(stream.handle()).unwrap_or(false);
    match pipe_mismatch(
        owned,
        Some(server),
        named,
        same_user(server).unwrap_or(false),
    ) {
        None => Ok(()),
        Some(PipeMismatch::OtherOwner) => Err(OTHER_OWNER.to_owned()),
        Some(PipeMismatch::Server(PeerMismatch::OtherProcess)) => Err(format!(
            "process {server} serves the pipe serve.json names, not server {named}"
        )),
        Some(PipeMismatch::Server(PeerMismatch::OtherUser)) => {
            Err(format!("process {server} runs as another user"))
        }
    }
}

/// Whether this process's user owns the object `handle` is open on.
fn owned_by_user(handle: HANDLE) -> io::Result<bool> {
    let mut owner: PSID = ptr::null_mut();
    let mut descriptor: PSECURITY_DESCRIPTOR = ptr::null_mut();
    // SAFETY: `handle` is open while the caller's stream lives; the owner
    // points into the descriptor, which is freed below.
    let status = unsafe {
        GetSecurityInfo(
            handle,
            SE_KERNEL_OBJECT,
            OWNER_SECURITY_INFORMATION,
            &mut owner,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            &mut descriptor,
        )
    };
    if status != ERROR_SUCCESS {
        return Err(io::Error::from_raw_os_error(status as i32));
    }
    // SAFETY: the pseudo-handle of this process, never closed.
    let owned = TokenOwner::of(unsafe { GetCurrentProcess() })
        // SAFETY: both SIDs live until the descriptor and the token drop.
        .map(|user| unsafe { EqualSid(user.sid(), owner) } != 0);
    // SAFETY: the descriptor the system allocated above.
    unsafe { LocalFree(descriptor.cast()) };
    owned
}

/// The process at the client end of the pipe `server` serves.
pub fn client_pid(server: &impl AsRawHandle) -> io::Result<u32> {
    let mut pid = 0;
    // SAFETY: the handle is the open pipe `server` lends.
    if unsafe { GetNamedPipeClientProcessId(server.as_raw_handle(), &mut pid) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(pid)
}

/// Whether process `pid` runs as the user this process runs as.
pub fn same_user(pid: u32) -> io::Result<bool> {
    // SAFETY: opens a process for queries alone, closed as it drops.
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if process.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the handle was just opened, and nothing else owns it.
    let process = unsafe { OwnedHandle::from_raw_handle(process) };
    let theirs = TokenOwner::of(process.as_raw_handle())?;
    // SAFETY: the pseudo-handle of this process, never closed.
    let ours = TokenOwner::of(unsafe { GetCurrentProcess() })?;
    // SAFETY: both SIDs live in their tokens' buffers until these drop.
    Ok(unsafe { EqualSid(ours.sid(), theirs.sid()) } != 0)
}

/// The user a process runs as: its token's `TOKEN_USER`, aligned.
struct TokenOwner(Vec<u64>);

impl TokenOwner {
    fn of(process: HANDLE) -> io::Result<Self> {
        let mut token = ptr::null_mut();
        // SAFETY: `process` is open for queries; the token handle is ours.
        if unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) } == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the token was just opened, and nothing else owns it.
        let token = unsafe { OwnedHandle::from_raw_handle(token) };
        let mut length = 0;
        // SAFETY: asks only how long the information is.
        unsafe {
            GetTokenInformation(
                token.as_raw_handle(),
                TokenUser,
                ptr::null_mut(),
                0,
                &mut length,
            )
        };
        let mut buffer = vec![0_u64; (length as usize).div_ceil(mem::size_of::<u64>())];
        // SAFETY: `buffer` holds `length` bytes, aligned for TOKEN_USER.
        if unsafe {
            GetTokenInformation(
                token.as_raw_handle(),
                TokenUser,
                buffer.as_mut_ptr().cast(),
                length,
                &mut length,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(buffer))
    }

    fn sid(&self) -> PSID {
        // SAFETY: the buffer holds the TOKEN_USER the system wrote.
        unsafe { (*self.0.as_ptr().cast::<TOKEN_USER>()).User.Sid }
    }
}

/// Security attributes that let only this process's user open what is
/// created with them, and nobody else: no other user, group or anonymous
/// caller.
pub struct UserOnly {
    descriptor: PSECURITY_DESCRIPTOR,
    attributes: SECURITY_ATTRIBUTES,
}

// SAFETY: the descriptor is this value's own allocation, which nothing else
// refers to, and nothing changes it.
unsafe impl Send for UserOnly {}

impl UserOnly {
    pub fn new() -> io::Result<Self> {
        // SAFETY: the pseudo-handle of this process, never closed.
        let user = TokenOwner::of(unsafe { GetCurrentProcess() })?;
        let mut text = ptr::null_mut();
        // SAFETY: the SID lives in `user`; the text is freed below.
        if unsafe { ConvertSidToStringSidW(user.sid(), &mut text) } == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the system wrote a string that ends in a zero.
        let sid = unsafe {
            let length = (0..).take_while(|&at| *text.add(at) != 0).count();
            let sid = String::from_utf16_lossy(slice::from_raw_parts(text, length));
            LocalFree(text.cast());
            sid
        };
        let descriptor_text: Vec<u16> = OsStr::new(&user_only_descriptor(&sid))
            .encode_wide()
            .chain(iter::once(0))
            .collect();
        let mut descriptor = ptr::null_mut();
        // SAFETY: the text ends in a zero; the descriptor is freed on drop.
        if unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                descriptor_text.as_ptr(),
                SDDL_REVISION_1,
                &mut descriptor,
                ptr::null_mut(),
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(Self {
            descriptor,
            attributes: SECURITY_ATTRIBUTES {
                nLength: mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: descriptor,
                bInheritHandle: 0,
            },
        })
    }

    /// The attributes, for a create call made while `self` lives.
    pub fn attributes(&mut self) -> *mut c_void {
        (&raw mut self.attributes).cast()
    }
}

impl Drop for UserOnly {
    fn drop(&mut self) {
        // SAFETY: the descriptor the system allocated in `new`.
        unsafe { LocalFree(self.descriptor.cast()) };
    }
}
