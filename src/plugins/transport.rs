//! Runs a plugin executable behind a private named pipe.
//!
//! Wisp starts the executable suspended, puts it in a kill-on-close job, and
//! gives it a unique pipe name. The server end is duplex, uses overlapped I/O
//! only, and is accessible only to the current user. Reads and writes wait on
//! completion events rather than polling; stop or a write timeout cancels the
//! operation and waits for Windows to finish with the buffer before returning.

use std::io::{self, Read, Write};
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{
    ERROR_BROKEN_PIPE, ERROR_IO_PENDING, ERROR_NO_DATA, ERROR_OPERATION_ABORTED, ERROR_PIPE_CONNECTED,
    ERROR_PIPE_NOT_CONNECTED, HANDLE, HLOCAL, LocalFree, WAIT_FAILED, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows::Win32::Security::{
    GetTokenInformation, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER, TokenUser,
};
use windows::Win32::Storage::FileSystem::{
    FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, PIPE_ACCESS_DUPLEX, ReadFile, WriteFile,
};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_ACTIVE_PROCESS, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOB_OBJECT_LIMIT_PROCESS_MEMORY, JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    SetInformationJobObject,
};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, GetNamedPipeClientProcessId, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS,
    PIPE_TYPE_BYTE, PIPE_WAIT,
};
use windows::Win32::System::Threading::{
    CREATE_NO_WINDOW, CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, CreateEventW, CreateProcessW, GetCurrentProcess,
    INFINITE, OpenProcessToken, PROCESS_INFORMATION, ResetEvent, ResumeThread, STARTUPINFOW, SetEvent,
    TerminateProcess, WaitForMultipleObjects, WaitForSingleObject,
};
use windows::core::{BOOL, Error, GUID, HRESULT, HSTRING, PCWSTR, PWSTR};

#[cfg(test)]
use audit::Owned;
#[cfg(test)]
pub(super) use audit::live_handles;
#[cfg(not(test))]
use windows::core::Owned;

#[cfg(test)]
mod audit {
    use std::ops::Deref;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use windows::core::Free;

    static LIVE: AtomicUsize = AtomicUsize::new(0);

    pub struct Owned<T: Free>(Option<windows::core::Owned<T>>);

    impl<T: Free> Owned<T> {
        pub unsafe fn new(handle: T) -> Self {
            LIVE.fetch_add(1, Ordering::Relaxed);
            Self(Some(unsafe { windows::core::Owned::new(handle) }))
        }
    }

    impl<T: Free> Deref for Owned<T> {
        type Target = T;

        fn deref(&self) -> &T {
            self.0.as_deref().unwrap()
        }
    }

    impl<T: Free> Drop for Owned<T> {
        fn drop(&mut self) {
            drop(self.0.take());
            LIVE.fetch_sub(1, Ordering::Relaxed);
        }
    }

    pub fn live_handles() -> usize {
        LIVE.load(Ordering::Relaxed)
    }
}

/// Pipe buffer sizes, in bytes.
const BUFFER: u32 = 2 * (wisp_plugin_api::HEADER + wisp_plugin_api::MAX_FRAME) as u32;
/// How long a write may stay pending before it is cancelled.
const WRITE_TIMEOUT: u32 = 2_000;
/// The job's per-process memory cap, in bytes.
const MEMORY_CAP: usize = 128 * 1024 * 1024;

/// A started plugin process. Dropping it closes the job and waits for its
/// process to exit. Only the supervisor owns this value.
pub(super) struct Process {
    job: Option<Owned<HANDLE>>,
    process: Owned<HANDLE>,
}

impl Process {
    /// Starts `exe` with `--pipe <name> --data <path>`, in the executable's directory and
    /// without a console, and waits for it to connect before `deadline`.
    pub(super) fn start(exe: &Path, data: &Path, deadline: Instant, stop: &Stop) -> io::Result<(Process, Pipe)> {
        if stop.is_set() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let exe = std::path::absolute(exe)?;
        let name = unique_name()?;
        let sid = current_user_sid()?;
        let descriptor = Descriptor::for_user(&sid)?;
        let attributes = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor.0.0,
            bInheritHandle: BOOL(0),
        };
        let handle = unsafe {
            CreateNamedPipeW(
                &HSTRING::from(name.as_str()),
                PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE | FILE_FLAG_OVERLAPPED,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                1,
                BUFFER,
                BUFFER,
                0,
                Some(&attributes),
            )
        };
        if handle.is_invalid() {
            return Err(Error::from_thread().into());
        }
        let pipe = unsafe { Owned::new(handle) };
        drop(descriptor);

        let job = unsafe { CreateJobObjectW(None, PCWSTR::null()) }.map_err(io::Error::from)?;
        let job = unsafe { Owned::new(job) };
        limit_job(*job)?;

        let (process, thread, pid) = spawn(&exe, &name, data)?;
        if let Err(error) = unsafe { AssignProcessToJobObject(*job, *process) } {
            unsafe {
                let _ = TerminateProcess(*process, 1);
                let _ = WaitForSingleObject(*process, INFINITE);
            }
            return Err(error.into());
        }
        let process = Process {
            job: Some(job),
            process,
        };
        if stop.is_set() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        if unsafe { ResumeThread(*thread) } == u32::MAX {
            return Err(io::Error::last_os_error());
        }
        drop(thread);

        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        connect(*pipe, *process.process, remaining, stop)?;
        verify(*pipe, pid)?;

        let shared = Shared {
            pipe,
            read_gate: Mutex::new(()),
            write_gate: Mutex::new(()),
            read_event: Event::new(true)?,
            write_event: Event::new(true)?,
            stop: Arc::new(Event::new(true)?),
            disabled: stop.clone(),
        };
        let pipe = Pipe(Arc::new(shared), None);
        Ok((process, pipe))
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        drop(self.job.take());
        unsafe {
            let _ = WaitForSingleObject(*self.process, INFINITE);
        }
    }
}

/// One cancellation event for the enabled lifetime, including pending connects.
#[derive(Clone)]
pub(super) struct Stop(Arc<Event>);

// SAFETY: Windows permits the shared event handle to be signaled or waited on
// from any thread. The owned handle outlives those operations.
unsafe impl Send for Stop {}
unsafe impl Sync for Stop {}

impl Stop {
    pub(super) fn new() -> io::Result<Self> {
        Ok(Self(Arc::new(Event::new(true)?)))
    }

    pub(super) fn set(&self) {
        self.0.set();
    }

    pub(super) fn is_set(&self) -> bool {
        self.0.signalled()
    }
}

/// The server end of a plugin pipe. Clones share one OS handle, one reader
/// gate, one writer gate, and one stop event.
#[derive(Clone)]
pub(super) struct Pipe(Arc<Shared>, Option<Instant>);

impl Pipe {
    pub(super) fn writer(&self, deadline: Option<Instant>) -> Self {
        Self(self.0.clone(), deadline)
    }

    /// Makes pending and future reads return EOF and pending and future
    /// writes fail with `BrokenPipe`.
    pub(super) fn stop(&self) {
        self.0.stop.set();
    }
}

struct Shared {
    pipe: Owned<HANDLE>,
    read_gate: Mutex<()>,
    write_gate: Mutex<()>,
    read_event: Event,
    write_event: Event,
    stop: Arc<Event>,
    disabled: Stop,
}

// SAFETY: the pipe and events are kernel handles Windows lets any thread use.
// The gates allow one reader and one writer at a time, and the stop event is
// only set or reset.
unsafe impl Send for Shared {}
unsafe impl Sync for Shared {}

const _: fn() = || {
    fn assert_send_sync_clone<T: Send + Sync + Clone>() {}
    assert_send_sync_clone::<Pipe>();
};

impl Read for Pipe {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let len = buf.len().min(u32::MAX as usize);
        let buf = &mut buf[..len];
        if buf.is_empty() {
            return Ok(0);
        }
        let shared = &*self.0;
        let _gate = lock(&shared.read_gate);
        if shared.stop.signalled() || shared.disabled.is_set() {
            return Ok(0);
        }
        shared.read_event.reset();
        let mut overlapped = OVERLAPPED {
            hEvent: shared.read_event.handle(),
            ..Default::default()
        };
        let pipe = *shared.pipe;
        match unsafe { ReadFile(pipe, Some(buf), None, Some(&mut overlapped)) } {
            Ok(()) => read_result(pipe, &overlapped),
            Err(error) if pending(&error) => {
                let handles = [
                    shared.read_event.handle(),
                    shared.stop.handle(),
                    shared.disabled.0.handle(),
                ];
                match wait_pending(pipe, &overlapped, &handles, INFINITE)? {
                    Some(0) => read_result(pipe, &overlapped),
                    Some(_) => match cancel(pipe, &overlapped) {
                        Finished::Completed(Ok(read)) => Ok(read as usize),
                        _ => Ok(0),
                    },
                    None => {
                        let _ = cancel(pipe, &overlapped);
                        Ok(0)
                    }
                }
            }
            Err(error) if closed(&error) => Ok(0),
            Err(error) => Err(error.into()),
        }
    }
}

impl Write for Pipe {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let len = buf.len().min(u32::MAX as usize);
        let buf = &buf[..len];
        if buf.is_empty() {
            return Ok(0);
        }
        let shared = &*self.0;
        let _gate = lock(&shared.write_gate);
        if shared.stop.signalled() || shared.disabled.is_set() {
            return Err(stopped());
        }
        let timeout = match self.1 {
            Some(deadline) => {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return Err(io::ErrorKind::TimedOut.into());
                }
                timeout_millis(remaining).clamp(1, WRITE_TIMEOUT)
            }
            None => WRITE_TIMEOUT,
        };
        shared.write_event.reset();
        let mut overlapped = OVERLAPPED {
            hEvent: shared.write_event.handle(),
            ..Default::default()
        };
        let pipe = *shared.pipe;
        match unsafe { WriteFile(pipe, Some(buf), None, Some(&mut overlapped)) } {
            Ok(()) => write_result(pipe, &overlapped),
            Err(error) if pending(&error) => {
                let handles = [
                    shared.write_event.handle(),
                    shared.stop.handle(),
                    shared.disabled.0.handle(),
                ];
                match wait_pending(pipe, &overlapped, &handles, timeout)? {
                    Some(0) => write_result(pipe, &overlapped),
                    Some(_) => match cancel(pipe, &overlapped) {
                        Finished::Completed(Ok(written)) => Ok(written as usize),
                        Finished::Completed(Err(error)) => Err(error),
                        Finished::Cancelled => Err(stopped()),
                    },
                    None => match cancel(pipe, &overlapped) {
                        Finished::Completed(Ok(written)) => Ok(written as usize),
                        Finished::Completed(Err(error)) => Err(error),
                        Finished::Cancelled => Err(io::Error::new(
                            io::ErrorKind::TimedOut,
                            "the plugin pipe write timed out",
                        )),
                    },
                }
            }
            Err(error) => Err(error.into()),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// A manual- or auto-reset event, owned by this process.
struct Event(Owned<HANDLE>);

// SAFETY: an event handle is a kernel object that any thread may set, reset,
// wait on, or close once no other thread holds it.
unsafe impl Send for Event {}
unsafe impl Sync for Event {}

impl Event {
    fn new(manual: bool) -> io::Result<Self> {
        let handle = unsafe { CreateEventW(None, manual, false, PCWSTR::null()) }.map_err(io::Error::from)?;
        Ok(Self(unsafe { Owned::new(handle) }))
    }

    fn handle(&self) -> HANDLE {
        *self.0
    }

    fn set(&self) {
        unsafe {
            let _ = SetEvent(self.handle());
        }
    }

    fn reset(&self) {
        unsafe {
            let _ = ResetEvent(self.handle());
        }
    }

    fn signalled(&self) -> bool {
        unsafe { WaitForSingleObject(self.handle(), 0) == WAIT_OBJECT_0 }
    }
}

/// A security descriptor for the pipe, freed when dropped.
struct Descriptor(PSECURITY_DESCRIPTOR);

impl Descriptor {
    /// A DACL that grants the current user full access and nobody else.
    fn for_user(sid: &str) -> io::Result<Self> {
        let sddl = HSTRING::from(format!("D:(A;;FA;;;{sid})"));
        let mut descriptor = PSECURITY_DESCRIPTOR::default();
        unsafe { ConvertStringSecurityDescriptorToSecurityDescriptorW(&sddl, SDDL_REVISION_1, &mut descriptor, None) }
            .map_err(io::Error::from)?;
        Ok(Self(descriptor))
    }
}

impl Drop for Descriptor {
    fn drop(&mut self) {
        unsafe {
            let _ = LocalFree(Some(HLOCAL(self.0.0)));
        }
    }
}

/// An unpredictable pipe name, unique to this attempt.
fn unique_name() -> io::Result<String> {
    let guid = GUID::new().map_err(io::Error::from)?;
    let [a, b, c, d, e, f, g, h] = guid.data4;
    Ok(format!(
        r"\\.\pipe\wisp-plugin-{:08X}{:04X}{:04X}{:02X}{:02X}{:02X}{:02X}{:02X}{:02X}{:02X}{:02X}",
        guid.data1, guid.data2, guid.data3, a, b, c, d, e, f, g, h
    ))
}

/// The current user's SID as a string, for the pipe DACL.
fn current_user_sid() -> io::Result<String> {
    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).map_err(io::Error::from)?;
        let token = Owned::new(token);
        let mut bytes = 0;
        let _ = GetTokenInformation(*token, TokenUser, None, 0, &mut bytes);
        if bytes < size_of::<TOKEN_USER>() as u32 {
            return Err(io::Error::other("the process token has no user"));
        }
        let mut user = vec![0usize; (bytes as usize).div_ceil(size_of::<usize>())];
        GetTokenInformation(*token, TokenUser, Some(user.as_mut_ptr().cast()), bytes, &mut bytes)
            .map_err(io::Error::from)?;
        let sid = (*user.as_ptr().cast::<TOKEN_USER>()).User.Sid;
        let mut string = PWSTR::null();
        ConvertSidToStringSidW(sid, &mut string).map_err(io::Error::from)?;
        let result = string
            .to_string()
            .map_err(|_| io::Error::other("the user SID is not text"));
        let _ = LocalFree(Some(HLOCAL(string.0.cast())));
        result
    }
}

/// Caps the job at one process and 128 MiB, and kills it when the job handle
/// closes.
fn limit_job(job: HANDLE) -> io::Result<()> {
    let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
    limits.BasicLimitInformation.LimitFlags =
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_ACTIVE_PROCESS | JOB_OBJECT_LIMIT_PROCESS_MEMORY;
    limits.BasicLimitInformation.ActiveProcessLimit = 1;
    limits.ProcessMemoryLimit = MEMORY_CAP;
    unsafe {
        SetInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            (&raw const limits).cast(),
            size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        )
    }
    .map_err(io::Error::from)
}

/// Creates the executable suspended, passing the pipe and data paths.
/// The package directory is the working directory.
fn spawn(exe: &Path, name: &str, data: &Path) -> io::Result<(Owned<HANDLE>, Owned<HANDLE>, u32)> {
    let parent = exe
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let mut command = Vec::with_capacity(exe.as_os_str().len() + name.len() + data.as_os_str().len() + 24);
    command.push(b'"' as u16);
    command.extend(exe.as_os_str().encode_wide());
    command.push(b'"' as u16);
    command.extend(" --pipe \"".encode_utf16());
    command.extend(name.encode_utf16());
    command.extend("\" --data \"".encode_utf16());
    command.extend(data.as_os_str().encode_wide());
    command.push(b'"' as u16);
    command.push(0);
    let startup = STARTUPINFOW {
        cb: size_of::<STARTUPINFOW>() as u32,
        ..Default::default()
    };
    let mut info = PROCESS_INFORMATION::default();
    unsafe {
        CreateProcessW(
            &HSTRING::from(exe.as_os_str()),
            Some(PWSTR(command.as_mut_ptr())),
            None,
            None,
            false,
            CREATE_SUSPENDED | CREATE_NO_WINDOW | CREATE_UNICODE_ENVIRONMENT,
            None,
            &HSTRING::from(parent.as_os_str()),
            &startup,
            &mut info,
        )
    }
    .map_err(io::Error::from)?;
    Ok((
        unsafe { Owned::new(info.hProcess) },
        unsafe { Owned::new(info.hThread) },
        info.dwProcessId,
    ))
}

/// Waits up to `timeout` for the plugin to open its pipe, aborting as soon as
/// the process handle signals that it exited.
fn connect(pipe: HANDLE, process: HANDLE, timeout: Duration, stop: &Stop) -> io::Result<()> {
    let event = Event::new(true)?;
    let mut overlapped = OVERLAPPED {
        hEvent: event.handle(),
        ..Default::default()
    };
    match unsafe { ConnectNamedPipe(pipe, Some(&mut overlapped)) } {
        Ok(()) => return Ok(()),
        Err(error) if error.code() == HRESULT::from_win32(ERROR_PIPE_CONNECTED.0) => return Ok(()),
        Err(error) if pending(&error) => {}
        Err(error) => return Err(error.into()),
    }
    let handles = [event.handle(), process, stop.0.handle()];
    match wait_pending(pipe, &overlapped, &handles, timeout_millis(timeout))? {
        Some(0) => connect_result(pipe, &overlapped),
        Some(1) => {
            let _ = cancel(pipe, &overlapped);
            Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "the plugin exited before connecting",
            ))
        }
        Some(_) => {
            let _ = cancel(pipe, &overlapped);
            Err(io::ErrorKind::Interrupted.into())
        }
        None => {
            let _ = cancel(pipe, &overlapped);
            Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "the plugin did not connect in time",
            ))
        }
    }
}

fn connect_result(pipe: HANDLE, overlapped: &OVERLAPPED) -> io::Result<()> {
    let mut transferred = 0;
    unsafe { GetOverlappedResult(pipe, overlapped, &mut transferred, true) }.map_err(io::Error::from)
}

/// The client end must be the process Wisp started, not another process that
/// guessed the name.
fn verify(pipe: HANDLE, expected: u32) -> io::Result<()> {
    let mut client = 0;
    unsafe { GetNamedPipeClientProcessId(pipe, &mut client) }.map_err(io::Error::from)?;
    if client != expected {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("the pipe client is process {client}, not the started process {expected}"),
        ));
    }
    Ok(())
}

fn read_result(pipe: HANDLE, overlapped: &OVERLAPPED) -> io::Result<usize> {
    let mut read = 0;
    match unsafe { GetOverlappedResult(pipe, overlapped, &mut read, true) } {
        Ok(()) => Ok(read as usize),
        Err(error) if closed(&error) => Ok(0),
        Err(error) => Err(error.into()),
    }
}

fn write_result(pipe: HANDLE, overlapped: &OVERLAPPED) -> io::Result<usize> {
    let mut written = 0;
    unsafe { GetOverlappedResult(pipe, overlapped, &mut written, true) }
        .map(|()| written as usize)
        .map_err(io::Error::from)
}

/// What became of a pending operation that was cancelled. If Windows says the
/// operation had already finished, its result is reported instead of a
/// cancellation.
enum Finished {
    Cancelled,
    Completed(io::Result<u32>),
}

/// Cancels a pending operation and always waits for Windows to finish with
/// its buffer and `OVERLAPPED` before either can go away.
fn cancel(pipe: HANDLE, overlapped: &OVERLAPPED) -> Finished {
    unsafe {
        let _ = CancelIoEx(pipe, Some(overlapped));
        let mut transferred = 0;
        match GetOverlappedResult(pipe, overlapped, &mut transferred, true) {
            Ok(()) => Finished::Completed(Ok(transferred)),
            Err(error) if error.code() == HRESULT::from_win32(ERROR_OPERATION_ABORTED.0) => Finished::Cancelled,
            Err(error) => Finished::Completed(Err(error.into())),
        }
    }
}

/// Waits for any handle in `handles`, returning its index or `None` on
/// timeout.
fn wait(handles: &[HANDLE], millis: u32) -> io::Result<Option<usize>> {
    let result = unsafe { WaitForMultipleObjects(handles, false, millis) };
    if result == WAIT_FAILED {
        return Err(io::Error::last_os_error());
    }
    if result == WAIT_TIMEOUT {
        return Ok(None);
    }
    let index = result.0.wrapping_sub(WAIT_OBJECT_0.0) as usize;
    if index >= handles.len() {
        return Err(io::Error::other("unexpected pipe wait result"));
    }
    Ok(Some(index))
}

fn wait_pending(pipe: HANDLE, overlapped: &OVERLAPPED, handles: &[HANDLE], millis: u32) -> io::Result<Option<usize>> {
    wait(handles, millis).inspect_err(|_| {
        let _ = cancel(pipe, overlapped);
    })
}

fn timeout_millis(timeout: Duration) -> u32 {
    timeout.as_millis().min(u128::from(INFINITE - 1)) as u32
}

fn lock(gate: &Mutex<()>) -> MutexGuard<'_, ()> {
    gate.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn pending(error: &Error) -> bool {
    error.code() == HRESULT::from_win32(ERROR_IO_PENDING.0)
}

fn closed(error: &Error) -> bool {
    let code = error.code();
    [
        ERROR_BROKEN_PIPE,
        ERROR_PIPE_NOT_CONNECTED,
        ERROR_NO_DATA,
        ERROR_OPERATION_ABORTED,
    ]
    .into_iter()
    .any(|candidate| code == HRESULT::from_win32(candidate.0))
}

fn stopped() -> io::Error {
    io::Error::new(io::ErrorKind::BrokenPipe, "the pipe was stopped")
}
