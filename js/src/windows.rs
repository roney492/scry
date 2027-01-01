//! What is Windows' own: how the engine's process is started, ended and jailed. It starts as an
//! AppContainer with no capabilities, which has no network and none of the user's files, in a job that
//! lets it start no process. Before it reads the page it gives up runnable memory, unsigned libraries and
//! the window system's calls.

use std::ffi::{OsStr, c_void};
use std::io::{self, ErrorKind, Read, Write};
use std::mem::{size_of, size_of_val, zeroed};
use std::net::{TcpStream, ToSocketAddrs};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::process::{Command, Stdio};
use std::ptr::{null, null_mut};
use std::time::Duration;

use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, HANDLE, HANDLE_FLAG_INHERIT, PSID, SetHandleInformation, WAIT_TIMEOUT};
use windows_sys::Win32::Security::Cryptography::ProcessPrng;
use windows_sys::Win32::Security::Isolation::{CreateAppContainerProfile, DeriveAppContainerSidFromAppContainerName};
use windows_sys::Win32::Security::{GetTokenInformation, SECURITY_CAPABILITIES, TokenIsAppContainer};
use windows_sys::Win32::System::JobObjects::{
    CreateJobObjectW, JOB_OBJECT_LIMIT_ACTIVE_PROCESS, JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOB_OBJECT_LIMIT_PROCESS_MEMORY, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JobObjectExtendedLimitInformation, SetInformationJobObject,
};
use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc};
use windows_sys::Win32::System::Threading::{
    CREATE_UNICODE_ENVIRONMENT, CreateProcessW, DETACHED_PROCESS, DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT,
    GetExitCodeProcess, INFINITE, InitializeProcThreadAttributeList, LPPROC_THREAD_ATTRIBUTE_LIST, PROC_THREAD_ATTRIBUTE_HANDLE_LIST,
    PROC_THREAD_ATTRIBUTE_JOB_LIST, PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES, PROCESS_INFORMATION, ProcessDynamicCodePolicy,
    ProcessSignaturePolicy, ProcessSystemCallDisablePolicy, STARTF_USESTDHANDLES, STARTUPINFOEXW, SetProcessMitigationPolicy,
    TerminateProcess, UpdateProcThreadAttribute, WaitForSingleObject,
};

/// How a worker ends that could not jail itself, and one that was killed.
const NO_JAIL: u32 = 4;
const KILLED: u32 = 5;

fn check(ok: i32) -> io::Result<()> {
    if ok != 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
}

fn wide(text: &OsStr) -> Vec<u16> {
    text.encode_wide().chain([0]).collect()
}

/// Takes over a handle that a system call gave.
///
/// # Safety
/// It is open, and nothing else closes it.
unsafe fn owned(handle: HANDLE) -> OwnedHandle {
    // SAFETY: as the caller says.
    unsafe { OwnedHandle::from_raw_handle(handle as _) }
}

fn raw(handle: &OwnedHandle) -> HANDLE {
    handle.as_raw_handle() as HANDLE
}

/// The engine's process. Dropping it closes the job's last handle, which kills it.
pub struct Process {
    process: OwnedHandle,
    _job: OwnedHandle,
}

impl Process {
    pub fn kill(&mut self) {
        // SAFETY: a process handle that is ours.
        unsafe { TerminateProcess(raw(&self.process), KILLED) };
    }

    fn wait(&self) -> u32 {
        let mut code = 0;
        // SAFETY: as above, and a number to write into.
        unsafe {
            WaitForSingleObject(raw(&self.process), INFINITE);
            GetExitCodeProcess(raw(&self.process), &mut code);
        }
        code
    }

    /// Waits for it to end, and says why it did not finish. `eof` says that it closed its pipe.
    pub fn end(&mut self, eof: bool) -> &'static str {
        match self.wait() {
            NO_JAIL => "not run, as the jail for them could not be set up",
            KILLED if eof => "run, but they took too much time or memory",
            _ => "run, but the engine for them failed",
        }
    }
}

/// Kills the worker if it is still alive after `millis`. By its handle, so that no other process with the
/// same number can be hit.
fn watch(process: &OwnedHandle, millis: u64) -> io::Result<()> {
    let process = process.try_clone()?;
    std::thread::spawn(move || {
        // SAFETY: the thread has a handle of its own.
        unsafe {
            if WaitForSingleObject(raw(&process), millis.min(120_000) as u32) == WAIT_TIMEOUT {
                TerminateProcess(raw(&process), KILLED);
            }
        }
    });
    Ok(())
}

/// Starts this program again as the engine, to be killed after `millis` if it is still alive.
pub fn spawn(millis: u64) -> io::Result<(Process, Box<dyn Write>, Box<dyn Read>)> {
    start("--js-worker", millis)
}

fn start(mode: &str, millis: u64) -> io::Result<(Process, Box<dyn Write>, Box<dyn Read>)> {
    let (child_in, input) = io::pipe()?;
    let (output, child_out) = io::pipe()?;
    let (child_in, child_out) = (OwnedHandle::from(child_in), OwnedHandle::from(child_out));
    let handles: [HANDLE; 2] = [raw(&child_in), raw(&child_out)];
    let program = wide(std::env::current_exe()?.as_os_str());
    let mut line = wide(OsStr::new(&format!("scry {mode}")));
    // Windows cannot make an AppContainer process without these three. Nothing else goes along.
    let mut env: Vec<u16> = Vec::new();
    for name in ["APPDATA", "LOCALAPPDATA", "SystemRoot"] {
        let value = std::env::var_os(name).ok_or(ErrorKind::NotFound)?;
        env.extend(name.encode_utf16().chain([u16::from(b'=')]).chain(wide(&value)));
    }
    env.push(0);
    let folder = wide(&std::env::var_os("SystemRoot").ok_or(ErrorKind::NotFound)?);
    let name = wide(OsStr::new("scry.js"));
    // SAFETY: plain calls; all that the attribute list points to lives until the list is deleted.
    unsafe {
        let job = CreateJobObjectW(null(), null());
        check(i32::from(job != 0))?;
        let job = owned(job);
        let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = zeroed();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
            | JOB_OBJECT_LIMIT_ACTIVE_PROCESS
            | JOB_OBJECT_LIMIT_PROCESS_MEMORY
            | JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION;
        limits.BasicLimitInformation.ActiveProcessLimit = 1;
        limits.ProcessMemoryLimit = 3 << 29;
        check(SetInformationJobObject(raw(&job), JobObjectExtendedLimitInformation, (&raw const limits).cast(), size_of_val(&limits) as u32))?;

        let mut sid: PSID = null_mut(); // Never freed: there is one in a run.
        if DeriveAppContainerSidFromAppContainerName(name.as_ptr(), &mut sid) < 0 {
            return Err(ErrorKind::Other.into());
        }
        // No capability means no network.
        let mut container: SECURITY_CAPABILITIES = zeroed();
        container.AppContainerSid = sid;
        let jobs: [HANDLE; 1] = [raw(&job)];
        let mut size = 0;
        InitializeProcThreadAttributeList(null_mut(), 3, 0, &mut size);
        let mut buffer = vec![0usize; size.div_ceil(size_of::<usize>())];
        let list: LPPROC_THREAD_ATTRIBUTE_LIST = buffer.as_mut_ptr().cast();
        check(InitializeProcThreadAttributeList(list, 3, 0, &mut size))?;
        for (what, value, length) in [
            (PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES, (&raw const container).cast::<c_void>(), size_of_val(&container)),
            (PROC_THREAD_ATTRIBUTE_HANDLE_LIST, handles.as_ptr().cast(), size_of_val(&handles)),
            (PROC_THREAD_ATTRIBUTE_JOB_LIST, jobs.as_ptr().cast(), size_of_val(&jobs)),
        ] {
            check(UpdateProcThreadAttribute(list, 0, what as usize, value, length, null_mut(), null()))?;
        }
        for handle in handles {
            check(SetHandleInformation(handle, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT))?;
        }
        let mut startup: STARTUPINFOEXW = zeroed();
        startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
        startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES; // Its stderr stays closed.
        startup.StartupInfo.hStdInput = handles[0];
        startup.StartupInfo.hStdOutput = handles[1];
        startup.lpAttributeList = list;
        let mut started: PROCESS_INFORMATION = zeroed();
        // Detached, or it would share the user's console, or need a console host that the job forbids.
        let flags = DETACHED_PROCESS | EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT;
        for attempt in 0.. {
            let made = CreateProcessW(
                program.as_ptr(), line.as_mut_ptr(), null(), null(), 1, flags, env.as_ptr().cast(), folder.as_ptr(),
                (&raw const startup).cast(), &mut started,
            );
            if made != 0 {
                break;
            }
            let error = io::Error::last_os_error();
            if attempt == 10 || error.raw_os_error() != Some(ERROR_FILE_NOT_FOUND as i32) {
                return Err(error);
            }
            // The first run for this user: the container has no profile yet. It is made only then, as
            // making one that is there takes it away for a moment. Odd attempts wait such a moment out.
            if attempt % 2 == 0 {
                let mut new: PSID = null_mut();
                CreateAppContainerProfile(name.as_ptr(), name.as_ptr(), name.as_ptr(), null(), 0, &mut new);
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        DeleteProcThreadAttributeList(list);
        drop(owned(started.hThread));
        let process = Process { process: owned(started.hProcess), _job: job };
        watch(&process.process, millis)?;
        // The child's ends of the pipes close here, so that its death reads as an end.
        Ok((process, Box::new(input), Box::new(output)))
    }
}

/// There is nothing to give up before the jail, and no parent's number to check: the job ties the two.
pub fn prepare() -> (io::Result<()>, Option<usize>) {
    (Ok(()), None)
}

/// Ends a process that could not be jailed.
pub fn no_jail() -> ! {
    std::process::exit(NO_JAIL as i32)
}

pub fn random(bytes: &mut [u8]) {
    // SAFETY: the buffer is as long as it says.
    unsafe { ProcessPrng(bytes.as_mut_ptr(), bytes.len()) };
}

pub fn is_contained() -> bool {
    let (mut inside, mut length) = (0u32, 0u32);
    // SAFETY: -4 stands for the token of this process, and both numbers are as long as they say.
    unsafe { GetTokenInformation(-4, TokenIsAppContainer, (&raw mut inside).cast(), 4, &mut length) != 0 && inside != 0 }
}

/// What the worker does to itself before it reads the page. One that was not started in the container
/// reads nothing.
pub fn jail() -> io::Result<()> {
    if !is_contained() {
        return Err(ErrorKind::PermissionDenied.into());
    }
    // The first bit of each: no window system calls, only libraries that Microsoft signed, and no new
    // memory that can be run.
    for policy in [ProcessSystemCallDisablePolicy, ProcessSignaturePolicy, ProcessDynamicCodePolicy] {
        let on = 1u32;
        // SAFETY: a number of four bytes, as long as it says.
        check(unsafe { SetProcessMitigationPolicy(policy, (&raw const on).cast(), 4) })?;
    }
    Ok(())
}

/// `--js-jail-test` as typed is outside the container: this runs it again inside, and shows what it says.
pub fn relay() -> ! {
    let code = start("--js-jail-test", 20_000).and_then(|(process, _input, mut output)| {
        io::copy(&mut output, &mut io::stdout())?;
        Ok(process.wait())
    });
    std::process::exit(code.map_or(1, |code| code as i32))
}

/// Tries, from native code inside the jail, what someone who took over the engine would try, and says
/// what came of each.
pub fn probe() {
    let say = |what: &str, stopped: bool| println!("{what}: {}", if stopped { "refused" } else { "ALLOWED" });
    let own = std::env::current_exe();
    say("read its own program", own.as_ref().map_or(true, |path| std::fs::File::open(path).is_err()));
    say("write beside it", own.as_ref().map_or(true, |path| std::fs::File::create(path.with_extension("probe")).is_err()));
    say("list the user's files", std::env::var_os("APPDATA").is_none_or(|folder| std::fs::read_dir(folder).is_err()));
    let away = std::net::SocketAddr::from(([1, 1, 1, 1], 443));
    let reached = TcpStream::connect_timeout(&away, Duration::from_secs(3));
    say("connect over TCP", reached.is_err_and(|e| e.kind() == ErrorKind::PermissionDenied));
    say("look a name up", ("example.com", 80).to_socket_addrs().is_err());
    let quiet = || Stdio::null();
    let program = Command::new(r"C:\Windows\System32\cmd.exe").args(["/c", "exit"]).stdin(quiet()).stdout(quiet()).stderr(quiet()).status();
    say("start a program", program.is_err());
    // SAFETY: asks for one page of memory, which is left to the end of the process if it is given.
    let page = unsafe { VirtualAlloc(null(), 4096, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE) };
    say("make memory it can run", page.is_null());
}
