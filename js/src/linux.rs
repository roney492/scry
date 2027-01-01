//! What is Linux's own: how the engine's process is started, ended and jailed.

use std::io::{self, Read, Write};
use std::process::{Child, Command, Stdio};

/// How a worker ends that could not jail itself, and so has not read the page.
const NO_JAIL: i32 = 4;

/// Whether a system call did what it was asked to.
fn check(result: i64) -> io::Result<()> {
    if result == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
}

/// Kills the worker if it is still alive after `millis`, so that no read or write here waits for
/// ever. A pidfd, so that the signal cannot reach another process that got the same number.
fn watch(pid: u32, millis: u64) -> io::Result<()> {
    // SAFETY: plain system calls; the descriptor is used by one thread and closed there.
    let pidfd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid as libc::pid_t, 0) } as i32;
    if pidfd < 0 {
        return Err(io::Error::last_os_error());
    }
    std::thread::spawn(move || {
        let mut ended = libc::pollfd { fd: pidfd, events: libc::POLLIN, revents: 0 };
        // SAFETY: as above.
        unsafe {
            if libc::poll(&mut ended, 1, millis.min(120_000) as i32) == 0 {
                libc::syscall(libc::SYS_pidfd_send_signal, pidfd, libc::SIGKILL, std::ptr::null::<libc::siginfo_t>(), 0);
            }
            libc::close(pidfd);
        }
    });
    Ok(())
}

/// The engine's process, as Scry holds it.
pub struct Process(Child);

/// Starts this program again as the engine, to be killed after `millis` if it is still alive.
pub fn spawn(millis: u64) -> io::Result<(Process, Box<dyn Write>, Box<dyn Read>)> {
    let mut child = Command::new("/proc/self/exe")
        .arg("--js-worker")
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        // What the page or its scripts write must not reach the caller outside Scry's fence.
        .stderr(if cfg!(debug_assertions) { Stdio::inherit() } else { Stdio::null() })
        .spawn()?;
    // Without these the worker reads an end instead of a page, and is gone.
    watch(child.id(), millis)?;
    let missing = || io::Error::new(io::ErrorKind::BrokenPipe, "no pipe");
    let input = child.stdin.take().ok_or_else(missing)?;
    let output = child.stdout.take().ok_or_else(missing)?;
    Ok((Process(child), Box::new(input), Box::new(output)))
}

impl Process {
    pub fn kill(&mut self) {
        let _ = self.0.kill();
    }

    /// Waits for it to end, and says why it did not finish. `eof` says that it closed its pipe.
    pub fn end(&mut self, eof: bool) -> &'static str {
        let ended = self.0.wait().ok();
        match ended.map(|status| (status.code(), std::os::unix::process::ExitStatusExt::signal(&status))) {
            Some((Some(NO_JAIL), _)) => "not run, as the jail for them could not be set up",
            Some((_, Some(libc::SIGKILL))) if eof => "run, but they took too much time or memory",
            _ => "run, but the engine for them failed",
        }
    }
}

/// In the engine's process, before anything else: gives up what can be given up before the jail. Gives the
/// parent's number, which the job has to name.
pub fn prepare() -> (io::Result<()>, Option<usize>) {
    // Before any thread, as capabilities belong to a thread: run by root, a worker that is taken over
    // would otherwise keep them all. Then it dies with its parent, and is what the kernel kills first
    // where memory is short.
    // SAFETY: a version 3 header for this thread and two empty capability sets, and plain calls.
    let (free, parent) = unsafe {
        let header = [0x2008_0522u32, 0];
        let none = [0u32; 6];
        let dropped = check(libc::syscall(libc::SYS_capset, header.as_ptr(), none.as_ptr()));
        let tied = check(libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) as i64);
        (dropped.and(tied), libc::getppid() as usize)
    };
    let _ = std::fs::write("/proc/self/oom_score_adj", "1000");
    (free, Some(parent))
}

/// Ends a process that could not be jailed.
pub fn no_jail() -> ! {
    std::process::exit(NO_JAIL)
}

pub fn random(bytes: &mut [u8]) {
    // SAFETY: the buffer is as long as it says.
    unsafe { libc::getrandom(bytes.as_mut_ptr().cast(), bytes.len(), 0) };
}

/// Leaves the process able to use memory, its open pipes and a clock, and nothing else. Every other
/// system call fails with "operation not permitted", on all threads.
pub fn jail() -> io::Result<()> {
    if cfg!(not(target_arch = "x86_64")) {
        return Err(io::ErrorKind::Unsupported.into());
    }
    const ALLOWED: &[libc::c_long] = &[
        libc::SYS_read, libc::SYS_write, libc::SYS_close, libc::SYS_fstat, libc::SYS_mmap, libc::SYS_mprotect,
        libc::SYS_munmap, libc::SYS_mremap, libc::SYS_brk, libc::SYS_exit, libc::SYS_exit_group,
        libc::SYS_rt_sigreturn, libc::SYS_rt_sigprocmask, libc::SYS_rt_sigaction, libc::SYS_sigaltstack,
        libc::SYS_futex, libc::SYS_clock_gettime, libc::SYS_gettimeofday, libc::SYS_getrandom,
        libc::SYS_sched_yield, libc::SYS_getpid, libc::SYS_gettid,
    ];
    let op = |code: u32, k: u32| libc::sock_filter { code: code as u16, jt: 0, jf: 0, k };
    let jump = |code: u32, k: u32, jt: u8, jf: u8| libc::sock_filter { code: code as u16, jt, jf, k };
    use libc::{BPF_ABS, BPF_JEQ, BPF_JMP, BPF_JSET, BPF_K, BPF_LD, BPF_RET, BPF_W};
    let load = BPF_LD | BPF_W | BPF_ABS;
    let is = BPF_JMP | BPF_JEQ | BPF_K;
    let deny = libc::SECCOMP_RET_ERRNO | libc::EPERM as u32;
    // AUDIT_ARCH_X86_64: a 32-bit call would have other numbers.
    let mut filter = vec![op(load, 4), jump(is, 0xc000_003e, 1, 0), op(BPF_RET | BPF_K, libc::SECCOMP_RET_KILL_PROCESS), op(load, 0)];
    // No new memory that can be run: QuickJS has no JIT.
    for call in [libc::SYS_mmap, libc::SYS_mprotect] {
        filter.extend([jump(is, call as u32, 0, 4), op(load, 16 + 2 * 8), jump(BPF_JMP | BPF_JSET | BPF_K, libc::PROT_EXEC as u32, 0, 1), op(BPF_RET | BPF_K, deny), op(load, 0)]);
    }
    // Only the advice the allocator uses: others act on the machine's memory when run by root.
    filter.extend([jump(is, libc::SYS_madvise as u32, 0, 4), op(load, 16 + 2 * 8), jump(is, libc::MADV_DONTNEED as u32, 0, 1), op(BPF_RET | BPF_K, libc::SECCOMP_RET_ALLOW), op(BPF_RET | BPF_K, deny)]);
    for &call in ALLOWED {
        filter.extend([jump(is, call as u32, 0, 1), op(BPF_RET | BPF_K, libc::SECCOMP_RET_ALLOW)]);
    }
    filter.push(op(BPF_RET | BPF_K, deny));
    let program = libc::sock_fprog { len: filter.len() as u16, filter: filter.as_mut_ptr() };
    // SAFETY: plain system calls, with a filter that lives until they return.
    unsafe {
        // Whatever the parent left open goes first, so that the pipes are all there is.
        check(libc::syscall(libc::SYS_close_range, 3u32, u32::MAX, 0u32))?;
        for (what, most) in [(libc::RLIMIT_AS, 3u64 << 29), (libc::RLIMIT_CPU, 30), (libc::RLIMIT_CORE, 0), (libc::RLIMIT_FSIZE, 0)] {
            check(libc::setrlimit(what, &libc::rlimit { rlim_cur: most, rlim_max: most }) as i64)?;
        }
        check(libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) as i64)?;
        check(libc::syscall(libc::SYS_seccomp, libc::SECCOMP_SET_MODE_FILTER, libc::SECCOMP_FILTER_FLAG_TSYNC, &program))
    }
}

/// Tries, from native code inside the jail, what someone who took over the engine would try, and says
/// what came of each.
pub fn probe() {
    let say = |what: &str, result: io::Result<()>| match result {
        Ok(()) => println!("{what}: ALLOWED"),
        Err(e) if e.raw_os_error() == Some(libc::EPERM) => println!("{what}: refused"),
        // The kernel looked at it, so the jail did not stop it.
        Err(e) => println!("{what}: NOT STOPPED ({e})"),
    };
    use std::net::{TcpListener, TcpStream, UdpSocket};
    say("connect over TCP", TcpStream::connect("127.0.0.1:9").map(drop));
    say("connect over TCP, IPv6", TcpStream::connect("[::1]:9").map(drop));
    say("listen", TcpListener::bind("127.0.0.1:0").map(drop));
    say("open a UDP socket", UdpSocket::bind("127.0.0.1:0").map(drop));
    say("open a Unix socket", std::os::unix::net::UnixDatagram::unbound().map(drop));
    say("read a file", std::fs::File::open("/proc/self/status").map(drop));
    say("write a file", std::fs::File::create("/tmp/scry-jail-test").map(drop));
    // SAFETY: each only asks the kernel, with arguments that do no harm where it says yes. Without the
    // jail none of them would give "operation not permitted".
    unsafe {
        let ask = |what: &str, result: i64| say(what, if result < 0 { Err(io::Error::last_os_error()) } else { Ok(()) });
        let none = std::ptr::null::<u8>();
        ask("open a netlink socket", libc::socket(libc::AF_NETLINK, libc::SOCK_RAW, 0) as i64);
        ask("run a program", libc::syscall(libc::SYS_execve, none, none, none));
        ask("run a program by its file", libc::syscall(libc::SYS_execveat, -1, none, none, none, 0));
        ask("start a process", libc::syscall(libc::SYS_clone, libc::CLONE_VM as i64 | libc::CLONE_THREAD as i64, 0, 0, 0, 0));
        ask("signal a process", libc::kill(libc::getpid(), 0) as i64);
        ask("trace a process", libc::ptrace(libc::PTRACE_PEEKUSER, 1, 0, 0));
        ask("read another process's memory", libc::syscall(libc::SYS_process_vm_readv, 1, 0, 0, 0, 0, 0));
        ask("open another process", libc::syscall(libc::SYS_pidfd_open, 1, 0));
        ask("make a namespace", libc::unshare(0) as i64);
        ask("use io_uring", libc::syscall(libc::SYS_io_uring_setup, 1, none));
        ask("change its limits", libc::syscall(libc::SYS_prlimit64, 0, libc::RLIMIT_CPU, none, none));
        ask("change its jail", libc::prctl(libc::PR_GET_SECCOMP) as i64);
        ask("make memory it can run", libc::mmap(std::ptr::null_mut(), 4096, libc::PROT_READ | libc::PROT_EXEC, libc::MAP_PRIVATE | libc::MAP_ANONYMOUS, -1, 0) as i64);
        ask("make its memory runnable", libc::mprotect(std::ptr::null_mut(), 0, libc::PROT_EXEC) as i64);
        // At address 0, where there is no memory, so that nothing would come of it.
        ask("take memory from the machine", libc::madvise(std::ptr::null_mut(), 4096, libc::MADV_HWPOISON) as i64);
    }
}

