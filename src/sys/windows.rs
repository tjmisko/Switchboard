//! Windows implementation of the `sys` API:
//!
//! - Processes come from a Toolhelp snapshot; the creation time is `starttime`.
//! - A command line, current directory and environment are read from the process.
//! - Exits are watched by waiting on a process handle.
//! - Owners are compared by token SID; private files get an owner-only DACL.
//! - A process group is a Job Object.
//!
//! The parts that need no Windows API are in `winlogic`.

use super::{ProcState, Socket, Stat, winlogic};
use std::{
    collections::{HashMap, HashSet},
    ffi::{OsStr, c_void},
    fs::File,
    io,
    os::windows::ffi::OsStrExt,
    os::windows::fs::OpenOptionsExt,
    os::windows::io::{AsRawHandle, FromRawHandle},
    path::{Path, PathBuf},
    ptr::{null, null_mut},
};
use tokio::signal::windows;
use windows_sys::Wdk::System::Threading::{
    NtQueryInformationProcess, ProcessBasicInformation, ProcessCommandLineInformation,
};
use windows_sys::Win32::{
    Foundation::{
        CloseHandle, ERROR_ALREADY_EXISTS, ERROR_INSUFFICIENT_BUFFER, FILETIME, GENERIC_WRITE,
        HANDLE, INVALID_HANDLE_VALUE, LocalFree, UNICODE_STRING, WAIT_OBJECT_0,
    },
    NetworkManagement::IpHelper::{GetExtendedTcpTable, TCP_TABLE_OWNER_PID_LISTENER},
    Security::{
        ACL,
        Authorization::{
            ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
            GetSecurityInfo, SDDL_REVISION_1, SE_FILE_OBJECT, SE_KERNEL_OBJECT,
            SetNamedSecurityInfoW,
        },
        Cryptography::ProcessPrng,
        DACL_SECURITY_INFORMATION, EqualSid, GetSecurityDescriptorDacl, GetTokenInformation,
        OWNER_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR,
        PSID, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER, TokenUser,
    },
    Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, CREATE_NEW, CreateDirectoryW, CreateFileW,
        FILE_ATTRIBUTE_NORMAL, FILE_FLAG_BACKUP_SEMANTICS, FILE_SHARE_DELETE, FILE_SHARE_READ,
        FILE_SHARE_WRITE, GetFileInformationByHandle,
    },
    System::{
        Diagnostics::{
            Debug::ReadProcessMemory,
            ToolHelp::{
                CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
                TH32CS_SNAPPROCESS,
            },
        },
        JobObjects::{AssignProcessToJobObject, CreateJobObjectW, TerminateJobObject},
        Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD, RRF_RT_REG_SZ, RegGetValueW},
        Threading::{
            CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW, CREATE_SUSPENDED, DETACHED_PROCESS,
            GetCurrentProcess, GetCurrentThread, GetProcessTimes, INFINITE, OpenProcess,
            OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
            PROCESS_VM_READ, RegisterWaitForSingleObject, SetThreadPriority,
            THREAD_PRIORITY_LOWEST, UnregisterWaitEx, WT_EXECUTEONLYONCE, WaitForSingleObject,
        },
    },
};

const AF_INET: u32 = 2;
const AF_INET6: u32 = 23;

// Offsets in the 64-bit PEB and RTL_USER_PROCESS_PARAMETERS. A 32-bit process
// under WOW64 has a 64-bit PEB as well, so these can be read for every process
// a 64-bit daemon reads. But such a process changes only its 32-bit copy, so
// its cwd and environment read here are the ones it started with.
const PEB_PARAMETERS: usize = 0x20;
const PARAMETERS_CURRENT_DIRECTORY: usize = 0x38;
const PARAMETERS_ENVIRONMENT: usize = 0x80;
const PARAMETERS_ENVIRONMENT_SIZE: usize = 0x3f0;
const ENVIRONMENT_MAX: usize = 4 * 1024 * 1024;

#[link(name = "ntdll", kind = "raw-dylib")]
unsafe extern "system" {
    // Not in the SDK headers; resumes every thread of a process created suspended.
    fn NtResumeProcess(process: HANDLE) -> i32;
}

struct Handle(HANDLE);

impl Drop for Handle {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.0) };
    }
}

unsafe impl Send for Handle {}
unsafe impl Sync for Handle {}

fn wide(text: &OsStr) -> Vec<u16> {
    text.encode_wide().chain(std::iter::once(0)).collect()
}

fn open_process(pid: i32, access: u32) -> Option<Handle> {
    let pid = u32::try_from(pid).ok()?;
    let handle = unsafe { OpenProcess(access, 0, pid) };
    (!handle.is_null()).then_some(Handle(handle))
}

fn creation_time(process: HANDLE) -> Option<u64> {
    let zero = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let (mut created, mut exited, mut kernel, mut user) = (zero, zero, zero, zero);
    let ok = unsafe { GetProcessTimes(process, &mut created, &mut exited, &mut kernel, &mut user) };
    (ok != 0).then(|| u64::from(created.dwHighDateTime) << 32 | u64::from(created.dwLowDateTime))
}

// A process this user may not open has no creation time here.
fn start_of(pid: i32) -> u64 {
    open_process(pid, PROCESS_QUERY_LIMITED_INFORMATION)
        .and_then(|process| creation_time(process.0))
        .unwrap_or(0)
}

// The process table without creation times, which cost one open per process.
fn rows() -> Vec<winlogic::Row> {
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snapshot == INVALID_HANDLE_VALUE {
        return Vec::new();
    }
    let snapshot = Handle(snapshot);
    let mut entry: PROCESSENTRY32W = unsafe { std::mem::zeroed() };
    entry.dwSize = size_of::<PROCESSENTRY32W>() as u32;
    let mut rows = Vec::new();
    let mut more = unsafe { Process32FirstW(snapshot.0, &mut entry) };
    while more != 0 {
        let name = &entry.szExeFile;
        let len = name.iter().position(|u| *u == 0).unwrap_or(name.len());
        rows.push(winlogic::Row {
            pid: entry.th32ProcessID as i32,
            ppid: entry.th32ParentProcessID as i32,
            starttime: 0,
            comm: winlogic::comm(&String::from_utf16_lossy(&name[..len])),
        });
        more = unsafe { Process32NextW(snapshot.0, &mut entry) };
    }
    rows
}

fn stats(mut rows: Vec<winlogic::Row>) -> impl Iterator<Item = Stat> {
    winlogic::drop_reused_parents(&mut rows);
    let roots = winlogic::pane_roots(&rows);
    rows.into_iter().map(move |row| Stat {
        tty: roots.get(&row.pid).copied().unwrap_or(0),
        pid: row.pid,
        ppid: row.ppid,
        starttime: row.starttime,
        state: ProcState::Running,
        comm: row.comm,
    })
}

/// Every process. `starttime` is the creation time as a FILETIME, 0 for a
/// process this user may not open. `tty` is the pid of the pane's root process.
pub fn processes() -> Vec<Stat> {
    let start = std::time::Instant::now();
    let mut rows = rows();
    for row in &mut rows {
        row.starttime = start_of(row.pid);
    }
    crate::counters::add(&crate::counters::PROC_WALKS, 1);
    crate::counters::add(&crate::counters::PROC_WALK_PIDS, rows.len() as u64);
    crate::counters::since(&crate::counters::PROC_WALK_US, start);
    stats(rows).collect()
}

/// One process, from a fresh snapshot. The pane root needs its ancestors, so
/// the creation time is read for them and for no other process.
pub fn stat(pid: i32) -> io::Result<Option<Stat>> {
    let mut rows = rows();
    for at in winlogic::lineage(&rows, pid) {
        rows[at].starttime = start_of(rows[at].pid);
    }
    Ok(stats(rows).find(|stat| stat.pid == pid))
}

/// Windows has no uid; ownership is `same_user`.
pub fn uid(_pid: i32) -> Option<u32> {
    None
}

pub fn own_uid() -> Option<u32> {
    None
}

// The TOKEN_USER of a process: a header followed by the SID it points to.
fn token_user(process: HANDLE) -> Option<Vec<u64>> {
    let mut token = null_mut();
    if unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) } == 0 {
        return None;
    }
    let token = Handle(token);
    let mut buffer = vec![0u64; 32];
    let mut len = 0;
    let ok = unsafe {
        GetTokenInformation(
            token.0,
            TokenUser,
            buffer.as_mut_ptr().cast(),
            (buffer.len() * 8) as u32,
            &mut len,
        )
    };
    (ok != 0).then_some(buffer)
}

fn sid_of(user: &[u64]) -> PSID {
    unsafe { (*user.as_ptr().cast::<TOKEN_USER>()).User.Sid }
}

fn own_user() -> Option<&'static [u64]> {
    static USER: std::sync::OnceLock<Option<Vec<u64>>> = std::sync::OnceLock::new();
    USER.get_or_init(|| token_user(unsafe { GetCurrentProcess() }))
        .as_deref()
}

/// Whether `pid` runs as this process's user; None when its token cannot be read.
pub fn same_user(pid: i32) -> Option<bool> {
    let ours = own_user()?;
    let process = open_process(pid, PROCESS_QUERY_LIMITED_INFORMATION)?;
    let theirs = token_user(process.0)?;
    Some(unsafe { EqualSid(sid_of(ours), sid_of(&theirs)) } != 0)
}

fn own_sid_string() -> io::Result<String> {
    let user = own_user().ok_or_else(|| io::Error::other("cannot read this user's SID"))?;
    let mut text = null_mut();
    if unsafe { ConvertSidToStringSidW(sid_of(user), &mut text) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut len = 0;
    while unsafe { *text.add(len) } != 0 {
        len += 1;
    }
    let sid = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(text, len) });
    unsafe { LocalFree(text.cast()) };
    Ok(sid)
}

/// A security descriptor that names this user as owner and admits no one else.
pub struct OwnerOnly(PSECURITY_DESCRIPTOR);

impl OwnerOnly {
    /// `inherit` makes files and directories created inside inherit the entry.
    pub fn new(inherit: bool) -> io::Result<Self> {
        let sid = own_sid_string()?;
        let flags = if inherit { "OICI" } else { "" };
        let sddl = wide(OsStr::new(&format!("O:{sid}D:P(A;{flags};GA;;;{sid})")));
        let mut descriptor = null_mut();
        let ok = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                SDDL_REVISION_1,
                &mut descriptor,
                null_mut(),
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(descriptor))
    }

    /// Valid while `self` lives.
    pub fn attributes(&self) -> SECURITY_ATTRIBUTES {
        SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: self.0,
            bInheritHandle: 0,
        }
    }

    fn dacl(&self) -> io::Result<*mut ACL> {
        let (mut present, mut defaulted, mut dacl) = (0, 0, null_mut());
        let ok =
            unsafe { GetSecurityDescriptorDacl(self.0, &mut present, &mut dacl, &mut defaulted) };
        if ok == 0 || present == 0 {
            return Err(io::Error::other("owner-only descriptor has no DACL"));
        }
        Ok(dacl)
    }
}

impl Drop for OwnerOnly {
    fn drop(&mut self) {
        unsafe { LocalFree(self.0) };
    }
}

/// Whether the kernel object behind `handle` (a pipe) is owned by this user.
/// The handle needs READ_CONTROL.
pub fn owned_by_this_user(object: &impl AsRawHandle) -> bool {
    let Some(ours) = own_user() else {
        return false;
    };
    let (mut owner, mut descriptor) = (null_mut(), null_mut());
    let status = unsafe {
        GetSecurityInfo(
            object.as_raw_handle(),
            SE_KERNEL_OBJECT,
            OWNER_SECURITY_INFORMATION,
            &mut owner,
            null_mut(),
            null_mut(),
            null_mut(),
            &mut descriptor,
        )
    };
    if status != 0 {
        return false;
    }
    let same = !owner.is_null() && unsafe { EqualSid(owner, sid_of(ours)) } != 0;
    unsafe { LocalFree(descriptor) };
    same
}

// The 48 bytes of PROCESS_BASIC_INFORMATION: exit status, PEB address, affinity,
// priority, pid, parent pid.
fn basic_information(process: HANDLE) -> Option<[usize; 6]> {
    let mut info = [0usize; 6];
    let status = unsafe {
        NtQueryInformationProcess(
            process,
            ProcessBasicInformation,
            info.as_mut_ptr().cast(),
            size_of_val(&info) as u32,
            null_mut(),
        )
    };
    (status >= 0).then_some(info)
}

/// This process's parent, 0 when it has exited.
pub fn parent_pid() -> i32 {
    let own = unsafe { GetCurrentProcess() };
    let Some(parent) = basic_information(own).map(|info| info[5] as i32) else {
        return 0;
    };
    // The pid of a parent that has exited may name a younger process.
    let started = open_process(parent, PROCESS_QUERY_LIMITED_INFORMATION)
        .and_then(|process| creation_time(process.0));
    match (started, creation_time(own)) {
        (Some(parent_start), Some(own_start)) if parent_start <= own_start => parent,
        _ => 0,
    }
}

fn read_memory(process: HANDLE, address: usize, out: *mut c_void, len: usize) -> Option<()> {
    let mut read = 0;
    let ok = unsafe { ReadProcessMemory(process, address as *const c_void, out, len, &mut read) };
    (ok != 0 && read == len).then_some(())
}

fn read_words<const N: usize>(process: HANDLE, address: usize) -> Option<[usize; N]> {
    let mut words = [0usize; N];
    read_memory(
        process,
        address,
        words.as_mut_ptr().cast(),
        size_of_val(&words),
    )?;
    Some(words)
}

fn read_units(process: HANDLE, address: usize, bytes: usize) -> Option<Vec<u16>> {
    let mut units = vec![0u16; bytes / 2];
    if units.is_empty() {
        return Some(units);
    }
    read_memory(process, address, units.as_mut_ptr().cast(), units.len() * 2)?;
    Some(units)
}

// Another process's RTL_USER_PROCESS_PARAMETERS, opened for reading.
fn parameters(pid: i32) -> Option<(Handle, usize)> {
    if cfg!(not(target_pointer_width = "64")) {
        return None;
    }
    let process = open_process(pid, PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_VM_READ)?;
    let peb = basic_information(process.0)?[1];
    if peb == 0 {
        return None;
    }
    let [parameters] = read_words::<1>(process.0, peb + PEB_PARAMETERS)?;
    (parameters != 0).then_some((process, parameters))
}

/// None for a process this user may not read, or one that has exited.
pub fn cwd(pid: i32) -> Option<PathBuf> {
    let (process, parameters) = parameters(pid)?;
    // A UNICODE_STRING: the length in bytes in the low 16 bits, then the buffer.
    let [lengths, buffer] = read_words::<2>(process.0, parameters + PARAMETERS_CURRENT_DIRECTORY)?;
    let units = read_units(process.0, buffer, lengths & 0xffff)?;
    let dir = String::from_utf16_lossy(&units);
    if dir.is_empty() {
        return None;
    }
    Some(PathBuf::from(winlogic::trim_directory(&dir)))
}

/// The command line split as `CommandLineToArgvW` splits it.
pub fn cmdline(pid: i32) -> Option<Vec<String>> {
    crate::counters::add(&crate::counters::CMDLINE_READS, 1);
    let process = open_process(pid, PROCESS_QUERY_LIMITED_INFORMATION)?;
    // A UNICODE_STRING and its text, which is at most 65534 bytes.
    let mut buffer = vec![0u64; 8200];
    let bytes = buffer.len() * 8;
    let status = unsafe {
        NtQueryInformationProcess(
            process.0,
            ProcessCommandLineInformation,
            buffer.as_mut_ptr().cast(),
            bytes as u32,
            null_mut(),
        )
    };
    if status < 0 {
        return None;
    }
    let string = unsafe { &*buffer.as_ptr().cast::<UNICODE_STRING>() };
    let start = buffer.as_ptr() as usize;
    let text = string.Buffer as usize;
    let len = string.Length as usize;
    if text < start || text + len > start + bytes {
        return None;
    }
    let units = unsafe { std::slice::from_raw_parts(string.Buffer, len / 2) };
    Some(winlogic::split_command_line(&String::from_utf16_lossy(
        units,
    )))
}

/// The environment as NUL-separated `NAME=value` bytes in UTF-8.
pub fn environ(pid: i32) -> Option<Vec<u8>> {
    let (process, parameters) = parameters(pid)?;
    let [block] = read_words::<1>(process.0, parameters + PARAMETERS_ENVIRONMENT)?;
    let [size] = read_words::<1>(process.0, parameters + PARAMETERS_ENVIRONMENT_SIZE)?;
    if block == 0 {
        return None;
    }
    let units = read_units(process.0, block, size.min(ENVIRONMENT_MAX))?;
    Some(winlogic::environ_bytes(&units))
}

fn registry_string(key: &str, value: &str) -> Option<String> {
    let mut text = [0u16; 128];
    let mut bytes = size_of_val(&text) as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            wide(OsStr::new(key)).as_ptr(),
            wide(OsStr::new(value)).as_ptr(),
            RRF_RT_REG_SZ,
            null_mut(),
            text.as_mut_ptr().cast(),
            &mut bytes,
        )
    };
    if status != 0 {
        return None;
    }
    let units = &text[..(bytes as usize / 2).min(text.len())];
    Some(
        String::from_utf16_lossy(units)
            .trim_end_matches('\0')
            .to_owned(),
    )
}

fn registry_number(key: &str, value: &str) -> Option<u32> {
    let mut number = 0u32;
    let mut bytes = size_of::<u32>() as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            wide(OsStr::new(key)).as_ptr(),
            wide(OsStr::new(value)).as_ptr(),
            RRF_RT_REG_DWORD,
            null_mut(),
            (&raw mut number).cast(),
            &mut bytes,
        )
    };
    (status == 0).then_some(number)
}

/// The machine's GUID with the boot counter folded in. Either part that cannot
/// be read counts as zero; `starttime` is an absolute time, so a process key
/// still differs across boots.
pub(super) fn read_boot_id() -> io::Result<String> {
    let machine = registry_string(r"SOFTWARE\Microsoft\Cryptography", "MachineGuid");
    let boots = registry_number(
        r"SYSTEM\CurrentControlSet\Control\Session Manager\Memory Management\PrefetchParameters",
        "BootId",
    );
    let identity = winlogic::boot_identity(&machine.unwrap_or_default(), boots.unwrap_or(0));
    Ok(format!("{identity:032x}"))
}

/// The NetBIOS name Windows puts in every environment.
pub fn hostname() -> String {
    std::env::var("COMPUTERNAME").unwrap_or_default()
}

pub fn stdin_path(_pid: i32) -> Option<PathBuf> {
    None
}

/// ConPTY has no tty device.
pub fn tty_path(_tty: i32) -> Option<PathBuf> {
    None
}

pub fn tty_number(_path: &str) -> Option<i32> {
    None
}

pub fn lower_thread_priority() {
    if unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_LOWEST) } == 0 {
        let error = io::Error::last_os_error();
        eprintln!("switchboard: history writer priority unchanged: {error}");
    }
}

/// The per-user local application data, so the runtime directory is
/// `%LOCALAPPDATA%\switchboard`, as macOS uses `~/Library/Caches/switchboard`.
pub fn runtime_base() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA").map(PathBuf::from)
}

// The pids that own a listening TCP socket of one address family. A table is a
// count followed by rows of `row_words` 32-bit words; the owner is the last word.
fn listener_pids(family: u32, row_words: usize) -> Vec<u32> {
    let mut bytes = 0u32;
    for _ in 0..4 {
        let mut table = vec![0u32; bytes as usize / 4 + 1];
        bytes = (table.len() * 4) as u32;
        let status = unsafe {
            GetExtendedTcpTable(
                table.as_mut_ptr().cast(),
                &mut bytes,
                0,
                family,
                TCP_TABLE_OWNER_PID_LISTENER,
                0,
            )
        };
        if status == ERROR_INSUFFICIENT_BUFFER {
            continue;
        }
        if status != 0 {
            return Vec::new();
        }
        let count = table[0] as usize;
        return (0..count)
            .filter_map(|row| table.get(row * row_words + row_words).copied())
            .collect();
    }
    Vec::new()
}

/// Not read on this OS.
pub fn sockets(_pids: &[i32]) -> HashMap<i32, Vec<Socket>> {
    HashMap::new()
}

/// Which of `pids` own a listening TCP socket.
pub fn listening(pids: &[i32]) -> HashSet<i32> {
    if pids.is_empty() {
        return HashSet::new();
    }
    listener_pids(AF_INET, 6)
        .into_iter()
        .chain(listener_pids(AF_INET6, 14))
        .filter_map(|pid| i32::try_from(pid).ok())
        .filter(|pid| pids.contains(pid))
        .collect()
}

/// `starttime` is the creation time as a FILETIME.
pub fn started_ms(starttime: u64) -> Option<i64> {
    winlogic::filetime_unix_ms(starttime)
}

/// `%USERPROFILE%`, the Windows home.
pub fn home_dir() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE").map(PathBuf::from)
}

fn set_owner_only(dir: &Path) -> io::Result<()> {
    let descriptor = OwnerOnly::new(true)?;
    let status = unsafe {
        SetNamedSecurityInfoW(
            wide(dir.as_os_str()).as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            null_mut(),
            null_mut(),
            descriptor.dacl()?,
            null(),
        )
    };
    if status != 0 {
        return Err(io::Error::from_raw_os_error(status as i32));
    }
    Ok(())
}

/// Create `dir` and its parents, then make `dir` private to this user: a
/// protected DACL that admits only the owner, inherited by what is created inside.
pub fn private_dir(dir: &Path) -> io::Result<()> {
    std::fs::create_dir_all(dir)?;
    set_owner_only(dir)
}

/// Create `dir` and its parents; only the ones created here are private.
pub fn private_dirs_create(dir: &Path) -> io::Result<()> {
    let mut missing = Vec::new();
    let mut at = dir;
    while !at.exists() {
        missing.push(at);
        match at.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => at = parent,
            _ => break,
        }
    }
    let descriptor = OwnerOnly::new(true)?;
    let attributes = descriptor.attributes();
    for dir in missing.into_iter().rev() {
        if unsafe { CreateDirectoryW(wide(dir.as_os_str()).as_ptr(), &attributes) } != 0 {
            continue;
        }
        let error = io::Error::last_os_error();
        if error.raw_os_error() != Some(ERROR_ALREADY_EXISTS as i32) {
            return Err(error);
        }
    }
    Ok(())
}

/// Create a new file private to this user; fails if `path` exists.
pub fn private_file(path: &Path) -> io::Result<File> {
    let descriptor = OwnerOnly::new(false)?;
    let handle = unsafe {
        CreateFileW(
            wide(path.as_os_str()).as_ptr(),
            GENERIC_WRITE,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            &descriptor.attributes(),
            CREATE_NEW,
            FILE_ATTRIBUTE_NORMAL,
            null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { File::from_raw_handle(handle) })
}

/// Opening a file never blocks on Windows.
pub fn open_nonblocking(path: &Path) -> io::Result<File> {
    File::open(path)
}

/// ConPTY has no terminal device to write to.
pub fn open_own_tty(_path: &Path) -> io::Result<File> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "Windows has no terminal device to write to",
    ))
}

/// The file's identity on its volume: the file index. 0 when it cannot be read.
pub fn file_identity(path: &Path, _meta: &std::fs::Metadata) -> u64 {
    // No access is needed to read the index; the flag lets a directory open.
    let opened = std::fs::OpenOptions::new()
        .access_mode(0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path);
    let Ok(file) = opened else {
        return 0;
    };
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return 0;
    }
    u64::from(info.nFileIndexHigh) << 32 | u64::from(info.nFileIndexLow)
}

/// Windows marks programs by extension, not by mode.
pub fn is_executable(path: &Path) -> bool {
    let program = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| ["exe", "com", "bat", "cmd"].contains(&e.to_ascii_lowercase().as_str()));
    program && path.is_file()
}

/// Windows has no socket files.
pub fn is_socket(_kind: &std::fs::FileType) -> bool {
    false
}

pub fn random_bytes(bytes: &mut [u8]) -> io::Result<()> {
    if unsafe { ProcessPrng(bytes.as_mut_ptr(), bytes.len()) } == 0 {
        return Err(io::Error::other("the system random generator failed"));
    }
    Ok(())
}

/// The path's encoded bytes, UTF-8 for any valid path.
pub fn path_bytes(path: &Path) -> &[u8] {
    path.as_os_str().as_encoded_bytes()
}

/// Decoded as UTF-8, replacing what is not.
pub fn path_from_bytes(bytes: &[u8]) -> PathBuf {
    PathBuf::from(String::from_utf8_lossy(bytes).into_owned())
}

pub use winlogic::program_name;

/// A command line run by the shell: `cmd /S /C "COMMAND"`. `/S` makes cmd strip
/// only the outer quotes, so the command reaches it as written.
pub fn shell_command(command: &str) -> tokio::process::Command {
    let mut shell = tokio::process::Command::new("cmd");
    shell.arg("/S").arg("/C").raw_arg(format!("\"{command}\""));
    shell
}

/// A Job Object holding a spawned command and everything it starts.
pub struct ProcessGroup(Handle);

impl ProcessGroup {
    /// Kill every process in the job. Best effort.
    pub fn kill(&self) {
        unsafe { TerminateJobObject(self.0.0, 1) };
    }
}

/// Spawn `command` inside a new Job Object. It starts suspended and runs only
/// once it is in the job, so nothing it starts can escape.
pub fn spawn_group(
    command: &mut tokio::process::Command,
) -> io::Result<(tokio::process::Child, ProcessGroup)> {
    let job = unsafe { CreateJobObjectW(null(), null()) };
    if job.is_null() {
        return Err(io::Error::last_os_error());
    }
    let job = Handle(job);
    let mut child = command
        .creation_flags(CREATE_SUSPENDED | CREATE_NO_WINDOW)
        .spawn()?;
    let started = match child.raw_handle() {
        None => Err(io::Error::other("the child has no process handle")),
        Some(process) if unsafe { AssignProcessToJobObject(job.0, process) } == 0 => {
            Err(io::Error::last_os_error())
        }
        Some(process) if unsafe { NtResumeProcess(process) } < 0 => {
            Err(io::Error::other("the child could not be resumed"))
        }
        Some(_) => Ok(()),
    };
    if let Err(error) = started {
        let _ = child.start_kill();
        return Err(error);
    }
    Ok((child, ProcessGroup(job)))
}

/// Spawn `command` with no console and in a process group of its own, so the
/// terminal's Ctrl+C and the daemon's exit do not reach it.
pub fn spawn_detached(command: &mut tokio::process::Command) -> io::Result<tokio::process::Child> {
    command
        .creation_flags(CREATE_NEW_PROCESS_GROUP | DETACHED_PROCESS)
        .spawn()
}

/// Windows cannot replace a process: run `command`, wait, and exit with its
/// code. Returns only when the command could not start.
pub fn exec(command: &mut std::process::Command) -> io::Error {
    match command.status() {
        Ok(status) => std::process::exit(status.code().unwrap_or(1)),
        Err(error) => error,
    }
}

/// Resolves on Ctrl+C, Ctrl+Break, a closed console, logoff or shutdown.
pub async fn shutdown_signal() {
    let (Ok(mut ctrl_break), Ok(mut close), Ok(mut logoff), Ok(mut shutdown)) = (
        windows::ctrl_break(),
        windows::ctrl_close(),
        windows::ctrl_logoff(),
        windows::ctrl_shutdown(),
    ) else {
        let _ = tokio::signal::ctrl_c().await;
        return;
    };
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = ctrl_break.recv() => {}
        _ = close.recv() => {}
        _ = logoff.recv() => {}
        _ = shutdown.recv() => {}
    }
}

/// A wait registered on a process handle; the thread pool marks `done` when the
/// process exits.
pub struct ExitWatch {
    wait: HANDLE,
    sender: *mut tokio::sync::watch::Sender<bool>,
    done: tokio::sync::watch::Receiver<bool>,
    _process: Handle,
}

unsafe impl Send for ExitWatch {}
unsafe impl Sync for ExitWatch {}

unsafe extern "system" fn exit_seen(context: *mut c_void, _timed_out: bool) {
    let sender = unsafe { &*context.cast::<tokio::sync::watch::Sender<bool>>() };
    let _ = sender.send(true);
}

/// Watch a process for exit. None when the process has exited, was not created
/// at `starttime`, or may not be opened.
pub fn watch_exit(pid: i32, starttime: u64) -> Option<ExitWatch> {
    let process = open_process(pid, PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION)?;
    // Mismatch means a new process has replaced the one we meant to watch on this pid
    if creation_time(process.0)? != starttime {
        return None;
    }
    // A process that has exited stays openable while anyone holds a handle to it.
    if unsafe { WaitForSingleObject(process.0, 0) } == WAIT_OBJECT_0 {
        return None;
    }
    let (sender, done) = tokio::sync::watch::channel(false);
    let sender = Box::into_raw(Box::new(sender));
    let mut wait = null_mut();
    let ok = unsafe {
        RegisterWaitForSingleObject(
            &mut wait,
            process.0,
            Some(exit_seen),
            sender.cast(),
            INFINITE,
            WT_EXECUTEONLYONCE,
        )
    };
    if ok == 0 {
        drop(unsafe { Box::from_raw(sender) });
        return None;
    }
    Some(ExitWatch {
        wait,
        sender,
        done,
        _process: process,
    })
}

impl Drop for ExitWatch {
    fn drop(&mut self) {
        // INVALID_HANDLE_VALUE waits for a running callback, so the sender is
        // freed only after its last use.
        unsafe {
            UnregisterWaitEx(self.wait, INVALID_HANDLE_VALUE);
            drop(Box::from_raw(self.sender));
        }
    }
}

pub(super) async fn exited(watch: &ExitWatch) -> io::Result<()> {
    let mut done = watch.done.clone();
    done.wait_for(|exited| *exited)
        .await
        .map(drop)
        .map_err(|_| io::Error::other("the exit watch closed"))
}
