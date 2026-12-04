// SPDX-License-Identifier: GPL-3.0-or-later

//! Privileged helper daemon core (`docs/tun.md`, macOS and Linux production path).
//!
//! Runs as root under launchd (macOS) or systemd (Linux) with a narrow
//! privileged surface: start the pinned sing-box with an allowlisted config
//! path, stop it (TERM→KILL with bounded grace), apply validated `SetDns`
//! updates, and truncate the fixed core log in place. It never accepts a binary
//! path, interface name, or shell string from the client. Peer/token/path rules:
//! `docs/tun.md` ("macOS elevation", "Linux elevation").
//!
//! The server logic is host-free (inject the peer uid and a fake core binary),
//! so the same code tests on every CI host.

#[cfg(unix)]
mod imp {
    use std::ffi::CString;
    use std::fs::OpenOptions;
    use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    use std::os::unix::io::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::net::UnixStream;
    use std::path::{Component, Path, PathBuf};
    use std::process::{Command, Stdio};
    use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex, TryLockError};
    use std::time::{Duration, Instant};

    use ice_tun_helper_proto::{
        validate_set_dns, HelperCommand, HelperRequest, HelperResponse, CORE_SESSION_FILE,
        MAX_FRAME_BYTES, PROTOCOL_VERSION,
    };
    use ice_types::{ErrorCode, TunError};

    /// How long to wait for the elevated core to stay alive during startup
    /// (config/bind errors surface as an early exit) before accepting it.
    const STARTUP_LIVENESS_WAIT: Duration = Duration::from_millis(150);
    const LIVENESS_POLL: Duration = Duration::from_millis(50);
    /// Bounded wait for the core to die after SIGTERM, then SIGKILL.
    const TERM_GRACE: Duration = Duration::from_secs(5);
    const KILL_GRACE: Duration = Duration::from_secs(2);
    /// Bounded time a peer may take to deliver its single request frame. A
    /// stalled or half-written frame must not hold a daemon thread for long
    /// (the daemon serves each connection on its own thread with a bounded
    /// concurrent-connection cap).
    const READ_TIMEOUT: Duration = Duration::from_secs(2);

    /// Cap the core log at 20 MiB by dropping the oldest 5 MiB (CORE-7).
    fn rotated_log_path(path: &std::path::Path, n: u32) -> std::path::PathBuf {
        let mut name = path.file_name().unwrap_or_default().to_os_string();
        name.push(format!(".{n}"));
        match path.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => parent.join(name),
            _ => std::path::PathBuf::from(name),
        }
    }

    fn cap_core_log(path: &std::path::Path) {
        cap_core_log_at(path, 20 * 1024 * 1024, 3);
    }

    fn cap_core_log_at(path: &std::path::Path, max_bytes: u64, keep: u32) {
        let oversized = std::fs::metadata(path)
            .map(|m| m.len() > max_bytes)
            .unwrap_or(false);
        if oversized {
            let _ = retain_log_tail(path, max_bytes);
        }
        for i in 1..=keep {
            let _ = std::fs::remove_file(rotated_log_path(path, i));
        }
    }

    /// Keep in sync with `ice_core::trim_log_file`.
    fn retain_log_tail(path: &std::path::Path, max_bytes: u64) -> std::io::Result<()> {
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(path)?;
        let len = file.metadata()?.len();
        let start = if len <= 1 {
            0
        } else {
            let drop = (max_bytes / 4).max(1);
            let over = len.saturating_sub(max_bytes);
            drop.max(over).min(len - 1)
        };
        let kept = if start == 0 || len <= 1 {
            file.seek(SeekFrom::Start(0))?;
            let mut all = Vec::new();
            file.read_to_end(&mut all)?;
            all
        } else {
            let at_line_start = {
                file.seek(SeekFrom::Start(start - 1))?;
                let mut prev = [0u8; 1];
                file.read_exact(&mut prev)?;
                prev[0] == b'\n'
            };
            file.seek(SeekFrom::Start(start))?;
            let mut tail = Vec::new();
            file.read_to_end(&mut tail)?;
            if !at_line_start {
                if let Some(i) = tail.iter().position(|&b| b == b'\n') {
                    if i + 1 < tail.len() {
                        tail.drain(..=i);
                    }
                }
            }
            tail
        };
        file.set_len(0)?;
        file.seek(SeekFrom::Start(0))?;
        file.write_all(&kept)?;
        file.flush()?;
        Ok(())
    }

    /// Empty the core log in place so a running sing-box keeps writing to the
    /// same inode, and drop rotated siblings. The path is the daemon's own
    /// `core_log` (never client-supplied).
    fn truncate_core_log_file(path: &std::path::Path) -> Result<(), TunError> {
        const KEEP: u32 = 3;
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent).map_err(|e| {
                    TunError::new(
                        ErrorCode::TunApplyFailed,
                        format!("create log dir {}: {e}", parent.display()),
                    )
                })?;
            }
        }
        OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(path)
            .map_err(|e| {
                TunError::new(
                    ErrorCode::TunApplyFailed,
                    format!("truncate core log {}: {e}", path.display()),
                )
            })?;
        for i in 1..=KEEP {
            let _ = std::fs::remove_file(rotated_log_path(path, i));
        }
        Ok(())
    }

    /// Give the authorized user ownership of the core log so the unelevated
    /// app can truncate it in place (the directory stays root-owned, so the
    /// user cannot replace the path with a symlink).
    fn chown_core_log_to_allowed_uid(path: &std::path::Path, uid: u32) {
        let Ok(c_path) = CString::new(path.as_os_str().as_bytes()) else {
            return;
        };
        // SAFETY: `c_path` is NUL-terminated by `CString` and outlives the call.
        let rc = unsafe { libc::chown(c_path.as_ptr(), uid, 0) };
        if rc != 0 {
            tracing::warn!(
                path = %path.display(),
                uid,
                error = %std::io::Error::last_os_error(),
                "chown core log to allowed uid failed"
            );
        }
    }

    /// Immutable daemon configuration, set by the installer.
    #[derive(Debug, Clone)]
    pub struct ServerConfig {
        /// Per-installation token (constant-time compared).
        pub token: String,
        /// App data dir; `Start` config paths must canonicalize inside it.
        pub data_dir: PathBuf,
        /// The bundled sing-box binary (fixed at install; never client-supplied).
        pub core_bin: PathBuf,
        /// Where the core's stdout/stderr go (append).
        pub core_log: PathBuf,
        /// Peer uid authorized to talk to the helper. `None` = accept any peer
        /// (dev/test only; the installer always sets it).
        pub allowed_uid: Option<u32>,
        /// Root-owned directory for the sanitised config the core actually loads.
        pub protected_run_dir: PathBuf,
        /// Bundled resources dir; `route.rule_set[].path` must canonicalise here.
        pub resources_dir: PathBuf,
    }

    /// Peer-identity probe. Production uses the real socket credential;
    /// tests inject a fixed uid so the dispatch logic stays host-free.
    pub trait PeerAuth: Sync {
        fn peer_uid(&self, stream: &UnixStream) -> Result<u32, TunError>;
    }

    /// Reads the peer uid from the socket (`getpeereid` on macOS; `SO_PEERCRED`
    /// on Linux). Used by `main`; tests inject a fixed uid.
    pub struct SocketPeerAuth;

    #[cfg(target_os = "macos")]
    impl PeerAuth for SocketPeerAuth {
        fn peer_uid(&self, stream: &UnixStream) -> Result<u32, TunError> {
            use std::os::unix::io::AsRawFd;
            let mut uid: libc::uid_t = 0;
            let mut gid: libc::gid_t = 0;
            // SAFETY: `getpeereid` fills the two out-parameters on a connected socket.
            let rc = unsafe { libc::getpeereid(stream.as_raw_fd(), &mut uid, &mut gid) };
            if rc != 0 {
                return Err(TunError::new(
                    ErrorCode::TunPermissionRequired,
                    format!("getpeereid: {}", std::io::Error::last_os_error()),
                ));
            }
            Ok(uid)
        }
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    impl PeerAuth for SocketPeerAuth {
        fn peer_uid(&self, stream: &UnixStream) -> Result<u32, TunError> {
            use std::os::unix::io::AsRawFd;
            // SAFETY: `ucred` is plain integers, so an all-zero value is valid
            // before the kernel fills it.
            let mut cred: libc::ucred = unsafe { std::mem::zeroed() };
            let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
            // SAFETY: `SO_PEERCRED` writes one `ucred` into `cred`, whose length matches `len`.
            let rc = unsafe {
                libc::getsockopt(
                    stream.as_raw_fd(),
                    libc::SOL_SOCKET,
                    libc::SO_PEERCRED,
                    &mut cred as *mut libc::ucred as *mut libc::c_void,
                    &mut len,
                )
            };
            if rc != 0 {
                return Err(TunError::new(
                    ErrorCode::TunPermissionRequired,
                    format!("SO_PEERCRED: {}", std::io::Error::last_os_error()),
                ));
            }
            if len as usize != std::mem::size_of::<libc::ucred>() || cred.uid == u32::MAX {
                return Err(TunError::new(
                    ErrorCode::TunPermissionRequired,
                    "SO_PEERCRED returned an incomplete credential".to_string(),
                ));
            }
            Ok(cred.uid)
        }
    }

    /// Test-only peer auth with a fixed uid.
    #[cfg(any(test, feature = "test-hooks"))]
    pub struct FixedPeerAuth(pub u32);

    #[cfg(any(test, feature = "test-hooks"))]
    impl PeerAuth for FixedPeerAuth {
        fn peer_uid(&self, _stream: &UnixStream) -> Result<u32, TunError> {
            Ok(self.0)
        }
    }

    /// Constant-time token compare (SEC-7).
    ///
    /// Both sides are hashed to a fixed 32-byte SHA-256 digest before
    /// `subtle::ConstantTimeEq`, so a length mismatch cannot take an early
    /// return. The installer token is already 64 hex chars; hashing also
    /// covers tests that use shorter fixtures.
    fn constant_time_eq(a: &str, b: &str) -> bool {
        use sha2::{Digest, Sha256};
        use subtle::ConstantTimeEq;
        let ha = Sha256::digest(a.as_bytes());
        let hb = Sha256::digest(b.as_bytes());
        ha.ct_eq(&hb).into()
    }

    fn check_peer_uid(config: &ServerConfig, peer_uid: u32) -> Result<(), TunError> {
        if let Some(allowed) = config.allowed_uid {
            if peer_uid != allowed {
                return Err(TunError::new(
                    ErrorCode::TunPermissionRequired,
                    format!("peer uid {peer_uid} is not the authorized user {allowed}"),
                ));
            }
        }
        Ok(())
    }

    /// Peer uid (when configured) plus the request token.
    fn authenticate(
        config: &ServerConfig,
        peer_uid: u32,
        request: &HelperRequest,
    ) -> Result<(), TunError> {
        check_peer_uid(config, peer_uid)?;
        if request.v != PROTOCOL_VERSION {
            return Err(TunError::new(
                ErrorCode::TunApplyFailed,
                format!(
                    "protocol version mismatch: client {}, daemon {PROTOCOL_VERSION}",
                    request.v
                ),
            ));
        }
        if !constant_time_eq(&config.token, &request.token) {
            return Err(TunError::new(
                ErrorCode::TunPermissionRequired,
                "invalid helper token",
            ));
        }
        Ok(())
    }

    fn read_helper_request(stream: &UnixStream) -> Result<HelperRequest, TunError> {
        stream.set_read_timeout(Some(READ_TIMEOUT)).map_err(|e| {
            TunError::new(ErrorCode::TunApplyFailed, format!("set read timeout: {e}"))
        })?;
        let mut reader =
            BufReader::new(stream.try_clone().map_err(|e| {
                TunError::new(ErrorCode::TunApplyFailed, format!("clone stream: {e}"))
            })?);
        let mut line = String::new();
        // Allow up to MAX_FRAME_BYTES of JSON payload plus `\r\n`.
        let read = reader
            .by_ref()
            .take((MAX_FRAME_BYTES + 3) as u64)
            .read_line(&mut line)
            .map_err(|e| TunError::new(ErrorCode::TunApplyFailed, format!("read request: {e}")))?;
        if read == 0 {
            return Err(TunError::new(ErrorCode::TunApplyFailed, "empty request"));
        }
        let payload = line.trim_end_matches(['\r', '\n']);
        if payload.len() > MAX_FRAME_BYTES {
            return Err(TunError::new(
                ErrorCode::TunApplyFailed,
                format!("request frame exceeds {MAX_FRAME_BYTES} bytes"),
            ));
        }
        serde_json::from_str(payload)
            .map_err(|e| TunError::new(ErrorCode::TunApplyFailed, format!("decode request: {e}")))
    }

    fn write_helper_response(
        stream: &UnixStream,
        response: HelperResponse,
    ) -> Result<(), TunError> {
        let mut frame = serde_json::to_vec(&response).map_err(|e| {
            TunError::new(ErrorCode::TunApplyFailed, format!("encode response: {e}"))
        })?;
        if frame.len() > ice_tun_helper_proto::MAX_FRAME_BYTES {
            return Err(TunError::new(
                ErrorCode::TunApplyFailed,
                "response frame exceeds limit",
            ));
        }
        frame.push(b'\n');
        let mut writer = stream
            .try_clone()
            .map_err(|e| TunError::new(ErrorCode::TunApplyFailed, format!("clone stream: {e}")))?;
        writer.write_all(&frame).map_err(|e| {
            TunError::new(ErrorCode::TunApplyFailed, format!("write response: {e}"))
        })?;
        writer.flush().ok();
        Ok(())
    }

    /// One request per connection: read a frame, authenticate, dispatch, reply.
    /// The caller already holds the runner (tests). Production uses
    /// [`serve_peer`], which authenticates before taking the mutex.
    pub fn serve_connection(
        stream: UnixStream,
        config: &ServerConfig,
        peer_auth: &dyn PeerAuth,
        runner: &mut dyn CoreRunner,
    ) -> Result<(), TunError> {
        let peer_uid = peer_auth.peer_uid(&stream)?;
        if let Err(err) = check_peer_uid(config, peer_uid) {
            return write_helper_response(&stream, HelperResponse::err(&err));
        }
        let request = read_helper_request(&stream)?;
        let response = if let Err(err) = authenticate(config, peer_uid, &request) {
            HelperResponse::err(&err)
        } else {
            match dispatch(config, &request.command, runner) {
                Ok(response) => response,
                Err(err) => HelperResponse::err(&err),
            }
        };
        write_helper_response(&stream, response)
    }

    /// Production accept-loop entry: check peer uid before reading the frame,
    /// authenticate, then serve lock-free `Status` or acquire the runner mutex.
    pub fn serve_peer<R: CoreRunner>(
        stream: UnixStream,
        config: &ServerConfig,
        peer_auth: &dyn PeerAuth,
        runner: &Mutex<R>,
    ) -> Result<(), TunError> {
        serve_peer_with_live_pid(stream, config, peer_auth, runner, None)
    }

    pub fn serve_peer_with_live_pid<R: CoreRunner>(
        stream: UnixStream,
        config: &ServerConfig,
        peer_auth: &dyn PeerAuth,
        runner: &Mutex<R>,
        live_pid: Option<&AtomicU32>,
    ) -> Result<(), TunError> {
        let peer_uid = peer_auth.peer_uid(&stream)?;
        if let Err(err) = check_peer_uid(config, peer_uid) {
            return write_helper_response(&stream, HelperResponse::err(&err));
        }
        let request = read_helper_request(&stream)?;
        let response = if let Err(err) = authenticate(config, peer_uid, &request) {
            HelperResponse::err(&err)
        } else if matches!(request.command, HelperCommand::Status) {
            match runner.try_lock() {
                Ok(mut guard) => HelperResponse::ok(guard.running_pid()),
                Err(TryLockError::WouldBlock) => {
                    let pid = live_pid
                        .map(|slot| slot.load(Ordering::Relaxed))
                        .filter(|&pid| pid != 0);
                    HelperResponse::ok(pid)
                }
                Err(TryLockError::Poisoned(_)) => {
                    return Err(TunError::new(
                        ErrorCode::TunApplyFailed,
                        "runner lock poisoned",
                    ));
                }
            }
        } else {
            let mut runner = runner
                .lock()
                .map_err(|_| TunError::new(ErrorCode::TunApplyFailed, "runner lock poisoned"))?;
            match dispatch(config, &request.command, &mut *runner) {
                Ok(response) => response,
                Err(err) => HelperResponse::err(&err),
            }
        };
        write_helper_response(&stream, response)
    }

    fn dispatch(
        config: &ServerConfig,
        command: &HelperCommand,
        runner: &mut dyn CoreRunner,
    ) -> Result<HelperResponse, TunError> {
        match command {
            HelperCommand::Status => Ok(HelperResponse::ok(runner.running_pid())),
            HelperCommand::Stop { session } => {
                runner.stop(session.as_deref())?;
                let _ = unlink_file_in_dir(&config.data_dir, CORE_SESSION_FILE, config.allowed_uid);
                Ok(HelperResponse::ok(None))
            }
            HelperCommand::Start { config: path } => {
                if runner.running_pid().is_some() {
                    return Err(TunError::new(
                        ErrorCode::TunApplyFailed,
                        "elevated core is already running; stop it before starting a new one",
                    ));
                }
                let session = new_core_session()?;
                let dirfd =
                    open_verified_dir(&config.data_dir, config.allowed_uid).map_err(|e| {
                        TunError::new(
                            ErrorCode::TunPermissionRequired,
                            format!("verify data dir: {e}"),
                        )
                    })?;
                let verified_root = verified_dir_path(&dirfd).map_err(|e| {
                    TunError::new(
                        ErrorCode::TunPermissionRequired,
                        format!("resolve verified data dir: {e}"),
                    )
                })?;
                let raw = read_config_bytes_in_dir(&dirfd, &verified_root, &config.data_dir, path)?;
                let protected = sanitize_user_config(config, &verified_root, &raw)?;
                let pid = runner.start(&config.core_bin, &protected, &config.core_log, &session)?;
                if let Some(uid) = config.allowed_uid {
                    chown_core_log_to_allowed_uid(&config.core_log, uid);
                }
                if let Err(err) = publish_core_session(config, &session) {
                    match runner.stop(Some(&session)) {
                        Ok(()) => {
                            let _ = unlink_file_in_dir(
                                &config.data_dir,
                                CORE_SESSION_FILE,
                                config.allowed_uid,
                            );
                        }
                        Err(stop_err) => {
                            tracing::warn!(
                                error = %stop_err,
                                "failed to stop the core after the session file could not be published"
                            );
                        }
                    }
                    return Err(err);
                }
                Ok(HelperResponse::started(pid, session))
            }
            HelperCommand::SetDns { service, servers } => {
                validate_set_dns(service, servers)?;
                #[cfg(target_os = "linux")]
                ice_tun_helper_proto::validate_linux_dns_service(service)?;
                runner.set_dns(service, servers)?;
                Ok(HelperResponse::ok(None))
            }
            HelperCommand::TruncateCoreLog => {
                truncate_core_log_file(&config.core_log)?;
                if let Some(uid) = config.allowed_uid {
                    chown_core_log_to_allowed_uid(&config.core_log, uid);
                }
                Ok(HelperResponse::ok(None))
            }
        }
    }

    fn new_core_session() -> Result<String, TunError> {
        let mut bytes = [0u8; 16];
        let mut file = std::fs::File::open("/dev/urandom").map_err(|err| {
            TunError::new(
                ErrorCode::TunApplyFailed,
                format!("read /dev/urandom for a core session: {err}"),
            )
        })?;
        std::io::Read::read_exact(&mut file, &mut bytes).map_err(|err| {
            TunError::new(
                ErrorCode::TunApplyFailed,
                format!("read /dev/urandom for a core session: {err}"),
            )
        })?;
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let mut session = String::with_capacity(32);
        for byte in bytes {
            session.push(HEX[(byte >> 4) as usize] as char);
            session.push(HEX[(byte & 0x0f) as usize] as char);
        }
        Ok(session)
    }

    fn fstat_fd(fd: libc::c_int) -> Result<libc::stat, std::io::Error> {
        // SAFETY: `stat` is a plain C struct initialized by `fstat`.
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        // SAFETY: `fd` is an open descriptor and `st` is writable.
        if unsafe { libc::fstat(fd, &mut st) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(st)
    }

    /// Walk `dir` component by component with `O_DIRECTORY | O_NOFOLLOW` so a
    /// non-root user cannot swap `data_dir` (or a parent) to a root-owned
    /// directory. Root-managed system symlinks in root-owned non-writable
    /// directories (such as macOS `/var -> private/var`) remain permitted.
    pub fn open_verified_dir(dir: &Path, expected_owner: Option<u32>) -> Result<OwnedFd, String> {
        if !dir.is_absolute() {
            return Err(format!("directory must be absolute: {}", dir.display()));
        }
        let root_c = CString::new("/").expect("static");
        // SAFETY: `root_c` is NUL-terminated.
        let root_fd = unsafe {
            libc::open(
                root_c.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
            )
        };
        if root_fd < 0 {
            return Err(format!("open /: {}", std::io::Error::last_os_error()));
        }
        // SAFETY: `root_fd` was returned by `open` and validated non-negative.
        let mut cur = unsafe { OwnedFd::from_raw_fd(root_fd) };

        for comp in dir.components() {
            match comp {
                Component::RootDir | Component::CurDir => continue,
                Component::ParentDir => {
                    return Err(format!("parent traversal disallowed: {}", dir.display()));
                }
                Component::Prefix(_) => {
                    return Err(format!("unsupported path prefix: {}", dir.display()));
                }
                Component::Normal(seg) => {
                    let c_seg = CString::new(seg.as_bytes())
                        .map_err(|_| format!("NUL byte in path: {}", dir.display()))?;
                    // SAFETY: `cur` is open and `c_seg` is NUL-terminated.
                    let mut next = unsafe {
                        libc::openat(
                            cur.as_raw_fd(),
                            c_seg.as_ptr(),
                            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                        )
                    };
                    if next < 0 {
                        let err = std::io::Error::last_os_error();
                        // macOS returns ENOTDIR (Linux returns ELOOP) for O_DIRECTORY | O_NOFOLLOW on a symlink.
                        if matches!(err.raw_os_error(), Some(libc::ELOOP | libc::ENOTDIR)) {
                            let parent_st = fstat_fd(cur.as_raw_fd())
                                .map_err(|e| format!("fstat parent: {e}"))?;
                            // SAFETY: `link_st` is initialized by `fstatat`.
                            let mut link_st: libc::stat = unsafe { std::mem::zeroed() };
                            // SAFETY: `cur` is open, `c_seg` is NUL-terminated, `link_st` is writable.
                            let rc = unsafe {
                                libc::fstatat(
                                    cur.as_raw_fd(),
                                    c_seg.as_ptr(),
                                    &mut link_st,
                                    libc::AT_SYMLINK_NOFOLLOW,
                                )
                            };
                            let is_symlink =
                                rc == 0 && (link_st.st_mode & libc::S_IFMT) == libc::S_IFLNK;
                            let trusted_sys_link = is_symlink
                                && parent_st.st_uid == 0
                                && (parent_st.st_mode & 0o022 == 0)
                                && link_st.st_uid == 0;
                            if !trusted_sys_link {
                                return Err(format!(
                                    "refusing to follow symlink component in {}",
                                    dir.display()
                                ));
                            }
                            // SAFETY: `cur` is open and `c_seg` is NUL-terminated.
                            next = unsafe {
                                libc::openat(
                                    cur.as_raw_fd(),
                                    c_seg.as_ptr(),
                                    libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
                                )
                            };
                            if next < 0 {
                                return Err(format!(
                                    "open {}: {}",
                                    dir.display(),
                                    std::io::Error::last_os_error()
                                ));
                            }
                        } else {
                            return Err(format!("open {}: {err}", dir.display()));
                        }
                    }
                    // SAFETY: `next` was validated non-negative above.
                    cur = unsafe { OwnedFd::from_raw_fd(next) };
                }
            }
        }

        let final_st =
            fstat_fd(cur.as_raw_fd()).map_err(|e| format!("fstat {}: {e}", dir.display()))?;
        if (final_st.st_mode & libc::S_IFMT) != libc::S_IFDIR {
            return Err(format!("not a directory: {}", dir.display()));
        }
        // SAFETY: `geteuid` has no arguments and no failure mode.
        let euid = unsafe { libc::geteuid() };
        if euid == 0 {
            if let Some(uid) = expected_owner {
                if final_st.st_uid != uid {
                    return Err(format!(
                        "directory {} is owned by uid {}, expected {}",
                        dir.display(),
                        final_st.st_uid,
                        uid
                    ));
                }
            }
        }
        Ok(cur)
    }

    /// Resolve the canonical filesystem path of an already-opened verified
    /// directory descriptor without re-walking `dir` by name.
    pub fn verified_dir_path(fd: &OwnedFd) -> Result<PathBuf, String> {
        #[cfg(target_os = "macos")]
        {
            use std::ffi::CStr;
            let mut buf = [0u8; libc::PATH_MAX as usize];
            // SAFETY: `fd` is open and `buf` has size `PATH_MAX` as required by `F_GETPATH`.
            let rc = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GETPATH, buf.as_mut_ptr()) };
            if rc != 0 {
                return Err(std::io::Error::last_os_error().to_string());
            }
            let cstr = CStr::from_bytes_until_nul(&buf).map_err(|e| e.to_string())?;
            Ok(PathBuf::from(std::ffi::OsStr::from_bytes(cstr.to_bytes())))
        }
        #[cfg(target_os = "linux")]
        {
            std::fs::read_link(format!("/proc/self/fd/{}", fd.as_raw_fd()))
                .map_err(|e| e.to_string())
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        {
            let _ = fd;
            Err("resolving verified directory fd path is unsupported on this unix".into())
        }
    }

    fn read_config_bytes_in_dir(
        dirfd: &OwnedFd,
        verified_root: &Path,
        config_dir: &Path,
        requested: &str,
    ) -> Result<Vec<u8>, TunError> {
        let req_path = Path::new(requested);
        if !req_path.is_absolute() {
            return Err(TunError::new(
                ErrorCode::TunPermissionRequired,
                format!("config path must be absolute, got {requested}"),
            ));
        }
        let rel = req_path
            .strip_prefix(verified_root)
            .or_else(|_| req_path.strip_prefix(config_dir))
            .map_err(|_| {
                TunError::new(
                    ErrorCode::TunPermissionRequired,
                    format!("config path must be inside the app data dir: {requested}"),
                )
            })?;
        let mut segments = Vec::new();
        for comp in rel.components() {
            match comp {
                Component::Normal(seg) => segments.push(seg),
                Component::CurDir => {}
                Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                    return Err(TunError::new(
                        ErrorCode::TunPermissionRequired,
                        format!("config path must be inside the app data dir: {requested}"),
                    ));
                }
            }
        }
        let Some((leaf, parents)) = segments.split_last() else {
            return Err(TunError::new(
                ErrorCode::TunPermissionRequired,
                format!("config path must be inside the app data dir: {requested}"),
            ));
        };
        let mut cur_owned: Option<OwnedFd> = None;
        let mut cur_fd = dirfd.as_raw_fd();
        for seg in parents {
            let c_seg = CString::new(seg.as_bytes()).map_err(|_| {
                TunError::new(
                    ErrorCode::TunPermissionRequired,
                    format!("NUL byte in config path: {requested}"),
                )
            })?;
            // SAFETY: `cur_fd` is open and `c_seg` is NUL-terminated.
            let next = unsafe {
                libc::openat(
                    cur_fd,
                    c_seg.as_ptr(),
                    libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                )
            };
            if next < 0 {
                let err = std::io::Error::last_os_error();
                let code = if matches!(err.raw_os_error(), Some(libc::ELOOP | libc::ENOTDIR)) {
                    ErrorCode::TunPermissionRequired
                } else {
                    ErrorCode::TunApplyFailed
                };
                return Err(TunError::new(
                    code,
                    format!("open config {requested}: {err}"),
                ));
            }
            // SAFETY: `next` was validated non-negative above.
            let owned = unsafe { OwnedFd::from_raw_fd(next) };
            cur_fd = owned.as_raw_fd();
            cur_owned = Some(owned);
        }
        let c_leaf = CString::new(leaf.as_bytes()).map_err(|_| {
            TunError::new(
                ErrorCode::TunPermissionRequired,
                format!("NUL byte in config path: {requested}"),
            )
        })?;
        // SAFETY: `cur_fd` is open (either `dirfd` or `cur_owned`) and `c_leaf` is NUL-terminated.
        let fd = unsafe {
            libc::openat(
                cur_fd,
                c_leaf.as_ptr(),
                libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
            )
        };
        drop(cur_owned);
        if fd < 0 {
            let err = std::io::Error::last_os_error();
            let code = if err.raw_os_error() == Some(libc::ELOOP) {
                ErrorCode::TunPermissionRequired
            } else {
                ErrorCode::TunApplyFailed
            };
            return Err(TunError::new(
                code,
                format!("open config {requested}: {err}"),
            ));
        }
        // SAFETY: `fd` was validated non-negative above.
        let file = unsafe { std::fs::File::from_raw_fd(fd) };
        let st = fstat_fd(file.as_raw_fd()).map_err(|err| {
            TunError::new(
                ErrorCode::TunApplyFailed,
                format!("stat config {requested}: {err}"),
            )
        })?;
        if (st.st_mode & libc::S_IFMT) != libc::S_IFREG {
            return Err(TunError::new(
                ErrorCode::TunApplyFailed,
                format!("config path is not a regular file: {requested}"),
            ));
        }
        let max_bytes = ice_config_guard::MAX_CONFIG_BYTES;
        if st.st_size < 0 || st.st_size as usize > max_bytes {
            return Err(TunError::new(
                ErrorCode::TunConfigRejected,
                format!("config {requested} exceeds {max_bytes} bytes"),
            ));
        }
        let mut raw = Vec::new();
        (&file)
            .take(max_bytes as u64 + 1)
            .read_to_end(&mut raw)
            .map_err(|err| {
                TunError::new(
                    ErrorCode::TunApplyFailed,
                    format!("read config {requested}: {err}"),
                )
            })?;
        if raw.len() > max_bytes {
            return Err(TunError::new(
                ErrorCode::TunConfigRejected,
                format!("config {requested} exceeds {max_bytes} bytes"),
            ));
        }
        Ok(raw)
    }

    fn validate_single_filename(name: &str) -> Result<CString, String> {
        if name.is_empty() || name == "." || name == ".." || name.contains('/') {
            return Err(format!("invalid file name: {name:?}"));
        }
        CString::new(name).map_err(|_| format!("NUL byte in file name: {name:?}"))
    }

    /// Exclusively create/replace `file_name` inside verified `dir` (`0600`),
    /// `fchown`ing the opened fd to `uid`. Immune to parent-dir symlink swaps.
    pub fn write_user_owned_file_in_dir(
        dir: &Path,
        file_name: &str,
        contents: &[u8],
        uid: Option<u32>,
    ) -> Result<(), String> {
        let dirfd = open_verified_dir(dir, uid)?;
        let c_name = validate_single_filename(file_name)?;
        // SAFETY: `dirfd` is open and `c_name` is NUL-terminated.
        unsafe {
            libc::unlinkat(dirfd.as_raw_fd(), c_name.as_ptr(), 0);
        }
        // SAFETY: `dirfd` is open, `c_name` is NUL-terminated, and mode is `c_uint`.
        let fd = unsafe {
            libc::openat(
                dirfd.as_raw_fd(),
                c_name.as_ptr(),
                libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                0o600 as libc::c_uint,
            )
        };
        if fd < 0 {
            return Err(format!(
                "create {}/{file_name}: {}",
                dir.display(),
                std::io::Error::last_os_error()
            ));
        }
        // SAFETY: `fd` was returned by `openat` and validated non-negative.
        let mut file = unsafe { std::fs::File::from_raw_fd(fd) };
        file.write_all(contents)
            .map_err(|e| format!("write {}/{file_name}: {e}", dir.display()))?;
        file.sync_all()
            .map_err(|e| format!("sync {}/{file_name}: {e}", dir.display()))?;
        let raw_fd = file.as_raw_fd();
        // SAFETY: `geteuid` has no arguments and no failure mode.
        let euid = unsafe { libc::geteuid() };
        if let Some(uid) = uid {
            if euid == 0 || euid == uid {
                let gid = if euid == 0 { 0 } else { u32::MAX };
                // SAFETY: `raw_fd` is owned by `file`.
                if unsafe { libc::fchown(raw_fd, uid, gid) } != 0 {
                    return Err(format!(
                        "fchown uid {uid} {}/{file_name}: {}",
                        dir.display(),
                        std::io::Error::last_os_error()
                    ));
                }
            }
        }
        // SAFETY: `raw_fd` is owned by `file`.
        if unsafe { libc::fchmod(raw_fd, 0o600) } != 0 {
            return Err(format!(
                "fchmod 0600 {}/{file_name}: {}",
                dir.display(),
                std::io::Error::last_os_error()
            ));
        }
        Ok(())
    }

    /// Unlink `file_name` inside verified `dir`.
    pub fn unlink_file_in_dir(
        dir: &Path,
        file_name: &str,
        expected_owner: Option<u32>,
    ) -> Result<(), String> {
        let dirfd = open_verified_dir(dir, expected_owner)?;
        let c_name = validate_single_filename(file_name)?;
        // SAFETY: `dirfd` is open and `c_name` is NUL-terminated.
        let rc = unsafe { libc::unlinkat(dirfd.as_raw_fd(), c_name.as_ptr(), 0) };
        if rc != 0 {
            let err = std::io::Error::last_os_error();
            if err.kind() != std::io::ErrorKind::NotFound {
                return Err(format!("unlink {}/{file_name}: {err}", dir.display()));
            }
        }
        Ok(())
    }

    /// Safely read a small regular file inside verified `dir` with
    /// `O_NOFOLLOW | O_NONBLOCK` and a strict byte cap (prevents FIFO hangs,
    /// symlink disclosure, and OOM).
    pub fn read_bounded_file_in_dir(
        dir: &Path,
        file_name: &str,
        expected_owner: Option<u32>,
        max_bytes: usize,
    ) -> Result<Option<Vec<u8>>, String> {
        let dirfd = open_verified_dir(dir, expected_owner)?;
        let c_name = validate_single_filename(file_name)?;
        // SAFETY: `dirfd` is open and `c_name` is NUL-terminated.
        let fd = unsafe {
            libc::openat(
                dirfd.as_raw_fd(),
                c_name.as_ptr(),
                libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::NotFound {
                return Ok(None);
            }
            return Err(format!("open {}/{file_name}: {err}", dir.display()));
        }
        // SAFETY: `fd` was validated non-negative above.
        let file = unsafe { std::fs::File::from_raw_fd(fd) };
        let st = fstat_fd(file.as_raw_fd())
            .map_err(|e| format!("fstat {}/{file_name}: {e}", dir.display()))?;
        if (st.st_mode & libc::S_IFMT) != libc::S_IFREG {
            return Err(format!("not a regular file: {}/{file_name}", dir.display()));
        }
        // SAFETY: `geteuid` has no arguments and no failure mode.
        if unsafe { libc::geteuid() } == 0 {
            if let Some(uid) = expected_owner {
                if st.st_uid != 0 && st.st_uid != uid {
                    return Err(format!(
                        "unexpected owner {} on {}/{file_name}",
                        st.st_uid,
                        dir.display()
                    ));
                }
            }
        }
        if st.st_size < 0 || st.st_size as usize > max_bytes {
            return Err(format!(
                "file {}/{file_name} exceeds {max_bytes} bytes",
                dir.display()
            ));
        }
        let mut buf = Vec::new();
        (&file)
            .take((max_bytes + 1) as u64)
            .read_to_end(&mut buf)
            .map_err(|e| format!("read {}/{file_name}: {e}", dir.display()))?;
        if buf.len() > max_bytes {
            return Err(format!(
                "file {}/{file_name} exceeds {max_bytes} bytes",
                dir.display()
            ));
        }
        Ok(Some(buf))
    }

    /// Publish the session into the app data dir so a later process can stop
    /// this core. Uses `open_verified_dir` + `openat(O_NOFOLLOW)` so neither
    /// `data_dir` nor the leaf file can redirect the privileged write.
    fn publish_core_session(config: &ServerConfig, session: &str) -> Result<(), TunError> {
        write_user_owned_file_in_dir(
            &config.data_dir,
            CORE_SESSION_FILE,
            format!("{session}\n").as_bytes(),
            config.allowed_uid,
        )
        .map_err(|err| {
            TunError::new(
                ErrorCode::TunApplyFailed,
                format!("publish core session: {err}"),
            )
        })
    }

    /// Sanitise the already-read user config and write a copy under the
    /// helper-owned run directory. The elevated core is started from that
    /// copy so a swapped `config.json` cannot pass gadgets through.
    fn sanitize_user_config(
        config: &ServerConfig,
        verified_data_dir: &std::path::Path,
        raw: &[u8],
    ) -> Result<PathBuf, TunError> {
        let mut cfg: serde_json::Value = serde_json::from_slice(raw).map_err(|err| {
            TunError::new(
                ErrorCode::TunConfigRejected,
                format!("config is not JSON: {err}"),
            )
        })?;
        std::fs::create_dir_all(&config.protected_run_dir).map_err(|err| {
            TunError::new(
                ErrorCode::TunApplyFailed,
                format!(
                    "create protected run dir {}: {err}",
                    config.protected_run_dir.display()
                ),
            )
        })?;
        let rule_set_staging = config.protected_run_dir.join("rule-sets");
        let ctx = ice_config_guard::GuardContext {
            data_dir: verified_data_dir.to_path_buf(),
            resources_dir: config.resources_dir.clone(),
            log_output: Some(config.core_log.clone()),
            cache_file_path: Some(config.protected_run_dir.join("cache.db")),
            rule_set_staging_dir: Some(rule_set_staging.clone()),
        };
        ice_config_guard::sanitize_for_elevated_core(&mut cfg, &ctx)
            .map_err(|err| TunError::new(ErrorCode::TunConfigRejected, err.to_string()))?;
        let dest = config.protected_run_dir.join("config.json");
        let bytes = serde_json::to_vec(&cfg).map_err(|err| {
            TunError::new(
                ErrorCode::TunApplyFailed,
                format!("encode sanitised config: {err}"),
            )
        })?;
        std::fs::write(&dest, bytes).map_err(|err| {
            TunError::new(
                ErrorCode::TunApplyFailed,
                format!("write sanitised config {}: {err}", dest.display()),
            )
        })?;
        std::fs::set_permissions(&dest, std::fs::Permissions::from_mode(0o600)).map_err(|err| {
            TunError::new(
                ErrorCode::TunApplyFailed,
                format!("chmod sanitised config {}: {err}", dest.display()),
            )
        })?;
        if rule_set_staging.is_dir() {
            std::fs::set_permissions(&rule_set_staging, std::fs::Permissions::from_mode(0o700))
                .map_err(|err| {
                    TunError::new(
                        ErrorCode::TunApplyFailed,
                        format!(
                            "chmod rule_set staging {}: {err}",
                            rule_set_staging.display()
                        ),
                    )
                })?;
        }
        Ok(dest)
    }

    /// Atomically reserve one connection slot. Returns false when `max`
    /// connections are already in flight, without overflowing the cap.
    pub fn try_acquire_connection_slot(active: &AtomicUsize, max: usize) -> bool {
        loop {
            let n = active.load(Ordering::SeqCst);
            if n >= max {
                return false;
            }
            if active
                .compare_exchange_weak(n, n + 1, Ordering::SeqCst, Ordering::SeqCst)
                .is_ok()
            {
                return true;
            }
        }
    }

    /// Own the listen socket by the authorized uid and mode `0600` so only
    /// that user can connect. Peer-uid + token still authorize the frame.
    pub fn restrict_helper_socket(
        path: &std::path::Path,
        allowed_uid: Option<u32>,
    ) -> Result<(), TunError> {
        if let Some(uid) = allowed_uid {
            let c_path = CString::new(path.as_os_str().as_bytes()).map_err(|_| {
                TunError::new(
                    ErrorCode::TunApplyFailed,
                    "helper socket path is not C-safe",
                )
            })?;
            // SAFETY: `c_path` is NUL-terminated by `CString` and outlives the call.
            let rc = unsafe { libc::chown(c_path.as_ptr(), uid, !0u32) };
            if rc != 0 {
                return Err(TunError::new(
                    ErrorCode::TunApplyFailed,
                    format!(
                        "chown helper socket {}: {}",
                        path.display(),
                        std::io::Error::last_os_error()
                    ),
                ));
            }
        }
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).map_err(|err| {
            TunError::new(
                ErrorCode::TunApplyFailed,
                format!("chmod helper socket {}: {err}", path.display()),
            )
        })
    }

    /// Apply validated DNS configuration as root.
    ///
    /// - macOS: `networksetup -setdnsservers <service> <servers...>` (empty
    ///   list sends `"Empty"` to restore DHCP resolvers).
    /// - Linux: when `service == "resolv.conf"`, atomically updates a regular
    ///   (non-symlink) `/etc/resolv.conf`; otherwise targets the named network
    ///   interface via `resolvectl` (`dns` + `domain ~.` + `default-route true`
    ///   when non-empty, or `revert` when empty).
    #[cfg(target_os = "macos")]
    fn set_system_dns(service: &str, servers: &[String]) -> Result<(), TunError> {
        let mut args = vec!["-setdnsservers", service];
        if servers.is_empty() {
            args.push("Empty");
        } else {
            args.extend(servers.iter().map(String::as_str));
        }
        let status = Command::new("networksetup")
            .args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map_err(|err| {
                TunError::new(
                    ErrorCode::TunApplyFailed,
                    format!("run networksetup {args:?}: {err}"),
                )
            })?;
        if status.success() {
            Ok(())
        } else {
            Err(TunError::new(
                ErrorCode::TunApplyFailed,
                format!("networksetup -setdnsservers {service} failed (exit {status:?})"),
            ))
        }
    }

    /// Header written at the top of a managed static `/etc/resolv.conf`.
    pub use ice_tun_helper_proto::install_paths::MANAGED_RESOLV_CONF_MARKER;

    #[cfg(target_os = "linux")]
    const LINUX_RESOLV_CONF_SERVICE: &str = "resolv.conf";

    fn is_managed_resolv_conf(bytes: &[u8]) -> bool {
        bytes.starts_with(MANAGED_RESOLV_CONF_MARKER.as_bytes())
    }

    fn ensure_not_symlink(path: &Path) -> Result<(), TunError> {
        match std::fs::symlink_metadata(path) {
            Ok(meta) if meta.file_type().is_symlink() => Err(TunError::new(
                ErrorCode::TunApplyFailed,
                format!(
                    "refusing to overwrite symlink {}; manage DNS via systemd-resolved instead",
                    path.display()
                ),
            )),
            Ok(_) => Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(TunError::new(
                ErrorCode::TunApplyFailed,
                format!("stat {}: {err}", path.display()),
            )),
        }
    }

    fn read_regular_file_nofollow(path: &Path) -> Result<Option<Vec<u8>>, TunError> {
        let mut file = match OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(path)
        {
            Ok(file) => file,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(err) if err.raw_os_error() == Some(libc::ELOOP) => {
                return Err(TunError::new(
                    ErrorCode::TunApplyFailed,
                    format!("refusing to follow symlink {}", path.display()),
                ));
            }
            Err(err) => {
                return Err(TunError::new(
                    ErrorCode::TunApplyFailed,
                    format!("open {}: {err}", path.display()),
                ));
            }
        };
        let meta = file.metadata().map_err(|err| {
            TunError::new(
                ErrorCode::TunApplyFailed,
                format!("stat {}: {err}", path.display()),
            )
        })?;
        if !meta.file_type().is_file() {
            return Err(TunError::new(
                ErrorCode::TunApplyFailed,
                format!("{} is not a regular file", path.display()),
            ));
        }
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes).map_err(|err| {
            TunError::new(
                ErrorCode::TunApplyFailed,
                format!("read {}: {err}", path.display()),
            )
        })?;
        Ok(Some(bytes))
    }

    fn write_file_atomic(path: &Path, bytes: &[u8], mode: u32) -> Result<(), TunError> {
        static TMP_COUNTER: AtomicUsize = AtomicUsize::new(0);
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("/"));
        std::fs::create_dir_all(parent).map_err(|err| {
            TunError::new(
                ErrorCode::TunApplyFailed,
                format!("create dir {}: {err}", parent.display()),
            )
        })?;
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("resolv.conf");
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let tmp = parent.join(format!(
            ".ice-box-{name}.{}.{nanos}.{seq}.tmp",
            std::process::id()
        ));
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(mode)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&tmp)
            .map_err(|err| {
                TunError::new(
                    ErrorCode::TunApplyFailed,
                    format!("create {}: {err}", tmp.display()),
                )
            })?;
        // Explicitly fchmod on the open fd so a restrictive process umask
        // (e.g. hardened systemd UMask) cannot make /etc/resolv.conf unreadable.
        if let Err(err) = file.set_permissions(std::fs::Permissions::from_mode(mode)) {
            let _ = std::fs::remove_file(&tmp);
            return Err(TunError::new(
                ErrorCode::TunApplyFailed,
                format!("chmod {}: {err}", tmp.display()),
            ));
        }
        if let Err(err) = file.write_all(bytes) {
            let _ = std::fs::remove_file(&tmp);
            return Err(TunError::new(
                ErrorCode::TunApplyFailed,
                format!("write {}: {err}", tmp.display()),
            ));
        }
        if let Err(err) = file.sync_all() {
            let _ = std::fs::remove_file(&tmp);
            return Err(TunError::new(
                ErrorCode::TunApplyFailed,
                format!("sync {}: {err}", tmp.display()),
            ));
        }
        drop(file);
        std::fs::rename(&tmp, path).map_err(|err| {
            let _ = std::fs::remove_file(&tmp);
            TunError::new(
                ErrorCode::TunApplyFailed,
                format!("replace {}: {err}", path.display()),
            )
        })
    }

    #[cfg(any(target_os = "linux", test))]
    fn set_static_resolv_conf_at(
        resolv_path: &Path,
        backup_path: &Path,
        servers: &[String],
    ) -> Result<(), TunError> {
        ensure_not_symlink(resolv_path)?;
        if servers.is_empty() {
            // Preserve external edits (e.g. NetworkManager/dhclient replacing
            // resolv.conf while TUN was active): only restore if our managed
            // marker is still present.
            let current = read_regular_file_nofollow(resolv_path)?;
            if let Some(bytes) = current.as_deref() {
                if !is_managed_resolv_conf(bytes) {
                    let _ = std::fs::remove_file(backup_path);
                    return Ok(());
                }
            }
            let Some(backup_bytes) = read_regular_file_nofollow(backup_path)? else {
                tracing::warn!(
                    backup = %backup_path.display(),
                    "static resolv.conf backup not found; leaving resolv.conf untouched"
                );
                return Ok(());
            };
            ensure_not_symlink(resolv_path)?;
            write_file_atomic(resolv_path, &backup_bytes, 0o644)?;
            if let Err(err) = std::fs::remove_file(backup_path) {
                if err.kind() != std::io::ErrorKind::NotFound {
                    return Err(TunError::new(
                        ErrorCode::TunApplyFailed,
                        format!("remove {}: {err}", backup_path.display()),
                    ));
                }
            }
            return Ok(());
        }

        let mut created_backup = false;
        if let Some(existing) = read_regular_file_nofollow(resolv_path)? {
            if !is_managed_resolv_conf(&existing) {
                ensure_not_symlink(backup_path)?;
                write_file_atomic(backup_path, &existing, 0o600)?;
                created_backup = true;
            }
        }

        let mut content = String::from(MANAGED_RESOLV_CONF_MARKER);
        content.push('\n');
        for server in servers {
            content.push_str("nameserver ");
            content.push_str(server);
            content.push('\n');
        }
        ensure_not_symlink(resolv_path)?;
        if let Err(err) = write_file_atomic(resolv_path, content.as_bytes(), 0o644) {
            if created_backup {
                let _ = std::fs::remove_file(backup_path);
            }
            return Err(err);
        }
        Ok(())
    }

    fn restore_static_resolv_conf_backup_at(
        resolv_path: &Path,
        backup_path: &Path,
    ) -> Result<bool, String> {
        let meta = match std::fs::symlink_metadata(resolv_path) {
            Ok(meta) => meta,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(err) => return Err(format!("stat {}: {err}", resolv_path.display())),
        };
        if !meta.file_type().is_file() {
            return Ok(false);
        }
        let current = match read_regular_file_nofollow(resolv_path) {
            Ok(Some(bytes)) => bytes,
            Ok(None) => return Ok(false),
            Err(err) => {
                if err.message.contains("symlink") {
                    return Ok(false);
                }
                return Err(err.message);
            }
        };
        if !is_managed_resolv_conf(&current) {
            return Ok(false);
        }
        let Some(backup_bytes) =
            read_regular_file_nofollow(backup_path).map_err(|err| err.message)?
        else {
            return Ok(false);
        };
        ensure_not_symlink(resolv_path).map_err(|err| err.message)?;
        write_file_atomic(resolv_path, &backup_bytes, 0o644).map_err(|err| err.message)?;
        if let Err(err) = std::fs::remove_file(backup_path) {
            if err.kind() != std::io::ErrorKind::NotFound {
                return Err(format!("remove {}: {err}", backup_path.display()));
            }
        }
        Ok(true)
    }

    /// Restore the pre-TUN static `/etc/resolv.conf` raw-byte backup if and
    /// only if `/etc/resolv.conf` is a regular file starting with
    /// [`MANAGED_RESOLV_CONF_MARKER`] and the backup exists.
    ///
    /// Returns `Ok(true)` if restored, `Ok(false)` if there was nothing to
    /// restore (e.g. symlinked `systemd-resolved`, externally modified file,
    /// or missing backup).
    pub fn restore_static_resolv_conf_backup() -> Result<bool, String> {
        restore_static_resolv_conf_backup_at(
            Path::new("/etc/resolv.conf"),
            Path::new(ice_tun_helper_proto::install_paths::RESOLV_CONF_BACKUP_DEST),
        )
    }

    #[cfg(target_os = "linux")]
    fn run_resolvectl(args: &[&str]) -> Result<(), TunError> {
        let output = Command::new("resolvectl")
            .args(args)
            .stdin(Stdio::null())
            .output()
            .map_err(|err| {
                TunError::new(
                    ErrorCode::TunApplyFailed,
                    format!("run resolvectl {args:?}: {err}"),
                )
            })?;
        if output.status.success() {
            Ok(())
        } else {
            Err(TunError::new(
                ErrorCode::TunApplyFailed,
                format!(
                    "resolvectl {args:?} failed (exit {:?}): {}",
                    output.status.code(),
                    String::from_utf8_lossy(&output.stderr).trim()
                ),
            ))
        }
    }

    #[cfg(target_os = "linux")]
    fn set_system_dns(service: &str, servers: &[String]) -> Result<(), TunError> {
        if service == LINUX_RESOLV_CONF_SERVICE {
            return set_static_resolv_conf_at(
                Path::new("/etc/resolv.conf"),
                Path::new(ice_tun_helper_proto::install_paths::RESOLV_CONF_BACKUP_DEST),
                servers,
            );
        }
        if servers.is_empty() {
            // Once the kernel destroys the TUN interface, systemd-resolved
            // drops its per-link DNS automatically; treat a gone link as clean.
            if !Path::new(&format!("/sys/class/net/{service}")).exists() {
                let _ = run_resolvectl(&["flush-caches"]);
                return Ok(());
            }
            run_resolvectl(&["revert", service])?;
            let _ = run_resolvectl(&["flush-caches"]);
            return Ok(());
        }
        let mut dns_args = vec!["dns", service];
        dns_args.extend(servers.iter().map(String::as_str));
        run_resolvectl(&dns_args)?;
        run_resolvectl(&["domain", service, "~."])?;
        // Best-effort: newer systemd-resolved versions support explicit default-route.
        let _ = run_resolvectl(&["default-route", service, "true"]);
        let _ = run_resolvectl(&["flush-caches"]);
        Ok(())
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    fn set_system_dns(_service: &str, _servers: &[String]) -> Result<(), TunError> {
        Err(TunError::new(
            ErrorCode::TunNotSupported,
            "system DNS updates are only supported on macOS and Linux",
        ))
    }

    /// The core lifecycle the daemon controls. Abstracted so tests inject a
    /// fake (or the real binary with a tiny fixture script).
    pub trait CoreRunner {
        /// Spawn `sing-box run -c <config>` with output to `log`; wait bounded
        /// for startup liveness; return the pid.
        fn start(
            &mut self,
            bin: &std::path::Path,
            config: &std::path::Path,
            log: &std::path::Path,
            session: &str,
        ) -> Result<u32, TunError>;
        /// TERM→KILL with bounded grace. A live child stops only when
        /// `session` is the one stored at start. `None` does not match a live
        /// child. No live child reclaims an orphan from the pid file and
        /// ignores `session`.
        fn stop(&mut self, session: Option<&str>) -> Result<(), TunError>;
        /// The current core pid, if any. Reaps a core that exited on its own
        /// (an unreaped zombie would keep `kill(pid, 0)` reporting alive, and
        /// a stale pid would wrongly reject the next Start).
        fn running_pid(&mut self) -> Option<u32>;
        /// Apply `networksetup -setdnsservers` for one service. The daemon
        /// validates arguments before calling this.
        fn set_dns(&mut self, service: &str, servers: &[String]) -> Result<(), TunError>;
    }

    /// Real runner: spawns the bundled sing-box as root and terminates it with
    /// TERM→KILL grace. Mirrors `SudoCoreCoordinator`'s bounded waits. Keeps
    /// the `Child` handle so the process is reaped (a zombie would otherwise
    /// stay "alive" for `kill(pid, 0)`).
    ///
    /// A daemon restart loses the `Child` handle while the spawned core keeps
    /// running (the core is not a child of launchd), so `stop` also reclaims a
    /// leftover core the app recorded in its pid file (`sing-box.pid`): the
    /// helper is the only component allowed to terminate a root-owned core, and
    /// without this fallback an orphan would hold the inbound/Clash API ports
    /// and make the next Start fail with `bind: address already in use`.
    pub struct ProcessCoreRunner {
        child: Option<std::process::Child>,
        /// Session of the live child. Empty when the daemon has no child
        /// handle, including after a restart that left an orphan pid file.
        session: Option<String>,
        /// App data dir; contains the `sing-box.pid` file the app writes.
        data_dir: PathBuf,
        /// The bundled core binary path (fixed at install). Used to confirm a
        /// pid-file pid belongs to this installation's core before killing it.
        core_bin: PathBuf,
        /// Authorized user uid for verifying `data_dir` ownership when reading
        /// fallback `sing-box.pid`.
        allowed_uid: Option<u32>,
        /// Root-owned run dir holding the helper's own `core.pid` (`0600`).
        protected_run_dir: Option<PathBuf>,
        /// Lock-free view of the live child PID for non-blocking `Status` probes.
        live_pid: Arc<AtomicU32>,
    }

    impl ProcessCoreRunner {
        pub fn new(data_dir: PathBuf, core_bin: PathBuf) -> Self {
            Self {
                child: None,
                session: None,
                data_dir,
                core_bin,
                allowed_uid: None,
                protected_run_dir: None,
                live_pid: Arc::new(AtomicU32::new(0)),
            }
        }

        pub fn with_security_context(
            mut self,
            allowed_uid: Option<u32>,
            protected_run_dir: PathBuf,
        ) -> Self {
            self.allowed_uid = allowed_uid;
            self.protected_run_dir = Some(protected_run_dir);
            self
        }

        pub fn live_pid_handle(&self) -> Arc<AtomicU32> {
            Arc::clone(&self.live_pid)
        }

        fn clear_live_child(&mut self) {
            self.child = None;
            self.session = None;
            self.live_pid.store(0, Ordering::Relaxed);
            if let Some(dir) = &self.protected_run_dir {
                let _ = std::fs::remove_file(dir.join("core.pid"));
            }
        }

        fn record_protected_pid(&self, pid: u32) {
            let Some(dir) = &self.protected_run_dir else {
                return;
            };
            let _ = std::fs::create_dir_all(dir);
            let path = dir.join("core.pid");
            let _ = std::fs::remove_file(&path);
            if let Ok(mut f) = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW)
                .open(&path)
            {
                let _ = writeln!(f, "{pid}");
            }
        }
    }

    impl Default for ProcessCoreRunner {
        fn default() -> Self {
            Self::new(PathBuf::new(), PathBuf::new())
        }
    }

    impl CoreRunner for ProcessCoreRunner {
        fn start(
            &mut self,
            bin: &std::path::Path,
            config: &std::path::Path,
            log: &std::path::Path,
            session: &str,
        ) -> Result<u32, TunError> {
            if let Some(child) = self.child.as_mut() {
                // The saved handle may be stale: a core that exited on its
                // own leaves the child un-reaped (a zombie). Reap it so a new
                // Start is accepted; a genuinely running core keeps rejecting.
                if matches!(child.try_wait(), Ok(Some(_))) {
                    self.clear_live_child();
                } else {
                    return Err(TunError::new(
                        ErrorCode::TunApplyFailed,
                        "core already running; stop it first",
                    ));
                }
            }
            if let Some(parent) = log.parent() {
                std::fs::create_dir_all(parent).map_err(|e| {
                    TunError::new(
                        ErrorCode::TunApplyFailed,
                        format!("create log dir {}: {e}", parent.display()),
                    )
                })?;
            }
            cap_core_log(log);
            // Rebuild the command per attempt: a failed spawn consumes the
            // redirected stdio handles, so the retry must reopen the log.
            let spawn_core = || -> std::io::Result<std::process::Child> {
                let log_file = OpenOptions::new()
                    .create(true)
                    .append(true)
                    .custom_flags(libc::O_NOFOLLOW)
                    .open(log)
                    .map_err(|e| {
                        std::io::Error::new(
                            e.kind(),
                            format!("open core log {}: {e}", log.display()),
                        )
                    })?;
                let log_err = log_file
                    .try_clone()
                    .map_err(|e| std::io::Error::new(e.kind(), format!("clone log handle: {e}")))?;
                Command::new(bin)
                    .arg("run")
                    .arg("-c")
                    .arg(config)
                    .stdin(Stdio::null())
                    .stdout(Stdio::from(log_file))
                    .stderr(Stdio::from(log_err))
                    .spawn()
            };
            let mut child = ice_spawn::spawn_with_lock_retry(spawn_core).map_err(|e| {
                TunError::new(
                    ErrorCode::TunApplyFailed,
                    format!("spawn {} run -c {}: {e}", bin.display(), config.display()),
                )
            })?;
            let pid = child.id();

            // Bounded liveness wait: catch immediate config/bind errors.
            let deadline = Instant::now() + STARTUP_LIVENESS_WAIT;
            loop {
                match child.try_wait() {
                    Ok(Some(code)) => {
                        return Err(TunError::new(
                            ErrorCode::TunHealthcheckFailed,
                            format!(
                                "core exited during startup (code {code}); check {}",
                                log.display()
                            ),
                        ));
                    }
                    Ok(None) => {}
                    Err(e) => {
                        return Err(TunError::new(
                            ErrorCode::TunApplyFailed,
                            format!("poll core: {e}"),
                        ));
                    }
                }
                if Instant::now() >= deadline {
                    break;
                }
                std::thread::sleep(LIVENESS_POLL);
            }
            self.child = Some(child);
            self.session = Some(session.to_string());
            self.live_pid.store(pid, Ordering::Relaxed);
            self.record_protected_pid(pid);
            tracing::info!(pid, "core started via privileged helper");
            Ok(pid)
        }

        fn stop(&mut self, session: Option<&str>) -> Result<(), TunError> {
            if let Some(child) = self.child.as_mut() {
                if matches!(child.try_wait(), Ok(Some(_))) {
                    self.clear_live_child();
                }
            }
            if self.child.is_some() {
                let session_matches = session.is_some_and(|session| {
                    self.session
                        .as_deref()
                        .is_some_and(|stored| constant_time_eq(stored, session))
                });
                if !session_matches {
                    return Err(TunError::new(
                        ErrorCode::TunHelperSessionMismatch,
                        "stop session does not match the running core",
                    ));
                }
            }
            if self.child.is_none() {
                // No live handle: either nothing was ever started, or the
                // daemon restarted and the core outlived it. Reclaim the
                // leftover core from the app's pid file so an orphan cannot
                // hold the ports for the next Start.
                return self.stop_orphan_from_pid_file();
            }
            let result: Result<(), TunError> = (|| {
                let child = self.child.as_mut().expect("child checked above");
                let pid = child.id();
                // SAFETY: `kill(SIGTERM)` takes a pid and signal only, touching no memory.
                let term = unsafe { libc::kill(pid as i32, libc::SIGTERM) };
                if term != 0 {
                    let err = std::io::Error::last_os_error();
                    if err.raw_os_error() == Some(libc::ESRCH) {
                        // Already gone; reap and report clean.
                        let _ = child.wait();
                        Ok(())
                    } else {
                        Err(TunError::new(
                            ErrorCode::TunRestoreFailed,
                            format!("kill TERM {pid}: {err}"),
                        ))
                    }
                } else {
                    let deadline = Instant::now() + TERM_GRACE;
                    let mut terminated = false;
                    loop {
                        match child.try_wait() {
                            Ok(Some(_)) => {
                                terminated = true;
                                break;
                            }
                            Ok(None) => {}
                            Err(e) => {
                                return Err(TunError::new(
                                    ErrorCode::TunRestoreFailed,
                                    format!("wait core {pid}: {e}"),
                                ));
                            }
                        }
                        if Instant::now() >= deadline {
                            break;
                        }
                        std::thread::sleep(LIVENESS_POLL);
                    }
                    if terminated {
                        Ok(())
                    } else {
                        // SAFETY: `kill(SIGKILL)` takes a pid and signal only, touching no memory.
                        unsafe { libc::kill(pid as i32, libc::SIGKILL) };
                        let deadline = Instant::now() + KILL_GRACE;
                        loop {
                            match child.try_wait() {
                                Ok(Some(_)) => {
                                    terminated = true;
                                    break;
                                }
                                Ok(None) => {}
                                Err(e) => {
                                    return Err(TunError::new(
                                        ErrorCode::TunRestoreFailed,
                                        format!("wait core {pid}: {e}"),
                                    ));
                                }
                            }
                            if Instant::now() >= deadline {
                                break;
                            }
                            std::thread::sleep(LIVENESS_POLL);
                        }
                        if terminated {
                            Ok(())
                        } else {
                            // Keep the handle on failure so a later
                            // Status/Stop request can still observe and retry
                            // cleanup of the live process.
                            Err(TunError::new(
                                ErrorCode::TunRecoveryRequired,
                                format!("core (pid {pid}) survived TERM and KILL"),
                            ))
                        }
                    }
                }
            })();
            if result.is_ok() {
                self.clear_live_child();
            }
            result
        }

        fn running_pid(&mut self) -> Option<u32> {
            let child = self.child.as_mut()?;
            match child.try_wait() {
                Ok(Some(_)) => {
                    self.clear_live_child();
                    None
                }
                Ok(None) => Some(child.id()),
                Err(_) => Some(child.id()),
            }
        }

        fn set_dns(&mut self, service: &str, servers: &[String]) -> Result<(), TunError> {
            set_system_dns(service, servers)
        }
    }

    impl ProcessCoreRunner {
        fn read_orphan_pid(&self) -> Option<u32> {
            if let Some(dir) = &self.protected_run_dir {
                let path = dir.join("core.pid");
                if let Ok(Some(bytes)) = read_regular_file_nofollow(&path) {
                    if let Ok(pid) = String::from_utf8_lossy(&bytes).trim().parse::<u32>() {
                        return Some(pid);
                    }
                }
            }
            if self.data_dir.as_os_str().is_empty() {
                return None;
            }
            let bytes =
                read_bounded_file_in_dir(&self.data_dir, "sing-box.pid", self.allowed_uid, 64)
                    .ok()??;
            String::from_utf8_lossy(&bytes).trim().parse::<u32>().ok()
        }

        fn stop_orphan_from_pid_file(&self) -> Result<(), TunError> {
            let Some(pid) = self.read_orphan_pid() else {
                return Ok(());
            };
            if !pid_alive(pid) {
                if let Some(dir) = &self.protected_run_dir {
                    let _ = std::fs::remove_file(dir.join("core.pid"));
                }
                return Ok(());
            }
            if !pid_matches_core(pid, &self.core_bin) {
                tracing::warn!(
                    pid,
                    "pid file points at a process that is not this install's core; leaving it alone"
                );
                return Ok(());
            }
            tracing::info!(pid, "reclaiming leftover core recorded in the pid file");
            let res = terminate_pid(pid, &self.core_bin.to_string_lossy());
            if res.is_ok() {
                if let Some(dir) = &self.protected_run_dir {
                    let _ = std::fs::remove_file(dir.join("core.pid"));
                }
            }
            res
        }
    }

    fn pid_alive(pid: u32) -> bool {
        // SAFETY: `kill(pid, 0)` only probes for existence.
        let rc = unsafe { libc::kill(pid as i32, 0) };
        rc == 0 || std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
    }

    fn waitid_reports_exited(pid: u32) -> bool {
        // SAFETY: `siginfo_t` is plain integers; `waitid` inspects our child without reaping.
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        // SAFETY: `info` is writable and `WNOWAIT` leaves exit status intact.
        let rc = unsafe {
            libc::waitid(
                libc::P_PID,
                pid as libc::id_t,
                &mut info,
                libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
            )
        };
        if rc != 0 {
            return false;
        }
        #[cfg(any(target_os = "linux", target_os = "android"))]
        let reported = {
            // SAFETY: `waitid` succeeded and populated `info`.
            unsafe { info.si_pid() }
        };
        #[cfg(not(any(target_os = "linux", target_os = "android")))]
        let reported = info.si_pid;
        reported == pid as libc::pid_t
    }

    fn pid_running(pid: u32) -> bool {
        if !pid_alive(pid) || waitid_reports_exited(pid) {
            return false;
        }
        #[cfg(target_os = "linux")]
        {
            let Ok(raw) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
                return pid_alive(pid);
            };
            let Some(after_comm) = raw.rfind(')') else {
                return pid_alive(pid);
            };
            let state = raw[after_comm + 1..]
                .trim_start()
                .as_bytes()
                .first()
                .copied();
            !matches!(state, Some(b'Z' | b'X'))
        }
        #[cfg(target_os = "macos")]
        {
            // `proc_pidinfo(PROC_PIDTBSDINFO)` returns 0 on zombies; query
            // 64-bit Darwin `kinfo_proc` (`sizeof == 648`, `p_stat` at offset 36)
            // via `sysctl` so non-child zombies are detected too.
            const KINFO_PROC_SIZE: usize = 648;
            const KINFO_P_STAT_OFFSET: usize = 36;
            const _: () = assert!(std::mem::size_of::<usize>() == 8);

            #[repr(C, align(8))]
            struct KinfoProcBuf([u8; KINFO_PROC_SIZE]);

            let mut mib = [
                libc::CTL_KERN,
                libc::KERN_PROC,
                libc::KERN_PROC_PID,
                pid as libc::c_int,
            ];
            let mut buf = KinfoProcBuf([0u8; KINFO_PROC_SIZE]);
            let mut size = KINFO_PROC_SIZE;
            // SAFETY: `mib` has 4 elements and `buf` is 8-byte aligned for `KINFO_PROC_SIZE` bytes.
            let rc = unsafe {
                libc::sysctl(
                    mib.as_mut_ptr(),
                    mib.len() as libc::c_uint,
                    buf.0.as_mut_ptr().cast(),
                    &mut size,
                    std::ptr::null_mut(),
                    0,
                )
            };
            if rc == 0 {
                if size == 0 {
                    return false;
                }
                if size >= KINFO_PROC_SIZE {
                    return u32::from(buf.0[KINFO_P_STAT_OFFSET]) != libc::SZOMB;
                }
            }
            pid_alive(pid)
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        {
            pid_alive(pid)
        }
    }

    fn pid_matches_core(pid: u32, core_bin: &Path) -> bool {
        let Some(image) = pid_image_path(pid) else {
            return false;
        };
        if path_is_core_bin(&image.to_string_lossy(), core_bin) {
            return true;
        }
        #[cfg(any(test, feature = "test-hooks"))]
        {
            if !argv0_is_unix_interpreter(&image.to_string_lossy()) {
                return false;
            }
            pid_argv(pid)
                .as_ref()
                .and_then(|argv| argv.get(1))
                .is_some_and(|script| {
                    !script.starts_with('-') && path_is_core_bin(script, core_bin)
                })
        }
        #[cfg(not(any(test, feature = "test-hooks")))]
        {
            false
        }
    }

    fn pid_image_path(pid: u32) -> Option<PathBuf> {
        #[cfg(target_os = "macos")]
        {
            macos_proc_pidpath(pid)
        }
        #[cfg(target_os = "linux")]
        {
            std::fs::read_link(format!("/proc/{pid}/exe")).ok()
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        {
            let _ = pid;
            None
        }
    }

    #[cfg(target_os = "macos")]
    fn macos_proc_pidpath(pid: u32) -> Option<PathBuf> {
        let mut buf = [0u8; 4096];
        // SAFETY: `proc_pidpath` writes at most `buf.len()` bytes into `buf`.
        let n = unsafe {
            libc::proc_pidpath(
                pid as libc::c_int,
                buf.as_mut_ptr().cast(),
                buf.len() as u32,
            )
        };
        if n <= 0 {
            return None;
        }
        let path = std::str::from_utf8(&buf[..n as usize]).ok()?;
        Some(PathBuf::from(path))
    }

    #[cfg(any(test, feature = "test-hooks"))]
    fn pid_argv(pid: u32) -> Option<Vec<String>> {
        #[cfg(target_os = "macos")]
        {
            macos_pid_argv(pid)
        }
        #[cfg(target_os = "linux")]
        {
            let raw = std::fs::read(format!("/proc/{pid}/cmdline")).ok()?;
            let argv: Vec<String> = raw
                .split(|b| *b == 0)
                .filter(|s| !s.is_empty())
                .map(|s| String::from_utf8_lossy(s).into_owned())
                .collect();
            if argv.is_empty() {
                None
            } else {
                Some(argv)
            }
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        {
            let _ = pid;
            None
        }
    }

    #[cfg(all(target_os = "macos", any(test, feature = "test-hooks")))]
    fn macos_pid_argv(pid: u32) -> Option<Vec<String>> {
        let mut mib = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid as i32];
        let mut size = 0usize;
        // SAFETY: `sysctl` with a null old buffer only reports the required size.
        let rc = unsafe {
            libc::sysctl(
                mib.as_mut_ptr(),
                3,
                std::ptr::null_mut(),
                &mut size,
                std::ptr::null_mut(),
                0,
            )
        };
        if rc != 0 || size < 4 {
            return None;
        }
        let mut buf = vec![0u8; size];
        // SAFETY: `buf` holds `size` bytes and `size` is re-checked by the call.
        let rc = unsafe {
            libc::sysctl(
                mib.as_mut_ptr(),
                3,
                buf.as_mut_ptr().cast(),
                &mut size,
                std::ptr::null_mut(),
                0,
            )
        };
        if rc != 0 {
            return None;
        }
        buf.truncate(size);
        let argc = i32::from_ne_bytes(buf.get(0..4)?.try_into().ok()?);
        if !(1..=4096).contains(&argc) {
            return None;
        }
        let rest = buf.get(4..)?;
        let exec_end = rest.iter().position(|&b| b == 0)?;
        let mut pos = exec_end + 1;
        while pos < rest.len() && rest[pos] == 0 {
            pos += 1;
        }
        let mut args = Vec::with_capacity(argc as usize);
        for _ in 0..argc {
            if pos >= rest.len() {
                break;
            }
            let rel = rest[pos..].iter().position(|&b| b == 0)?;
            let end = pos + rel;
            args.push(std::str::from_utf8(&rest[pos..end]).ok()?.to_string());
            pos = end + 1;
        }
        if args.is_empty() {
            None
        } else {
            Some(args)
        }
    }

    /// argv0 of a `ps` command line must be this core — not a substring of a
    /// longer path (`sing-box-wrapper`) or a shell `-c` string. A shebang
    /// leftover (`sh /path/to/core …`) matches argv1 against the core.
    /// Production reclaim uses image path + argv; this stays as the unit-test
    /// oracle for that argv0/shebang parsing.
    #[cfg(test)]
    fn command_matches_core_bin(command: &str, core_bin: &std::path::Path) -> bool {
        let (argv0, rest) = split_command_argv0(command);
        if path_is_core_bin(argv0, core_bin) {
            return true;
        }
        if !argv0_is_unix_interpreter(argv0) {
            return false;
        }
        shebang_script_arg(rest).is_some_and(|script| path_is_core_bin(script, core_bin))
    }

    #[cfg(test)]
    fn split_command_argv0(command: &str) -> (&str, &str) {
        let trimmed = command.trim();
        if let Some(rest) = trimmed.strip_prefix('"') {
            if let Some(end) = rest.find('"') {
                return (&rest[..end], rest.get(end + 1..).unwrap_or(""));
            }
        }
        match trimmed.split_once(char::is_whitespace) {
            Some((head, tail)) => (head, tail),
            None => (trimmed, ""),
        }
    }

    #[cfg(test)]
    fn shebang_script_arg(rest: &str) -> Option<&str> {
        let rest = rest.trim_start();
        if rest.is_empty() {
            return None;
        }
        let tok = if let Some(inner) = rest.strip_prefix('"') {
            let end = inner.find('"')?;
            &inner[..end]
        } else {
            rest.split_whitespace().next()?
        };
        if tok.starts_with('-') {
            None
        } else {
            Some(tok)
        }
    }

    #[cfg(any(test, feature = "test-hooks"))]
    fn argv0_is_unix_interpreter(path: &str) -> bool {
        let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
        matches!(name, "sh" | "bash" | "dash" | "zsh" | "busybox" | "env")
    }

    fn path_is_core_bin(image: &str, core_bin: &std::path::Path) -> bool {
        // Atomic binary upgrades on Linux leave a running orphan's /proc/<pid>/exe
        // ending with " (deleted)".
        let normalized = image.strip_suffix(" (deleted)").unwrap_or(image);
        let image_path = std::path::Path::new(normalized);
        if let (Ok(left), Ok(right)) = (image_path.canonicalize(), core_bin.canonicalize()) {
            return left == right;
        }
        let left = image_path.to_string_lossy().replace('/', "\\");
        let right = core_bin.to_string_lossy().replace('/', "\\");
        left.eq_ignore_ascii_case(&right)
    }

    /// TERM→KILL a pid with bounded grace, probing liveness via `kill(pid, 0)`.
    /// Used to reclaim a leftover core when no `Child` handle is available
    /// (the daemon restarted and lost it).
    fn terminate_pid(pid: u32, desc: &str) -> Result<(), TunError> {
        // SAFETY: `kill(SIGTERM)` takes a pid and signal only, touching no memory.
        let _ = unsafe { libc::kill(pid as i32, libc::SIGTERM) };
        let deadline = Instant::now() + TERM_GRACE;
        while Instant::now() < deadline {
            if !pid_running(pid) {
                return Ok(());
            }
            std::thread::sleep(LIVENESS_POLL);
        }
        // SAFETY: `kill(SIGKILL)` takes a pid and signal only, touching no memory.
        let _ = unsafe { libc::kill(pid as i32, libc::SIGKILL) };
        let deadline = Instant::now() + KILL_GRACE;
        while Instant::now() < deadline {
            if !pid_running(pid) {
                return Ok(());
            }
            std::thread::sleep(LIVENESS_POLL);
        }
        if pid_running(pid) {
            Err(TunError::new(
                ErrorCode::TunRecoveryRequired,
                format!("orphan core (pid {pid}, {desc}) survived TERM and KILL"),
            ))
        } else {
            Ok(())
        }
    }

    /// Unix liveness probe: `kill(pid, 0)`.
    #[cfg(test)]
    mod tests {
        use super::*;
        use std::io::Read;
        use std::os::unix::fs::PermissionsExt;
        use std::os::unix::net::UnixStream;
        use std::sync::Arc;

        /// Unix liveness probe: `kill(pid, 0)`.
        fn pid_is_alive(pid: u32) -> bool {
            // SAFETY: `kill(pid, 0)` only probes for existence.
            let rc = unsafe { libc::kill(pid as i32, 0) };
            rc == 0 || std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
        }

        static PEER42: FixedPeerAuth = FixedPeerAuth(42);
        static PEER7: FixedPeerAuth = FixedPeerAuth(7);

        fn fixture_config(token: &str, data_dir: &std::path::Path) -> ServerConfig {
            ServerConfig {
                token: token.to_string(),
                data_dir: data_dir.to_path_buf(),
                core_bin: PathBuf::from("/bin/sleep"),
                core_log: std::env::temp_dir().join("ice-helper-test.log"),
                allowed_uid: Some(42),
                protected_run_dir: data_dir.join("protected-run"),
                resources_dir: data_dir.join("resources"),
            }
        }

        fn write_allowed_config(path: &std::path::Path) {
            let json = serde_json::to_vec(&ice_config_guard::minimal_allowed_config()).unwrap();
            std::fs::write(path, json).unwrap();
        }

        /// Build a runner scoped to a fixture config's data dir / core binary.
        fn runner_for(config: &ServerConfig) -> ProcessCoreRunner {
            ProcessCoreRunner::new(config.data_dir.clone(), config.core_bin.clone())
        }

        /// Write an executable fixture "core" that ignores arguments, traps
        /// SIGTERM, and stays alive until terminated.
        fn fixture_core_bin(dir: &std::path::Path) -> PathBuf {
            let bin = dir.join("fake-core");
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::write(
                    &bin,
                    "#!/bin/sh\ntrap 'exit 0' TERM\nwhile :; do sleep 1; done\n",
                )
                .unwrap();
                std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
                // execve returns ETXTBSY while the freshly written inode is
                // still considered busy (its write access lingers a few
                // milliseconds after the last write-open closes). Settle
                // briefly so a parallel spawn cannot race that window; a
                // 10 ms gap already measured 0 failures over 48k trials.
                std::thread::sleep(std::time::Duration::from_millis(25));
            }
            bin
        }

        /// In-process roundtrip: `serve_peer` on one end of a socketpair,
        /// the test drives the other end. The runner is shared across
        /// connections like the daemon's accept loop does.
        fn roundtrip<R: CoreRunner + Send + 'static>(
            config: &ServerConfig,
            auth: &'static dyn PeerAuth,
            runner: Arc<std::sync::Mutex<R>>,
            request: &ice_tun_helper_proto::HelperRequest,
        ) -> Result<ice_tun_helper_proto::HelperResponse, TunError> {
            let (client, server) = UnixStream::pair().expect("socketpair");
            let config = config.clone();
            std::thread::spawn(move || {
                let _ = serve_peer(server, &config, auth, &runner);
            });
            let mut line = ice_tun_helper_proto::encode_request(request)?;
            line.push(b'\n');
            let mut writer = client.try_clone()?;
            writer.write_all(&line)?;
            writer.flush().ok();
            let mut reader = BufReader::new(client);
            let mut response = String::new();
            reader.read_line(&mut response)?;
            ice_tun_helper_proto::decode_response(response.as_bytes())
        }

        fn status_request(token: &str) -> ice_tun_helper_proto::HelperRequest {
            ice_tun_helper_proto::HelperRequest {
                v: PROTOCOL_VERSION,
                token: token.to_string(),
                command: HelperCommand::Status,
            }
        }

        #[test]
        fn wrong_uid_is_rejected_before_dispatch() {
            let dir = std::env::temp_dir();
            let config = fixture_config("tok", &dir);
            let runner = Arc::new(std::sync::Mutex::new(runner_for(&config)));
            let response = roundtrip(&config, &PEER7, runner, &status_request("tok")).unwrap();
            assert!(!response.ok);
            assert_eq!(response.code.as_deref(), Some("tun.permission_required"));
        }

        #[test]
        fn unauthenticated_request_does_not_wait_for_runner_lock() {
            let dir = std::env::temp_dir();
            let config = fixture_config("tok", &dir);
            let runner = Arc::new(std::sync::Mutex::new(runner_for(&config)));
            let _held = runner.lock().expect("hold runner");
            let started = Instant::now();
            let response = roundtrip(&config, &PEER7, Arc::clone(&runner), &status_request("tok"))
                .expect("auth should complete without the runner mutex");
            assert!(
                started.elapsed() < Duration::from_secs(1),
                "unauthenticated peers must not wait on the runner lock"
            );
            assert!(!response.ok);
            assert_eq!(response.code.as_deref(), Some("tun.permission_required"));
        }

        #[test]
        fn wrong_token_is_rejected() {
            let dir = std::env::temp_dir();
            let config = fixture_config("right-token", &dir);
            let runner = Arc::new(std::sync::Mutex::new(runner_for(&config)));
            let response =
                roundtrip(&config, &PEER42, runner, &status_request("wrong-token")).unwrap();
            assert!(!response.ok);
            assert_eq!(response.code.as_deref(), Some("tun.permission_required"));
        }

        #[test]
        fn wrong_version_is_rejected() {
            let dir = std::env::temp_dir();
            let config = fixture_config("tok", &dir);
            let runner = Arc::new(std::sync::Mutex::new(runner_for(&config)));
            let mut req = status_request("tok");
            req.v = 999;
            let response = roundtrip(&config, &PEER42, runner, &req).unwrap();
            assert!(!response.ok);
            assert_eq!(response.code.as_deref(), Some("tun.apply_failed"));
        }

        #[test]
        fn status_ok_reports_no_running_core() {
            let dir = std::env::temp_dir();
            let config = fixture_config("tok", &dir);
            let runner = Arc::new(std::sync::Mutex::new(runner_for(&config)));
            let response = roundtrip(&config, &PEER42, runner, &status_request("tok")).unwrap();
            assert!(response.ok);
            assert_eq!(response.pid, None);
        }

        #[test]
        fn truncate_core_log_empties_current_and_drops_rotations() {
            let dir = std::env::temp_dir().join(format!(
                "ice-helper-truncate-{}",
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            std::fs::create_dir_all(&dir).unwrap();
            let mut config = fixture_config("tok", &dir);
            config.core_log = dir.join("core.log");
            std::fs::write(&config.core_log, vec![b'x'; 64]).unwrap();
            std::fs::write(dir.join("core.log.1"), b"old").unwrap();
            let runner = Arc::new(std::sync::Mutex::new(runner_for(&config)));
            let mut req = status_request("tok");
            req.command = HelperCommand::TruncateCoreLog;
            let response = roundtrip(&config, &PEER42, runner, &req).unwrap();
            assert!(response.ok, "{response:?}");
            assert_eq!(std::fs::read(&config.core_log).unwrap(), b"");
            assert!(!dir.join("core.log.1").exists());
            let _ = std::fs::remove_dir_all(&dir);
        }

        #[test]
        fn cap_core_log_drops_oldest_quarter_and_siblings() {
            let dir = std::env::temp_dir().join(format!(
                "ice-helper-cap-log-{}",
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            std::fs::create_dir_all(&dir).unwrap();
            let path = dir.join("core.log");
            std::fs::write(&path, vec![b'x'; 64]).unwrap();
            std::fs::write(dir.join("core.log.1"), b"old").unwrap();
            cap_core_log_at(&path, 32, 3);
            assert_eq!(std::fs::read(&path).unwrap(), vec![b'x'; 32]);
            assert!(!dir.join("core.log.1").exists());
            std::fs::write(&path, vec![b'y'; 8]).unwrap();
            cap_core_log_at(&path, 32, 3);
            assert_eq!(std::fs::read(&path).unwrap()[0], b'y');
            let _ = std::fs::remove_dir_all(&dir);
        }

        #[test]
        fn start_rejects_config_outside_data_dir() {
            let dir = std::env::temp_dir().join(format!(
                "ice-helper-outside-{}",
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            std::fs::create_dir_all(&dir).unwrap();
            let config = fixture_config("tok", &dir);
            let runner = Arc::new(std::sync::Mutex::new(runner_for(&config)));
            let mut req = status_request("tok");
            req.command = HelperCommand::Start {
                config: "/etc/hosts".into(),
            };
            let response = roundtrip(&config, &PEER42, runner, &req).unwrap();
            assert!(!response.ok);
            assert_eq!(response.code.as_deref(), Some("tun.permission_required"));
            std::fs::remove_dir_all(&dir).unwrap();
        }

        struct RecordingDnsRunner {
            last_dns: Option<(String, Vec<String>)>,
        }

        impl CoreRunner for RecordingDnsRunner {
            fn start(
                &mut self,
                _bin: &std::path::Path,
                _config: &std::path::Path,
                _log: &std::path::Path,
                _session: &str,
            ) -> Result<u32, TunError> {
                Err(TunError::new(
                    ErrorCode::TunApplyFailed,
                    "RecordingDnsRunner does not start a core",
                ))
            }

            fn stop(&mut self, _session: Option<&str>) -> Result<(), TunError> {
                Ok(())
            }

            fn running_pid(&mut self) -> Option<u32> {
                None
            }

            fn set_dns(&mut self, service: &str, servers: &[String]) -> Result<(), TunError> {
                self.last_dns = Some((service.to_string(), servers.to_vec()));
                Ok(())
            }
        }

        fn set_dns_request(service: &str, servers: &[&str]) -> ice_tun_helper_proto::HelperRequest {
            ice_tun_helper_proto::HelperRequest {
                v: PROTOCOL_VERSION,
                token: "tok".into(),
                command: HelperCommand::SetDns {
                    service: service.into(),
                    servers: servers.iter().map(|s| (*s).to_string()).collect(),
                },
            }
        }

        #[test]
        fn set_dns_rejects_invalid_service_server_and_count() {
            let dir = std::env::temp_dir();
            let config = fixture_config("tok", &dir);
            let runner = Arc::new(std::sync::Mutex::new(RecordingDnsRunner { last_dns: None }));

            let response = roundtrip(
                &config,
                &PEER42,
                runner.clone(),
                &set_dns_request("Wi-Fi; rm -rf /", &["1.1.1.1"]),
            )
            .unwrap();
            assert!(!response.ok);
            assert_eq!(response.code.as_deref(), Some("tun.invalid_argument"));
            assert!(runner.lock().unwrap().last_dns.is_none());

            let response = roundtrip(
                &config,
                &PEER42,
                runner.clone(),
                &set_dns_request("Wi-Fi", &["8.8.8.8 evil"]),
            )
            .unwrap();
            assert!(!response.ok);
            assert_eq!(response.code.as_deref(), Some("tun.invalid_argument"));
            assert!(runner.lock().unwrap().last_dns.is_none());

            let over_cap: Vec<String> = (1..=(ice_tun_helper_proto::MAX_DNS_SERVERS + 1))
                .map(|i| format!("1.1.1.{i}"))
                .collect();
            let over_cap_refs: Vec<&str> = over_cap.iter().map(String::as_str).collect();
            let response = roundtrip(
                &config,
                &PEER42,
                runner.clone(),
                &set_dns_request("Wi-Fi", &over_cap_refs),
            )
            .unwrap();
            assert!(!response.ok);
            assert_eq!(response.code.as_deref(), Some("tun.invalid_argument"));
            assert!(runner.lock().unwrap().last_dns.is_none());
        }

        #[test]
        fn open_verified_dir_rejects_user_symlinked_data_dir() {
            let base = std::env::temp_dir().join(format!(
                "ice-helper-dir-symlink-{}",
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            let real_dir = base.join("real");
            let linked_dir = base.join("linked");
            std::fs::create_dir_all(&real_dir).unwrap();
            std::os::unix::fs::symlink(&real_dir, &linked_dir).unwrap();

            assert!(open_verified_dir(&real_dir, None).is_ok());
            assert!(open_verified_dir(&linked_dir, None).is_err());
            assert!(
                write_user_owned_file_in_dir(&linked_dir, "helper-core-session", b"x", None)
                    .is_err()
            );
            assert!(!real_dir.join("helper-core-session").exists());
            let _ = std::fs::remove_dir_all(&base);
        }

        #[test]
        fn set_dns_accepts_validated_payload() {
            let dir = std::env::temp_dir();
            let config = fixture_config("tok", &dir);
            let runner = Arc::new(std::sync::Mutex::new(RecordingDnsRunner { last_dns: None }));
            let response = roundtrip(
                &config,
                &PEER42,
                runner.clone(),
                &set_dns_request("Wi-Fi", &["1.1.1.1"]),
            )
            .unwrap();
            assert!(response.ok, "set_dns failed: {:?}", response.message);
            assert_eq!(
                runner.lock().unwrap().last_dns,
                Some(("Wi-Fi".into(), vec!["1.1.1.1".into()]))
            );
        }

        #[test]
        fn start_and_stop_roundtrip_with_fake_core() {
            let dir = std::env::temp_dir().join(format!(
                "ice-helper-start-{}",
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            std::fs::create_dir_all(&dir).unwrap();
            let config_path = dir.join("config.json");
            write_allowed_config(&config_path);

            // The fixture "core" ignores args and sleeps so liveness holds.
            let mut config = fixture_config("tok", &dir);
            config.core_bin = fixture_core_bin(&dir);
            let runner = Arc::new(std::sync::Mutex::new(runner_for(&config)));

            let mut req = status_request("tok");
            req.command = HelperCommand::Start {
                config: config_path.to_string_lossy().into_owned(),
            };
            let response = roundtrip(&config, &PEER42, runner.clone(), &req).unwrap();
            assert!(response.ok, "start failed: {:?}", response.message);
            let session = response.session.expect("session");
            assert!(ice_tun_helper_proto::is_core_session(&session));
            let session_path = dir.join(CORE_SESSION_FILE);
            assert_eq!(
                std::fs::read_to_string(&session_path).unwrap().trim(),
                session
            );
            let session_mode = std::fs::metadata(&session_path)
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(session_mode, 0o600, "session file must be 0600");
            let dest = dir.join("protected-run").join("config.json");
            let mode = std::fs::metadata(&dest).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "sanitised config must be 0600");
            let pid = response.pid.expect("pid");

            let wrong = ice_tun_helper_proto::HelperRequest {
                v: PROTOCOL_VERSION,
                token: "tok".into(),
                command: HelperCommand::Stop {
                    session: Some("ffffffffffffffffffffffffffffffff".into()),
                },
            };
            let rejected = roundtrip(&config, &PEER42, runner.clone(), &wrong).unwrap();
            assert!(!rejected.ok);
            assert_eq!(
                rejected.code.as_deref(),
                Some("tun.helper_session_mismatch")
            );
            assert!(
                pid_is_alive(pid),
                "a mismatched stop must leave the core running"
            );

            let missing = ice_tun_helper_proto::HelperRequest {
                v: PROTOCOL_VERSION,
                token: "tok".into(),
                command: HelperCommand::Stop { session: None },
            };
            let rejected = roundtrip(&config, &PEER42, runner.clone(), &missing).unwrap();
            assert!(!rejected.ok);
            assert!(
                pid_is_alive(pid),
                "a stop with no session must leave the core running"
            );

            let stop_req = ice_tun_helper_proto::HelperRequest {
                v: PROTOCOL_VERSION,
                token: "tok".into(),
                command: HelperCommand::Stop {
                    session: Some(session),
                },
            };
            let response = roundtrip(&config, &PEER42, runner, &stop_req).unwrap();
            assert!(response.ok, "stop failed: {:?}", response.message);
            assert!(!pid_is_alive(pid), "core must be gone after stop");
            assert!(!session_path.exists(), "stop removes the session file");

            std::fs::remove_dir_all(&dir).unwrap();
        }

        #[test]
        fn start_replaces_session_symlink_without_touching_target() {
            let dir = std::env::temp_dir().join(format!(
                "ice-helper-session-link-{}",
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            std::fs::create_dir_all(&dir).unwrap();
            let config_path = dir.join("config.json");
            write_allowed_config(&config_path);
            let target = dir.join("sentinel");
            std::fs::write(&target, b"keep-me").unwrap();
            std::os::unix::fs::symlink(&target, dir.join(CORE_SESSION_FILE)).unwrap();

            let mut config = fixture_config("tok", &dir);
            config.core_bin = fixture_core_bin(&dir);
            let runner = Arc::new(std::sync::Mutex::new(runner_for(&config)));
            let mut req = status_request("tok");
            req.command = HelperCommand::Start {
                config: config_path.to_string_lossy().into_owned(),
            };
            let response = roundtrip(&config, &PEER42, runner.clone(), &req).unwrap();
            assert!(response.ok, "start failed: {:?}", response.message);
            assert_eq!(std::fs::read(&target).unwrap(), b"keep-me");
            let meta = std::fs::symlink_metadata(dir.join(CORE_SESSION_FILE)).unwrap();
            assert!(meta.file_type().is_file());
            let session = response.session.expect("session");
            assert_eq!(
                std::fs::read_to_string(dir.join(CORE_SESSION_FILE))
                    .unwrap()
                    .trim(),
                session
            );

            let stop_req = ice_tun_helper_proto::HelperRequest {
                v: PROTOCOL_VERSION,
                token: "tok".into(),
                command: HelperCommand::Stop {
                    session: Some(session),
                },
            };
            let _ = roundtrip(&config, &PEER42, runner, &stop_req).unwrap();
            std::fs::remove_dir_all(&dir).unwrap();
        }

        #[test]
        fn start_rejects_tor_outbound() {
            let dir = std::env::temp_dir().join(format!(
                "ice-helper-tor-{}",
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            std::fs::create_dir_all(&dir).unwrap();
            let config_path = dir.join("config.json");
            let mut cfg = ice_config_guard::minimal_allowed_config();
            cfg["outbounds"] = serde_json::json!([{
                "type": "tor",
                "tag": "evil",
                "executable_path": "/usr/bin/tor"
            }]);
            std::fs::write(&config_path, serde_json::to_vec(&cfg).unwrap()).unwrap();

            let mut config = fixture_config("tok", &dir);
            config.core_bin = fixture_core_bin(&dir);
            let runner = Arc::new(std::sync::Mutex::new(runner_for(&config)));

            let mut req = status_request("tok");
            req.command = HelperCommand::Start {
                config: config_path.to_string_lossy().into_owned(),
            };
            let response = roundtrip(&config, &PEER42, runner, &req).unwrap();
            assert!(!response.ok);
            assert_eq!(response.code.as_deref(), Some("tun.config_rejected"));
            assert!(
                response
                    .message
                    .as_deref()
                    .unwrap_or("")
                    .contains("/outbounds/0/type"),
                "{:?}",
                response.message
            );

            std::fs::remove_dir_all(&dir).unwrap();
        }

        #[test]
        fn constant_time_eq_works() {
            assert!(constant_time_eq("abc", "abc"));
            assert!(!constant_time_eq("abc", "abd"));
            assert!(!constant_time_eq("abc", "abcd"));
            assert!(!constant_time_eq("", "a"));
            assert!(constant_time_eq("", ""));
        }

        #[test]
        fn try_acquire_connection_slot_never_exceeds_max() {
            let active = AtomicUsize::new(15);
            assert!(try_acquire_connection_slot(&active, 16));
            assert_eq!(active.load(Ordering::SeqCst), 16);
            assert!(!try_acquire_connection_slot(&active, 16));
            assert_eq!(active.load(Ordering::SeqCst), 16);
        }

        #[test]
        fn try_acquire_connection_slot_is_atomic_under_contention() {
            use std::sync::Arc;
            let active = Arc::new(AtomicUsize::new(0));
            let joins: Vec<_> = (0..32)
                .map(|_| {
                    let active = Arc::clone(&active);
                    std::thread::spawn(move || try_acquire_connection_slot(&active, 16))
                })
                .collect();
            let acquired = joins
                .into_iter()
                .map(|j| j.join().expect("join"))
                .filter(|ok| *ok)
                .count();
            assert_eq!(acquired, 16);
            assert_eq!(active.load(Ordering::SeqCst), 16);
        }

        #[test]
        fn oversized_request_frame_is_rejected_without_a_response() {
            let dir = std::env::temp_dir().join(format!(
                "ice-helper-oversize-{}",
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            std::fs::create_dir_all(&dir).unwrap();
            let config = fixture_config("tok", &dir);
            let runner = Arc::new(std::sync::Mutex::new(runner_for(&config)));
            let (mut client, server) = UnixStream::pair().expect("socketpair");

            let config = config.clone();
            let runner = runner.clone();
            let handle = std::thread::spawn(move || {
                let _ = serve_peer(server, &config, &PEER42, &runner);
            });

            // A well-formed request whose config field pushes the line over
            // the 16 KiB cap. The daemon must reject it without buffering
            // the whole payload or dispatching anything.
            let oversized = format!(
                "{{\"v\":1,\"token\":\"tok\",\"cmd\":\"start\",\"config\":\"{}\"}}\n",
                "x".repeat(MAX_FRAME_BYTES)
            );
            assert!(oversized.len() > MAX_FRAME_BYTES);
            let mut writer = client.try_clone().unwrap();
            // Arm the deadline before the write. The daemon closes an
            // oversized frame without a response, and macOS then rejects
            // SO_RCVTIMEO with EINVAL.
            client
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            writer.write_all(oversized.as_bytes()).unwrap();
            writer.flush().ok();

            // The connection is closed with no response frame.
            let mut buf = String::new();
            let result = client.read_to_string(&mut buf);
            assert!(
                result.is_err() || buf.is_empty(),
                "oversized request must not receive a response frame"
            );
            handle.join().expect("serve thread");
            std::fs::remove_dir_all(&dir).unwrap();
        }

        #[test]
        fn start_twice_is_rejected() {
            let dir = std::env::temp_dir().join(format!(
                "ice-helper-twice-{}",
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            std::fs::create_dir_all(&dir).unwrap();
            let config_path = dir.join("config.json");
            write_allowed_config(&config_path);

            let mut config = fixture_config("tok", &dir);
            config.core_bin = fixture_core_bin(&dir);
            let runner = Arc::new(std::sync::Mutex::new(runner_for(&config)));

            let mut req = status_request("tok");
            req.command = HelperCommand::Start {
                config: config_path.to_string_lossy().into_owned(),
            };
            let first = roundtrip(&config, &PEER42, runner.clone(), &req).unwrap();
            assert!(first.ok);
            let session = first.session.expect("session");

            // Second connection against the same runner: still holding the pid.
            let mut req2 = status_request("tok");
            req2.command = HelperCommand::Start {
                config: config_path.to_string_lossy().into_owned(),
            };
            let second = roundtrip(&config, &PEER42, runner.clone(), &req2).unwrap();
            assert!(!second.ok, "second start must be rejected");

            // Cleanup: TERM the running sleep.
            let stop_req = ice_tun_helper_proto::HelperRequest {
                v: PROTOCOL_VERSION,
                token: "tok".into(),
                command: HelperCommand::Stop {
                    session: Some(session),
                },
            };
            let _ = roundtrip(&config, &PEER42, runner, &stop_req).unwrap();
            std::fs::remove_dir_all(&dir).unwrap();
        }

        #[test]
        fn status_reaps_exited_core_and_start_can_retry() {
            let dir = std::env::temp_dir().join(format!(
                "ice-helper-reap-{}",
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            std::fs::create_dir_all(&dir).unwrap();
            let config_path = dir.join("config.json");
            write_allowed_config(&config_path);

            let mut config = fixture_config("tok", &dir);
            config.core_bin = fixture_core_bin(&dir);
            let runner = Arc::new(std::sync::Mutex::new(runner_for(&config)));

            let mut start_req = status_request("tok");
            start_req.command = HelperCommand::Start {
                config: config_path.to_string_lossy().into_owned(),
            };
            let resp = roundtrip(&config, &PEER42, runner.clone(), &start_req).unwrap();
            assert!(resp.ok, "start failed: {:?}", resp.message);
            let pid = resp.pid.expect("pid");
            assert!(pid_is_alive(pid));

            // The core dies on its own (SIGKILL; the fixture only traps TERM):
            // the daemon must notice on the next Status instead of reporting
            // the stale pid forever and rejecting the next Start.
            // SAFETY: the child fixture is alive here and the test owns its pid.
            unsafe { libc::kill(pid as i32, libc::SIGKILL) };
            let mut reaped = false;
            for _ in 0..100 {
                let resp =
                    roundtrip(&config, &PEER42, runner.clone(), &status_request("tok")).unwrap();
                if resp.pid.is_none() {
                    reaped = true;
                    break;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            assert!(reaped, "status must report the exited core as gone");

            let resp = roundtrip(&config, &PEER42, runner.clone(), &start_req).unwrap();
            assert!(resp.ok, "start after reap must succeed: {:?}", resp.message);
            let pid2 = resp.pid.expect("pid2");
            assert_ne!(pid2, pid, "a fresh process must be spawned");
            let session = resp.session.expect("session");

            let stop_req = ice_tun_helper_proto::HelperRequest {
                v: PROTOCOL_VERSION,
                token: "tok".into(),
                command: HelperCommand::Stop {
                    session: Some(session),
                },
            };
            let resp = roundtrip(&config, &PEER42, runner, &stop_req).unwrap();
            assert!(resp.ok, "stop failed: {:?}", resp.message);
            std::fs::remove_dir_all(&dir).unwrap();
        }

        #[test]
        fn stop_with_lost_handle_reclaims_pid_file_core() {
            let dir = std::env::temp_dir().join(format!(
                "ice-helper-orphan-{}",
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            std::fs::create_dir_all(&dir).unwrap();
            let fake_bin = fixture_core_bin(&dir);
            let mut config = fixture_config("tok", &dir);
            config.core_bin = fake_bin.clone();

            // Simulate a leftover core from a previous daemon session: the
            // runner holds no child handle (daemon restarted).
            let mut child = std::process::Command::new(&fake_bin).spawn().unwrap();
            let pid = child.id();
            // Wait until the spawned shebang script finishes `execve` and its
            // image/argv are visible to `pid_matches_core` (macOS can lag
            // slightly behind `spawn()` under parallel load).
            let ready_deadline = Instant::now() + Duration::from_secs(2);
            while !pid_matches_core(pid, &fake_bin) && Instant::now() < ready_deadline {
                std::thread::sleep(Duration::from_millis(10));
            }
            assert!(
                pid_matches_core(pid, &fake_bin),
                "spawned fake core must report matching executable identity before stop"
            );
            std::fs::write(dir.join("sing-box.pid"), pid.to_string()).unwrap();

            // A fresh runner holds no handle; Stop must reclaim via the pid file.
            let mut runner = runner_for(&config);
            runner.stop(None).unwrap();
            assert!(
                !pid_running(pid),
                "orphan core must be reclaimed via the pid file"
            );

            let _ = child.wait();
            std::fs::remove_dir_all(&dir).unwrap();
        }

        #[test]
        fn stop_leaves_unrelated_pid_file_process_alone() {
            let dir = std::env::temp_dir().join(format!(
                "ice-helper-unrelated-{}",
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            std::fs::create_dir_all(&dir).unwrap();
            let mut config = fixture_config("tok", &dir);
            // Must not be `/bin/sleep`: real image-path matching would then
            // treat the spawned `sleep` as this install's core.
            config.core_bin = dir.join("not-this-installs-core");

            // A live process that is NOT this install's core binary.
            let mut child = std::process::Command::new("sleep")
                .arg("30")
                .spawn()
                .unwrap();
            let pid = child.id();
            std::fs::write(dir.join("sing-box.pid"), pid.to_string()).unwrap();

            let mut runner = runner_for(&config);
            runner.stop(None).unwrap();
            assert!(
                pid_alive(pid),
                "stop must not terminate a pid that is not the core binary"
            );

            // SAFETY: the child fixture is alive here and the test owns its pid.
            let _ = unsafe { libc::kill(pid as i32, libc::SIGKILL) };
            let _ = child.wait();
            std::fs::remove_dir_all(&dir).unwrap();
        }

        #[test]
        fn command_matches_core_bin_requires_argv0_identity() {
            let dir = std::env::temp_dir().join(format!(
                "ice-helper-core-id-{}",
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            std::fs::create_dir_all(&dir).unwrap();
            let bin = dir.join("sing-box");
            std::fs::write(&bin, b"x").unwrap();
            let cmd = format!("{} run -c /tmp/c.json", bin.display());
            assert!(command_matches_core_bin(&cmd, &bin));
            let wrapper = format!("{}-wrapper run -c /tmp/c.json", bin.display());
            assert!(!command_matches_core_bin(&wrapper, &bin));
            let via_shell = format!("/bin/sh -c {} run -c /tmp/c.json", bin.display());
            assert!(!command_matches_core_bin(&via_shell, &bin));
            let shebang = format!("/bin/sh {} run -c /tmp/c.json", bin.display());
            assert!(command_matches_core_bin(&shebang, &bin));
            std::fs::remove_dir_all(&dir).unwrap();
        }

        #[test]
        fn restrict_helper_socket_is_owner_only() {
            let dir = std::env::temp_dir().join(format!(
                "ice-helper-sock-{}",
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            std::fs::create_dir_all(&dir).unwrap();
            let sock = dir.join("helper.sock");
            let listener = std::os::unix::net::UnixListener::bind(&sock).expect("bind");
            // SAFETY: `getuid` has no arguments and no failure mode.
            let uid = unsafe { libc::getuid() };
            restrict_helper_socket(&sock, Some(uid)).expect("restrict");
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&sock).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600, "socket must be 0600, got {mode:#o}");
            drop(listener);
            let _ = std::fs::remove_dir_all(&dir);
        }

        #[test]
        fn static_resolv_conf_backup_preserves_directives_and_restores_verbatim() {
            let dir = std::env::temp_dir().join(format!(
                "ice-helper-resolv-verbatim-{}",
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            std::fs::create_dir_all(&dir).unwrap();
            let conf = dir.join("resolv.conf");
            let backup = dir.join("run").join("resolv.conf.ice-box-backup");
            let original = "# Generated by dhclient\n\
                domain corp.internal\n\
                search corp.internal example.org\n\
                options edns0 trust-ad rotate ndots:2\n\
                nameserver 192.168.1.1\n\
                nameserver fe80::1%eth0\n\
                nameserver 10.0.0.53\n\
                nameserver 10.0.0.54\n\
                nameserver 10.0.0.55\n";
            std::fs::write(&conf, original).unwrap();

            set_static_resolv_conf_at(&conf, &backup, &["9.9.9.9".into(), "1.0.0.1".into()])
                .expect("apply managed resolv.conf");
            let managed = std::fs::read_to_string(&conf).unwrap();
            assert!(managed.starts_with(MANAGED_RESOLV_CONF_MARKER));
            assert!(managed.contains("nameserver 9.9.9.9\n"));
            assert!(managed.contains("nameserver 1.0.0.1\n"));
            assert_eq!(std::fs::read_to_string(&backup).unwrap(), original);
            assert_eq!(
                std::fs::metadata(&backup).unwrap().permissions().mode() & 0o777,
                0o600,
                "backup must be root-only 0600"
            );
            assert_eq!(
                std::fs::metadata(&conf).unwrap().permissions().mode() & 0o777,
                0o644,
                "managed resolv.conf must be world-readable 0644"
            );

            // Re-applying while the managed header is already present must NOT
            // clobber the original backup with managed contents.
            set_static_resolv_conf_at(&conf, &backup, &["9.9.9.9".into()])
                .expect("re-apply managed resolv.conf");
            assert_eq!(std::fs::read_to_string(&backup).unwrap(), original);

            // Empty servers restores the exact original bytes (including >4
            // nameservers, search/domain/options, and link-local %scope) and
            // deletes the backup.
            set_static_resolv_conf_at(&conf, &backup, &[]).expect("restore backup");
            assert_eq!(std::fs::read_to_string(&conf).unwrap(), original);
            assert_eq!(
                std::fs::metadata(&conf).unwrap().permissions().mode() & 0o777,
                0o644,
                "restored resolv.conf must be world-readable 0644"
            );
            assert!(!backup.exists(), "backup must be removed after restore");

            let _ = std::fs::remove_dir_all(&dir);
        }

        #[test]
        fn static_resolv_conf_mid_session_rewrite_updates_backup_on_reapply() {
            let dir = std::env::temp_dir().join(format!(
                "ice-helper-resolv-rewrite-{}",
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            std::fs::create_dir_all(&dir).unwrap();
            let conf = dir.join("resolv.conf");
            let backup = dir.join("resolv.conf.ice-box-backup");
            let net_a = "search home.lan\nnameserver 192.168.1.1\n";
            let net_b = "search office.corp\noptions edns0\nnameserver 10.20.0.1\n";
            std::fs::write(&conf, net_a).unwrap();

            set_static_resolv_conf_at(&conf, &backup, &["9.9.9.9".into(), "1.0.0.1".into()])
                .expect("initial apply");
            assert_eq!(std::fs::read_to_string(&backup).unwrap(), net_a);

            // NetworkManager / dhclient rewrites resolv.conf mid-session without
            // our managed marker.
            std::fs::write(&conf, net_b).unwrap();

            // Self-heal re-applies; backup must refresh to the new network's bytes.
            set_static_resolv_conf_at(&conf, &backup, &["9.9.9.9".into(), "1.0.0.1".into()])
                .expect("self-heal re-apply");
            assert_eq!(std::fs::read_to_string(&backup).unwrap(), net_b);

            set_static_resolv_conf_at(&conf, &backup, &[]).expect("restore new network");
            assert_eq!(std::fs::read_to_string(&conf).unwrap(), net_b);
            assert!(!backup.exists());

            let _ = std::fs::remove_dir_all(&dir);
        }

        #[test]
        fn static_resolv_conf_restore_without_backup_is_noop() {
            let dir = std::env::temp_dir().join(format!(
                "ice-helper-resolv-nobackup-{}",
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            std::fs::create_dir_all(&dir).unwrap();
            let conf = dir.join("resolv.conf");
            let backup = dir.join("missing.backup");
            let original = "nameserver 192.168.1.1\n";
            std::fs::write(&conf, original).unwrap();

            set_static_resolv_conf_at(&conf, &backup, &[]).expect("missing backup is a no-op");
            assert_eq!(std::fs::read_to_string(&conf).unwrap(), original);

            let _ = std::fs::remove_dir_all(&dir);
        }

        #[test]
        fn restore_static_resolv_conf_backup_at_checks_marker_and_type() {
            let dir = std::env::temp_dir().join(format!(
                "ice-helper-resolv-uninstall-{}",
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            std::fs::create_dir_all(&dir).unwrap();
            let conf = dir.join("resolv.conf");
            let backup = dir.join("resolv.conf.ice-box-backup");
            let original = "search lan\noptions edns0\nnameserver 192.168.1.1\n";
            std::fs::write(&conf, original).unwrap();

            set_static_resolv_conf_at(&conf, &backup, &["9.9.9.9".into()]).unwrap();

            // External modification (no marker): must skip restore.
            let external = "nameserver 1.1.1.1\n";
            std::fs::write(&conf, external).unwrap();
            assert!(!restore_static_resolv_conf_backup_at(&conf, &backup).unwrap());
            assert_eq!(std::fs::read_to_string(&conf).unwrap(), external);
            assert!(backup.exists());

            // Managed marker present + backup present: restores and removes backup.
            std::fs::write(
                &conf,
                format!("{MANAGED_RESOLV_CONF_MARKER}\nnameserver 9.9.9.9\n"),
            )
            .unwrap();
            assert!(restore_static_resolv_conf_backup_at(&conf, &backup).unwrap());
            assert_eq!(std::fs::read_to_string(&conf).unwrap(), original);
            assert!(!backup.exists());

            // Calling again with no backup: returns Ok(false).
            std::fs::write(
                &conf,
                format!("{MANAGED_RESOLV_CONF_MARKER}\nnameserver 9.9.9.9\n"),
            )
            .unwrap();
            assert!(!restore_static_resolv_conf_backup_at(&conf, &backup).unwrap());

            // Symlinked resolv.conf (e.g. systemd-resolved): returns Ok(false).
            let target = dir.join("stub-resolv.conf");
            std::fs::write(&target, "nameserver 127.0.0.53\n").unwrap();
            let link = dir.join("link-resolv.conf");
            std::os::unix::fs::symlink(&target, &link).unwrap();
            std::fs::write(&backup, original).unwrap();
            assert!(!restore_static_resolv_conf_backup_at(&link, &backup).unwrap());
            assert_eq!(
                std::fs::read_to_string(&target).unwrap(),
                "nameserver 127.0.0.53\n"
            );

            let _ = std::fs::remove_dir_all(&dir);
        }

        #[test]
        fn static_resolv_conf_refuses_symlinks_for_apply_and_restore() {
            let dir = std::env::temp_dir().join(format!(
                "ice-helper-resolv-symlink-{}",
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            std::fs::create_dir_all(&dir).unwrap();
            let target = dir.join("real-resolv");
            std::fs::write(&target, "nameserver 1.1.1.1\n").unwrap();
            let link = dir.join("symlink-resolv.conf");
            std::os::unix::fs::symlink(&target, &link).unwrap();
            let backup = dir.join("backup");

            let err = set_static_resolv_conf_at(&link, &backup, &["9.9.9.9".into()])
                .expect_err("symlink apply must be refused");
            assert!(err.message.contains("symlink"));
            assert!(!backup.exists());
            assert_eq!(
                std::fs::read_to_string(&target).unwrap(),
                "nameserver 1.1.1.1\n"
            );

            std::fs::write(&backup, "nameserver 9.9.9.9\n").unwrap();
            let err = set_static_resolv_conf_at(&link, &backup, &[])
                .expect_err("symlink restore must be refused");
            assert!(err.message.contains("symlink"));
            assert_eq!(
                std::fs::read_to_string(&target).unwrap(),
                "nameserver 1.1.1.1\n"
            );

            let _ = std::fs::remove_dir_all(&dir);
        }
    }
} // mod imp

#[cfg(all(unix, any(test, feature = "test-hooks")))]
pub use imp::FixedPeerAuth;
#[cfg(unix)]
pub use imp::{
    open_verified_dir, read_bounded_file_in_dir, restore_static_resolv_conf_backup,
    restrict_helper_socket, serve_connection, serve_peer, serve_peer_with_live_pid,
    try_acquire_connection_slot, unlink_file_in_dir, verified_dir_path,
    write_user_owned_file_in_dir, PeerAuth, ProcessCoreRunner, ServerConfig, SocketPeerAuth,
    MANAGED_RESOLV_CONF_MARKER,
};
