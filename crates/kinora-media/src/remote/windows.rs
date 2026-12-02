//! Windows worker creation with a restricted primary token and private inherited handles.

use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Security::*;
use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
use windows_sys::Win32::System::JobObjects::*;
use windows_sys::Win32::System::Memory::*;
use windows_sys::Win32::System::Pipes::CreatePipe;
use windows_sys::Win32::System::SystemServices::SE_GROUP_INTEGRITY;
use windows_sys::Win32::System::Threading::*;

use super::super::wire::{self, Blob};

pub type Input = File;
pub type Output = File;

pub fn lower_priority() {
    // SAFETY: the current-process pseudo-handle is valid and needs no cleanup.
    unsafe { SetPriorityClass(GetCurrentProcess(), BELOW_NORMAL_PRIORITY_CLASS) };
}

pub struct Decoder {
    process: OwnedHandle,
    id: u32,
    _job: Option<OwnedHandle>,
}

impl Decoder {
    pub fn start(exe: &Path, flag: &str) -> io::Result<(Self, Input, Output, Option<String>)> {
        let (input, parent_writer) = pipe()?;
        let (parent_reader, output) = pipe()?;
        let errors = OpenOptions::new().write(true).open("NUL")?;
        set_inheritable(&parent_writer, false)?;
        set_inheritable(&parent_reader, false)?;
        set_inheritable(&errors, true)?;

        let handles = [
            input.as_raw_handle(),
            output.as_raw_handle(),
            errors.as_raw_handle(),
        ];
        let attrs = Attributes::new(&handles)?;
        let mut startup = STARTUPINFOEXW::default();
        startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
        startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
        startup.StartupInfo.hStdInput = handles[0];
        startup.StartupInfo.hStdOutput = handles[1];
        startup.StartupInfo.hStdError = handles[2];
        startup.lpAttributeList = attrs.ptr();

        let app: Vec<_> = exe.as_os_str().encode_wide().chain([0]).collect();
        let command: Vec<_> = ['"' as u16]
            .into_iter()
            .chain(exe.as_os_str().encode_wide())
            .chain(format!("\" {flag} {}", std::process::id()).encode_utf16())
            .chain([0])
            .collect();
        let restricted =
            restricted_token().and_then(|token| launch(&app, &command, &startup, Some(token)));
        let (info, mut warning) = match restricted {
            Ok(info) => (info, None),
            Err(error) => {
                let info = launch(&app, &command, &startup, None)?;
                (
                    info,
                    Some(format!(
                        "Windows restricted token unavailable; running an unsandboxed decoder child ({error})"
                    )),
                )
            }
        };
        // SAFETY: successful process creation returned two live, owned handles.
        let (process, thread) = unsafe {
            (
                OwnedHandle::from_raw_handle(info.hProcess),
                OwnedHandle::from_raw_handle(info.hThread),
            )
        };
        let mut decoder = Self {
            process,
            id: info.dwProcessId,
            _job: None,
        };
        match job(&decoder.process) {
            Ok(job) => decoder._job = Some(job),
            Err(error) => {
                let detail = format!("Windows decoder job unavailable ({error})");
                warning = Some(
                    warning.map_or(detail.clone(), |previous| format!("{previous}; {detail}")),
                );
            }
        }
        // SAFETY: the handle names the initial suspended thread of the child.
        if unsafe { ResumeThread(thread.as_raw_handle()) } == u32::MAX {
            return Err(io::Error::last_os_error());
        }
        Ok((decoder, parent_reader, parent_writer, warning))
    }

    pub fn id(&self) -> u32 {
        self.id
    }

    pub fn running(&mut self) -> io::Result<bool> {
        // SAFETY: the process handle stays valid during this nonblocking wait.
        match unsafe { WaitForSingleObject(self.process.as_raw_handle(), 0) } {
            WAIT_TIMEOUT => Ok(true),
            WAIT_OBJECT_0 => Ok(false),
            _ => Err(io::Error::last_os_error()),
        }
    }

    pub fn terminate(&mut self) {
        // SAFETY: both operations use this decoder's process handle.
        unsafe {
            TerminateProcess(self.process.as_raw_handle(), 1);
            WaitForSingleObject(self.process.as_raw_handle(), INFINITE);
        }
    }

    pub fn mapping_reader(&self) -> io::Result<(MappingReader, u64)> {
        let mapping = MappingReader::create()?;
        let mut child_handle = null_mut();
        // SAFETY: the trusted section is open and the destination handle value is returned by
        // the kernel. Only the decoder's process owns the duplicate.
        check(unsafe {
            DuplicateHandle(
                GetCurrentProcess(),
                mapping.0.as_raw_handle(),
                self.process.as_raw_handle(),
                &mut child_handle,
                FILE_MAP_WRITE,
                0,
                0,
            )
        })?;
        Ok((mapping, child_handle as usize as u64))
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        self.terminate();
    }
}

fn pipe() -> io::Result<(File, File)> {
    let mut reader = null_mut();
    let mut writer = null_mut();
    let attrs = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: null_mut(),
        bInheritHandle: 1,
    };
    // SAFETY: out-pointers and the security attributes are initialized and live.
    if unsafe { CreatePipe(&mut reader, &mut writer, &attrs, 0) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: CreatePipe succeeded and supplied two new owned handles.
    Ok(unsafe { (File::from_raw_handle(reader), File::from_raw_handle(writer)) })
}

fn set_inheritable(file: &File, inherit: bool) -> io::Result<()> {
    // SAFETY: the handle in file is open and the flag is documented for SetHandleInformation.
    check(unsafe {
        SetHandleInformation(
            file.as_raw_handle(),
            HANDLE_FLAG_INHERIT,
            u32::from(inherit),
        )
    })
}

struct Attributes(Vec<usize>);

impl Attributes {
    fn new(handles: &[HANDLE]) -> io::Result<Self> {
        let mut bytes = 0;
        // SAFETY: this first call queries the required attribute storage size.
        unsafe { InitializeProcThreadAttributeList(null_mut(), 1, 0, &mut bytes) };
        if bytes == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut storage = vec![0usize; bytes.div_ceil(size_of::<usize>())];
        // SAFETY: the list has aligned, writable storage of the size returned by Windows.
        check(unsafe {
            InitializeProcThreadAttributeList(storage.as_mut_ptr().cast(), 1, 0, &mut bytes)
        })?;
        let attrs = Self(storage);
        // SAFETY: the initialized attribute storage and handle list both outlive this call
        // and the subsequent use by CreateProcess.
        unsafe {
            check(UpdateProcThreadAttribute(
                attrs.ptr(),
                0,
                PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
                handles.as_ptr().cast(),
                std::mem::size_of_val(handles),
                null_mut(),
                null(),
            ))?;
        }
        Ok(attrs)
    }

    fn ptr(&self) -> LPPROC_THREAD_ATTRIBUTE_LIST {
        self.0.as_ptr().cast_mut().cast()
    }
}

impl Drop for Attributes {
    fn drop(&mut self) {
        // SAFETY: initialized attribute list in our aligned storage.
        unsafe { DeleteProcThreadAttributeList(self.ptr()) };
    }
}

fn restricted_token() -> io::Result<OwnedHandle> {
    let mut original = null_mut();
    // SAFETY: GetCurrentProcess supplies a valid pseudo-handle and original is a live out-pointer.
    check(unsafe {
        OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_DUPLICATE | TOKEN_QUERY | TOKEN_ASSIGN_PRIMARY,
            &mut original,
        )
    })?;
    // SAFETY: successful OpenProcessToken returned an owned token handle.
    let original = unsafe { OwnedHandle::from_raw_handle(original) };
    let mut restricted = null_mut();
    // SAFETY: original is a primary token and the optional SID/privilege lists are empty.
    check(unsafe {
        CreateRestrictedToken(
            original.as_raw_handle(),
            DISABLE_MAX_PRIVILEGE,
            0,
            null(),
            0,
            null(),
            0,
            null(),
            &mut restricted,
        )
    })?;
    // SAFETY: the token API succeeded and returned an owned handle.
    let restricted = unsafe { OwnedHandle::from_raw_handle(restricted) };

    // A mandatory low-integrity label blocks writes to medium-integrity files and processes.
    let mut label = [0usize; 16];
    let mut bytes = size_of_val(&label) as u32;
    // SAFETY: the aligned buffer is writable and bytes is initialized to its size.
    check(unsafe {
        CreateWellKnownSid(
            WinLowLabelSid,
            null_mut(),
            label.as_mut_ptr().cast(),
            &mut bytes,
        )
    })?;
    let integrity = TOKEN_MANDATORY_LABEL {
        Label: SID_AND_ATTRIBUTES {
            Sid: label.as_mut_ptr().cast(),
            Attributes: SE_GROUP_INTEGRITY as u32,
        },
    };
    // SAFETY: the label refers to the live SID storage, as required by SetTokenInformation.
    check(unsafe {
        SetTokenInformation(
            restricted.as_raw_handle(),
            TokenIntegrityLevel,
            (&integrity as *const TOKEN_MANDATORY_LABEL).cast(),
            size_of::<TOKEN_MANDATORY_LABEL>() as u32 + bytes,
        )
    })?;
    Ok(restricted)
}

fn launch(
    app: &[u16],
    command: &[u16],
    startup: &STARTUPINFOEXW,
    token: Option<OwnedHandle>,
) -> io::Result<PROCESS_INFORMATION> {
    let mut info = PROCESS_INFORMATION::default();
    let mut command = command.to_vec();
    let flags = CREATE_SUSPENDED | CREATE_NO_WINDOW | EXTENDED_STARTUPINFO_PRESENT;
    // SAFETY: app and command are terminated UTF-16. The command buffer is writable. The extended
    // startup info and its handle list outlive this call and the out-parameter is initialized.
    let ok = unsafe {
        if let Some(token) = &token {
            CreateProcessAsUserW(
                token.as_raw_handle(),
                app.as_ptr(),
                command.as_mut_ptr(),
                null(),
                null(),
                1,
                flags,
                null(),
                null(),
                &startup.StartupInfo,
                &mut info,
            )
        } else {
            CreateProcessW(
                app.as_ptr(),
                command.as_mut_ptr(),
                null(),
                null(),
                1,
                flags,
                null(),
                null(),
                &startup.StartupInfo,
                &mut info,
            )
        }
    };
    check(ok)?;
    Ok(info)
}

fn job(process: &OwnedHandle) -> io::Result<OwnedHandle> {
    // SAFETY: passing null attributes and name creates a private, non-inheritable job.
    let job = unsafe { CreateJobObjectW(null(), null()) };
    if job.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: CreateJobObjectW returned a new, owned handle.
    let job = unsafe { OwnedHandle::from_raw_handle(job) };
    let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
        | JOB_OBJECT_LIMIT_ACTIVE_PROCESS
        | JOB_OBJECT_LIMIT_JOB_MEMORY;
    info.BasicLimitInformation.ActiveProcessLimit = 1;
    info.JobMemoryLimit = 3 * 1024 * 1024 * 1024;
    // SAFETY: info has the layout for this information class. Both handles are valid.
    unsafe {
        check(SetInformationJobObject(
            job.as_raw_handle(),
            JobObjectExtendedLimitInformation,
            (&info as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
            size_of_val(&info) as u32,
        ))?;
        check(AssignProcessToJobObject(
            job.as_raw_handle(),
            process.as_raw_handle(),
        ))?;
    }
    Ok(job)
}

fn check(value: i32) -> io::Result<()> {
    if value == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

pub struct Mapping(OwnedHandle);

impl Mapping {
    pub fn receive(handle: u64) -> io::Result<Self> {
        if handle == 0 || usize::try_from(handle).is_err() {
            return Err(wire::invalid());
        }
        // SAFETY: the trusted parent duplicated a live section handle into this process, with
        // ownership transferred as part of worker initialization.
        Ok(Self(unsafe {
            OwnedHandle::from_raw_handle(handle as usize as HANDLE)
        }))
    }

    pub fn write(&self, parts: &[&[u8]], len: usize) -> io::Result<()> {
        let view = View::new(&self.0, FILE_MAP_WRITE, len)?;
        let mut offset = 0;
        for part in parts {
            // SAFETY: the mapping is at least len bytes and the caller computed len from parts.
            unsafe {
                std::ptr::copy_nonoverlapping(
                    part.as_ptr(),
                    view.0.Value.cast::<u8>().add(offset),
                    part.len(),
                );
            }
            offset += part.len();
        }
        Ok(())
    }
}

pub struct MappingReader(OwnedHandle);

impl MappingReader {
    fn create() -> io::Result<Self> {
        // SAFETY: INVALID_HANDLE_VALUE creates an anonymous mapping backed by the paging file.
        let handle = unsafe {
            CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                null(),
                PAGE_READWRITE,
                0,
                wire::MAX_BLOB as u32,
                null(),
            )
        };
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: CreateFileMappingW returned a fresh owned handle.
        Ok(Self(unsafe { OwnedHandle::from_raw_handle(handle) }))
    }

    pub fn read(&self, blob: Blob) -> io::Result<bytes::Bytes> {
        let len = blob.len as usize;
        let view = View::new(&self.0, FILE_MAP_READ, len)?;
        let mut data = vec![0; len];
        let mut copied = 0;
        // SAFETY: the kernel snapshots a read-only raw view into a uniquely borrowed buffer. No
        // Rust slice ever points at memory writable by the worker.
        check(unsafe {
            ReadProcessMemory(
                GetCurrentProcess(),
                view.0.Value,
                data.as_mut_ptr().cast(),
                len,
                &mut copied,
            )
        })?;
        if copied != len {
            return Err(wire::invalid());
        }
        Ok(data.into())
    }
}

struct View(MEMORY_MAPPED_VIEW_ADDRESS);

impl View {
    fn new(mapping: &OwnedHandle, access: FILE_MAP, len: usize) -> io::Result<Self> {
        // SAFETY: Windows validates that the handle is a section and the requested length fits.
        let view = unsafe { MapViewOfFile(mapping.as_raw_handle(), access, 0, 0, len) };
        if view.Value.is_null() {
            Err(io::Error::last_os_error())
        } else {
            Ok(Self(view))
        }
    }
}

impl Drop for View {
    fn drop(&mut self) {
        // SAFETY: this address came from a successful MapViewOfFile and is unmapped once.
        unsafe { UnmapViewOfFile(self.0) };
    }
}
