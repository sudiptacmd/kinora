//! Platform policy setup. The worker receives no media bytes before this step.

#[cfg(target_os = "linux")]
mod linux {
    use std::collections::BTreeMap;
    use std::io;

    use landlock::{
        ABI, Access, AccessFs, PathBeneath, PathFd, Ruleset, RulesetAttr, RulesetCreatedAttr,
        RulesetStatus,
    };
    use seccompiler::{
        BpfProgram, SeccompAction, SeccompCmpArgLen, SeccompCmpOp, SeccompCondition, SeccompFilter,
        SeccompRule,
    };

    /// Address-space limit of the general decoder worker.
    pub const DECODER_ADDRESS_SPACE: u64 = 6 * 1024 * 1024 * 1024;
    /// Address-space limit of the real-time camera worker (up to 8 small VP8/VP9 streams).
    pub const CAMERA_ADDRESS_SPACE: u64 = 2 * 1024 * 1024 * 1024;

    pub fn prepare(parent: u32, address_space: u64) -> io::Result<()> {
        // SAFETY: these prctl operations take integer arguments; getppid takes none.
        unsafe {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL, 0, 0, 0) != 0
                || libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0
                || libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0) != 0
            {
                return Err(io::Error::last_os_error());
            }
            if libc::getppid() as u32 != parent {
                return Err(io::Error::other("decoder parent exited"));
            }
        }

        // The only inherited capabilities are its control socket (stdin/stdout) and stderr.
        // SAFETY: all descriptors above stderr are inherited and unused at this entry point.
        if unsafe { libc::syscall(libc::SYS_close_range, 3u32, u32::MAX, 0u32) } != 0 {
            return Err(io::Error::last_os_error());
        }

        for (resource, max) in [(libc::RLIMIT_CORE, 0), (libc::RLIMIT_AS, address_space)] {
            // SAFETY: both resource constants are valid and the limit is a live, initialized value.
            if unsafe {
                libc::setrlimit(
                    resource,
                    &libc::rlimit {
                        rlim_cur: max,
                        rlim_max: max,
                    },
                )
            } != 0
            {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(())
    }

    pub fn filesystem(network: bool, ca_file: Option<&str>) -> io::Result<Option<String>> {
        let rules = Ruleset::default()
            .handle_access(AccessFs::from_all(ABI::V9))
            .map_err(io::Error::other)?
            .create()
            .map_err(io::Error::other)?;
        let rules = if network {
            // The URL profile opens only resolver configuration and system trust roots. No home
            // directory, media paths, devices, procfs, or writable files are granted.
            let files = [
                "/etc/resolv.conf",
                "/etc/nsswitch.conf",
                "/etc/hosts",
                "/etc/host.conf",
                "/etc/gai.conf",
                "/etc/ssl/cert.pem",
                "/etc/ssl/certs/ca-certificates.crt",
                "/etc/pki/tls/certs/ca-bundle.crt",
            ];
            let roots = [
                "/etc/ssl/certs",
                "/etc/pki/ca-trust/extracted",
                "/etc/ca-certificates/extracted",
            ];
            let mut rules = rules;
            for path in files.into_iter().chain(ca_file) {
                if let Ok(fd) = PathFd::new(path) {
                    rules = rules
                        .add_rule(PathBeneath::new(fd, AccessFs::ReadFile))
                        .map_err(io::Error::other)?;
                }
            }
            for path in roots {
                if let Ok(fd) = PathFd::new(path) {
                    rules = rules
                        .add_rule(PathBeneath::new(fd, AccessFs::ReadFile | AccessFs::ReadDir))
                        .map_err(io::Error::other)?;
                }
            }
            rules
        } else {
            rules
        };
        let status = rules.restrict_self().map_err(io::Error::other)?;
        if matches!(status.ruleset, RulesetStatus::NotEnforced) && network {
            return Err(io::Error::other(
                "the network decoder requires Landlock filesystem protection",
            ));
        }
        Ok(
            matches!(status.ruleset, RulesetStatus::NotEnforced).then(|| {
                "Landlock unavailable; the decoder is using seccomp filesystem restrictions".into()
            }),
        )
    }

    pub fn filter(network: bool) -> io::Result<()> {
        use SeccompCmpOp::{Eq, MaskedEq};
        use libc::*;

        let mut rules = BTreeMap::new();
        let allow = [
            SYS_read,
            SYS_write,
            SYS_writev,
            SYS_close,
            SYS_lseek,
            SYS_munmap,
            SYS_mremap,
            SYS_madvise,
            SYS_brk,
            SYS_futex,
            SYS_sched_getaffinity,
            SYS_sched_yield,
            SYS_clock_gettime,
            SYS_clock_nanosleep,
            SYS_nanosleep,
            SYS_getpid,
            SYS_gettid,
            SYS_getrandom,
            SYS_rt_sigaction,
            SYS_rt_sigprocmask,
            SYS_rt_sigreturn,
            SYS_sigaltstack,
            SYS_set_robust_list,
            SYS_rseq,
            SYS_exit,
            SYS_exit_group,
        ];
        for nr in allow {
            rules.insert(nr, vec![]);
        }
        let arg =
            |index, op, value| SeccompCondition::new(index, SeccompCmpArgLen::Qword, op, value);
        let single =
            |index, op, value| -> std::result::Result<SeccompRule, seccompiler::BackendError> {
                SeccompRule::new(vec![arg(index, op, value)?])
            };
        let mut add = |nr, index, op, value| -> io::Result<()> {
            rules
                .entry(nr)
                .or_default()
                .push(single(index, op, value).map_err(io::Error::other)?);
            Ok(())
        };

        add(SYS_mmap, 2, MaskedEq(PROT_EXEC as u64), 0)?;
        add(SYS_mprotect, 2, MaskedEq(PROT_EXEC as u64), 0)?;
        add(SYS_membarrier, 0, Eq, libc::MEMBARRIER_CMD_QUERY as u64)?;
        add(SYS_sendmsg, 0, Eq, STDOUT_FILENO as u64)?;
        add(
            SYS_memfd_create,
            1,
            Eq,
            u64::from(MFD_CLOEXEC | MFD_ALLOW_SEALING),
        )?;
        add(SYS_fcntl, 1, Eq, F_ADD_SEALS as u64)?;
        add(SYS_fcntl, 1, Eq, F_GETFD as u64)?;
        add(SYS_prlimit64, 2, Eq, 0)?;
        add(SYS_prctl, 0, Eq, PR_SET_NAME as u64)?;

        // glibc pthreads first try clone3. Returning ENOSYS makes libc use clone with
        // inspectable flags. Only threads sharing this process's sandbox may be created.
        let pthread = (CLONE_VM
            | CLONE_FS
            | CLONE_FILES
            | CLONE_SIGHAND
            | CLONE_THREAD
            | CLONE_SYSVSEM
            | CLONE_SETTLS
            | CLONE_PARENT_SETTID
            | CLONE_CHILD_CLEARTID) as u64;
        add(SYS_clone, 0, Eq, pthread)?;

        if network {
            for family in [AF_INET, AF_INET6] {
                for kind in [SOCK_STREAM, SOCK_DGRAM] {
                    let conditions = [
                        arg(0, Eq, family as u64),
                        arg(
                            1,
                            MaskedEq(!(SOCK_CLOEXEC | SOCK_NONBLOCK) as u32 as u64),
                            kind as u64,
                        ),
                    ]
                    .into_iter()
                    .collect::<std::result::Result<Vec<_>, _>>()
                    .map_err(io::Error::other)?;
                    rules
                        .entry(SYS_socket)
                        .or_default()
                        .push(SeccompRule::new(conditions).map_err(io::Error::other)?);
                }
            }
            for nr in [
                SYS_connect,
                SYS_bind,
                SYS_getpeername,
                SYS_getsockname,
                SYS_getsockopt,
                SYS_setsockopt,
                SYS_recvfrom,
                SYS_sendto,
                SYS_recvmsg,
                SYS_sendmmsg,
                SYS_shutdown,
                // TLS configuration uses real/effective IDs for safe environment access.
                SYS_getuid,
                SYS_geteuid,
                SYS_getgid,
                SYS_getegid,
                // NSS hostname modules (myhostname, resolve) call uname while resolving `localhost`.
                SYS_uname,
                SYS_ppoll,
                SYS_fstat,
                SYS_newfstatat,
                SYS_statx,
                SYS_getdents64,
            ] {
                rules.insert(nr, vec![]);
            }
            #[cfg(target_arch = "x86_64")]
            for nr in [SYS_poll, SYS_stat, SYS_access] {
                rules.insert(nr, vec![]);
            }
            let flags =
                (O_ACCMODE | O_CREAT | O_TRUNC | O_APPEND | (O_TMPFILE & !O_DIRECTORY)) as u64;
            add_rule(&mut rules, SYS_openat, single(2, MaskedEq(flags), 0))?;
            add_rule(&mut rules, SYS_fcntl, single(1, Eq, F_GETFL as u64))?;
            add_rule(&mut rules, SYS_fcntl, single(1, Eq, F_SETFL as u64))?;
            add_rule(&mut rules, SYS_fcntl, single(1, Eq, F_SETFD as u64))?;
        }

        let arch = std::env::consts::ARCH
            .try_into()
            .map_err(io::Error::other)?;
        let install = |rules, matched, missed| -> io::Result<()> {
            let filter =
                SeccompFilter::new(rules, missed, matched, arch).map_err(io::Error::other)?;
            let program: BpfProgram = filter.try_into().map_err(io::Error::other)?;
            seccompiler::apply_filter(&program).map_err(io::Error::other)
        };

        // The allowlist admits these fallback probes; an additional filter supplies their errno.
        rules.insert(SYS_clone3, vec![]);
        rules.insert(SYS_sched_setaffinity, vec![]);
        let mut unsupported =
            BTreeMap::from([(SYS_clone3, vec![]), (SYS_sched_setaffinity, vec![])]);
        if network {
            // glibc tries nscd's Unix socket and a route-information netlink socket before DNS.
            // Deny those as unsupported so DNS can fall back to Internet sockets.
            let prohibited = SeccompRule::new(vec![
                arg(0, SeccompCmpOp::Ne, AF_INET as u64).map_err(io::Error::other)?,
                arg(0, SeccompCmpOp::Ne, AF_INET6 as u64).map_err(io::Error::other)?,
            ])
            .map_err(io::Error::other)?;
            let mut socket_rules = rules.remove(&SYS_socket).unwrap_or_default();
            socket_rules.push(prohibited.clone());
            rules.insert(SYS_socket, socket_rules);
            unsupported.insert(SYS_socket, vec![prohibited]);
        }
        // FFmpeg probes stderr for terminal color support when logging. The decoder
        // has no terminal, and no ioctl is forwarded to any device.
        let stderr_probe = single(0, Eq, STDERR_FILENO as u64).map_err(io::Error::other)?;
        rules.insert(SYS_ioctl, vec![stderr_probe.clone()]);
        unsupported.insert(SYS_ioctl, vec![stderr_probe]);
        if !network {
            // glibc's online-CPU probe uses openat(O_RDONLY | O_CLOEXEC) and falls back to
            // sched_getaffinity when the kernel refuses it. These opens always fail.
            let cpu_probe = single(2, Eq, O_CLOEXEC as u64).map_err(io::Error::other)?;
            rules.insert(SYS_openat, vec![cpu_probe.clone()]);
            unsupported.insert(SYS_openat, vec![cpu_probe]);
            // The dynamic loader probes library search paths (RPATH/RUNPATH, LD_LIBRARY_PATH)
            // with access(2) when a late dlopen happens. Refuse the probe instead of killing
            // the worker; the lookup then fails cleanly because openat is denied anyway.
            #[cfg(target_arch = "x86_64")]
            let probes = [SYS_access, SYS_faccessat, SYS_faccessat2];
            #[cfg(not(target_arch = "x86_64"))]
            let probes = [SYS_faccessat, SYS_faccessat2];
            for nr in probes {
                rules.insert(nr, vec![]);
                unsupported.insert(nr, vec![]);
            }
        }
        install(
            unsupported,
            SeccompAction::Errno(ENOSYS as u32),
            SeccompAction::Allow,
        )?;
        install(rules, SeccompAction::Allow, SeccompAction::KillProcess)
    }

    fn add_rule(
        rules: &mut BTreeMap<i64, Vec<SeccompRule>>,
        nr: i64,
        rule: std::result::Result<SeccompRule, seccompiler::BackendError>,
    ) -> io::Result<()> {
        rules
            .entry(nr)
            .or_default()
            .push(rule.map_err(io::Error::other)?);
        Ok(())
    }

    #[cfg(debug_assertions)]
    pub fn probe(probe: &std::ffi::OsStr) -> io::Result<()> {
        let probe = probe.to_str().ok_or_else(super::super::wire::invalid)?;
        if probe == "camera-memory" {
            // The camera worker's cap must refuse a larger allocation than it allows.
            super::prepare_camera(std::os::unix::process::parent_id())?;
            let mut hog = Vec::<u8>::new();
            return match hog.try_reserve_exact(CAMERA_ADDRESS_SPACE as usize) {
                Err(_) => Ok(()),
                Ok(()) => Err(io::Error::other("address-space cap not enforced")),
            };
        }
        super::restrict(probe == "landlock", None)?;
        if probe == "landlock" {
            return match std::fs::File::open("/etc/passwd") {
                Err(error) if error.kind() == io::ErrorKind::PermissionDenied => Ok(()),
                _ => Err(io::Error::other("Landlock allowed an unrelated file")),
            };
        }
        // SAFETY: each syscall gets valid arguments and holds no borrowed memory. The tests
        // require the kernel to terminate the worker before either call returns.
        unsafe {
            match probe {
                "socket" => libc::socket(libc::AF_INET, libc::SOCK_STREAM, 0),
                "open" => libc::openat(libc::AT_FDCWD, c"/etc/passwd".as_ptr(), libc::O_RDONLY),
                _ => return Err(super::super::wire::invalid()),
            };
        }
        Err(io::Error::other("seccomp did not terminate the decoder"))
    }
}

#[cfg(target_os = "linux")]
pub(super) fn prepare(parent: u32) -> std::io::Result<()> {
    linux::prepare(parent, linux::DECODER_ADDRESS_SPACE)
}

/// Same lockdown for the real-time camera worker, with its smaller memory cap.
#[cfg(target_os = "linux")]
pub(super) fn prepare_camera(parent: u32) -> std::io::Result<()> {
    linux::prepare(parent, linux::CAMERA_ADDRESS_SPACE)
}

#[cfg(not(target_os = "linux"))]
pub(super) fn prepare(_parent: u32) -> std::io::Result<()> {
    Ok(())
}

#[cfg(not(target_os = "linux"))]
pub(super) fn prepare_camera(_parent: u32) -> std::io::Result<()> {
    Ok(())
}

/// Resolve a PEM bundle before lockdown so GnuTLS can verify certificates without loading
/// a system PKCS#11 module after executable mappings have been disabled.
#[cfg(target_os = "linux")]
pub(super) fn ca_file() -> Option<String> {
    let configured = std::env::var("SSL_CERT_FILE").ok();
    let defaults = [
        "/etc/ssl/certs/ca-certificates.crt",
        "/etc/ssl/cert.pem",
        "/etc/pki/tls/certs/ca-bundle.crt",
        "/etc/ca-certificates/extracted/tls-ca-bundle.pem",
    ];
    configured
        .into_iter()
        .chain(defaults.map(str::to_owned))
        .find(|path| std::path::Path::new(path).is_file())
}

#[cfg(not(target_os = "linux"))]
pub(super) fn ca_file() -> Option<String> {
    None
}

#[cfg(target_os = "linux")]
pub(super) fn restrict(network: bool, ca_file: Option<&str>) -> std::io::Result<Option<String>> {
    let warning = linux::filesystem(network, ca_file)?;
    linux::filter(network)?;
    Ok(warning)
}

#[cfg(all(target_os = "linux", debug_assertions))]
pub(super) use linux::probe;

#[cfg(target_os = "macos")]
pub(super) fn restrict(network: bool, _ca_file: Option<&str>) -> std::io::Result<Option<String>> {
    use std::ffi::{CStr, CString, c_char, c_int, c_uint};
    // SAFETY: these declarations match libsandbox's sandbox_init and sandbox_free_error ABI.
    #[link(name = "sandbox")]
    unsafe extern "C" {
        fn sandbox_init(profile: *const c_char, flags: c_uint, error: *mut *mut c_char) -> c_int;
        fn sandbox_free_error(error: *mut c_char);
    }
    let mut profile = String::from(
        "(version 1)(allow default)(deny file-write*)(deny process-fork)(deny process-exec)",
    );
    if !network {
        profile.push_str("(deny network*)");
    }
    let profile = CString::new(profile)?;
    let mut error = std::ptr::null_mut();
    // SAFETY: profile is NUL terminated; error is an initialized, writable out-pointer.
    if unsafe { sandbox_init(profile.as_ptr(), 0, &mut error) } == 0 {
        return Ok(None);
    }
    let detail = if error.is_null() {
        "unknown error".into()
    } else {
        // SAFETY: sandbox_init supplied this NUL-terminated error and the matching free routine.
        unsafe {
            let detail = CStr::from_ptr(error).to_string_lossy().into_owned();
            sandbox_free_error(error);
            detail
        }
    };
    Ok(Some(format!(
        "macOS sandbox unavailable; running an unsandboxed decoder child ({detail})"
    )))
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(super) fn restrict(_network: bool, _ca_file: Option<&str>) -> std::io::Result<Option<String>> {
    Ok(None)
}
