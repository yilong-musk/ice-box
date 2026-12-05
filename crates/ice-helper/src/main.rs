// SPDX-License-Identifier: GPL-3.0-or-later

//! Privileged helper daemon entry (`docs/tun.md`).
//!
//! Runs as root under launchd (macOS) or systemd (Linux), binds a Unix socket,
//! authenticates each peer by socket credential and per-installation token, and
//! serves the narrow Start / Stop / Status / SetDns / TruncateCoreLog contract.
//! The core binary, data dir, and pinned SHA-256 come from the installer-owned
//! environment, never from the client. The same binary implements the
//! privileged `install` / `uninstall` modes (`install.rs`), so there is exactly
//! one implementation of the installation logic.
//!
//! The daemon never enables capture itself and never touches routes, adapters,
//! or DNS: sing-box owns the TUN resources. Non-unix builds are a stub.

#[cfg(not(unix))]
fn main() {
    eprintln!("ice-helper is a Unix (macOS/Linux) daemon");
    std::process::exit(1);
}

#[cfg(unix)]
mod unix_main {
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::path::PathBuf;
    use std::process::exit;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    use ice_helper::{
        open_verified_dir, serve_peer_with_live_pid, try_acquire_connection_slot,
        ProcessCoreRunner, ServerConfig, SocketPeerAuth,
    };
    use ice_types::TunError;

    use crate::install::{
        ENV_ALLOWED_UID, ENV_CORE_BIN, ENV_CORE_BIN_SHA256, ENV_CORE_LOG, ENV_DATA_DIR,
        ENV_RESOURCES_DIR, ENV_SOCKET, ENV_TOKEN, ENV_TOKEN_FILE,
    };

    /// Upper bound on concurrently served connections. The socket is
    /// owner-only (`0600` plus a peer-uid check), so other local users cannot
    /// connect; a cap still keeps the authorized user from exhausting daemon
    /// threads (each connection holds a thread only for its read bound).
    const MAX_CONNECTIONS: usize = 16;

    fn env_required(key: &str) -> Result<String, String> {
        std::env::var(key).map_err(|_| format!("missing required env {key}"))
    }

    fn read_token_file(path: &std::path::Path) -> Result<String, String> {
        use std::io::Read;
        use std::os::unix::fs::OpenOptionsExt;
        let file = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)
            .map_err(|e| format!("open token file {}: {e}", path.display()))?;
        let meta = file
            .metadata()
            .map_err(|e| format!("fstat token file {}: {e}", path.display()))?;
        if !meta.is_file() || meta.len() > 256 {
            return Err(format!("invalid token file {}", path.display()));
        }
        let mut raw = String::new();
        (&file)
            .take(257)
            .read_to_string(&mut raw)
            .map_err(|e| format!("read token file {}: {e}", path.display()))?;
        let token = raw.trim().to_string();
        if token.is_empty() {
            return Err(format!("token file {} is empty", path.display()));
        }
        Ok(token)
    }

    fn load_token() -> Result<String, String> {
        if let Ok(token) = std::env::var(ENV_TOKEN) {
            if !token.is_empty() {
                return Ok(token);
            }
        }
        if let Ok(path) = std::env::var(ENV_TOKEN_FILE) {
            return read_token_file(std::path::Path::new(&path));
        }
        Err(format!(
            "missing required env {ENV_TOKEN} or {ENV_TOKEN_FILE}"
        ))
    }

    fn load_config() -> Result<ServerConfig, String> {
        let allowed_uid = match std::env::var(ENV_ALLOWED_UID) {
            Ok(value) => Some(
                value
                    .parse::<u32>()
                    .map_err(|_| format!("{ENV_ALLOWED_UID} is not a uid: {value}"))?,
            ),
            Err(_) => None,
        };
        let token = load_token()?;
        let core_bin = env_required(ENV_CORE_BIN)?;
        let expected_sha256 = env_required(ENV_CORE_BIN_SHA256)?;
        let core_log = env_required(ENV_CORE_LOG)?;
        let data_dir = env_required(ENV_DATA_DIR)?;
        if !PathBuf::from(&core_bin).is_file() {
            return Err(format!("core binary not found: {core_bin}"));
        }
        let data_dir_path = PathBuf::from(&data_dir);
        let verified = open_verified_dir(&data_dir_path, allowed_uid)
            .map_err(|e| format!("verify data dir {data_dir}: {e}"))?;
        let data_dir_canon = ice_helper::verified_dir_path(&verified)
            .map_err(|e| format!("resolve verified data dir {data_dir}: {e}"))?;
        let actual_sha256 = crate::install::sha256_of_file(PathBuf::from(&core_bin).as_path())?;
        if actual_sha256 != expected_sha256 {
            return Err(format!(
                "core binary {} does not match the pinned sha256 (expected {expected_sha256}, got {actual_sha256}); refusing to start",
                core_bin
            ));
        }
        let resources_dir = std::env::var(ENV_RESOURCES_DIR)
            .map(PathBuf::from)
            .unwrap_or_else(|_| {
                PathBuf::from(&core_bin)
                    .parent()
                    .map(PathBuf::from)
                    .unwrap_or_else(|| {
                        PathBuf::from(ice_tun_helper_proto::install_paths::CORE_BIN_DEST_DIR)
                    })
            });
        Ok(ServerConfig {
            token,
            data_dir: data_dir_canon,
            core_bin: PathBuf::from(core_bin),
            core_log: PathBuf::from(core_log),
            allowed_uid,
            protected_run_dir: PathBuf::from(ice_tun_helper_proto::install_paths::CORE_RUN_DIR),
            resources_dir,
        })
    }

    fn serve_peer(
        stream: UnixStream,
        config: &ServerConfig,
        auth: &SocketPeerAuth,
        runner: &std::sync::Mutex<ProcessCoreRunner>,
        live_pid: &std::sync::atomic::AtomicU32,
    ) -> Result<(), TunError> {
        serve_peer_with_live_pid(stream, config, auth, runner, Some(live_pid))
    }

    pub(crate) fn run_daemon() {
        let _ = tracing_subscriber::fmt()
            .with_writer(std::io::stderr)
            .with_ansi(false)
            .try_init();
        let config = match load_config() {
            Ok(config) => config,
            Err(err) => {
                eprintln!("ice-helper: {err}");
                exit(1);
            }
        };

        let socket_path = std::env::var(ENV_SOCKET)
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from(ice_tun_helper_proto::DEFAULT_SOCKET_PATH));
        if socket_path.exists() {
            let _ = std::fs::remove_file(&socket_path);
        }
        // Create the listening socket already restricted (0700/0600) so other
        // local users have no bind-to-chmod race window.
        // SAFETY: `umask` is process-local and runs before spawning worker threads.
        let prev_umask = unsafe { libc::umask(0o077) };
        let listener = UnixListener::bind(&socket_path);
        // SAFETY: restores the original process umask before spawning threads.
        unsafe { libc::umask(prev_umask) };
        let listener = match listener {
            Ok(listener) => listener,
            Err(err) => {
                eprintln!("ice-helper: bind {}: {err}", socket_path.display());
                exit(1);
            }
        };
        if let Err(err) = ice_helper::restrict_helper_socket(&socket_path, config.allowed_uid) {
            eprintln!("ice-helper: restrict {}: {err}", socket_path.display());
            exit(1);
        }
        tracing::info!(
            socket = %socket_path.display(),
            "ice-helper serving (pid {})",
            std::process::id()
        );

        let core_runner = ProcessCoreRunner::new(config.data_dir.clone(), config.core_bin.clone())
            .with_security_context(config.allowed_uid, config.protected_run_dir.clone());
        let live_pid = core_runner.live_pid_handle();
        let runner = Arc::new(Mutex::new(core_runner));
        let active = Arc::new(AtomicUsize::new(0));
        for stream in listener.incoming() {
            match stream {
                Ok(stream) => {
                    if !try_acquire_connection_slot(&active, MAX_CONNECTIONS) {
                        tracing::debug!("connection limit reached; dropping excess connection");
                        continue;
                    }
                    let config = config.clone();
                    let runner = Arc::clone(&runner);
                    let live_pid = Arc::clone(&live_pid);
                    let active = Arc::clone(&active);
                    std::thread::spawn(move || {
                        let auth = SocketPeerAuth;
                        let result = serve_peer(stream, &config, &auth, &runner, &live_pid);
                        active.fetch_sub(1, Ordering::SeqCst);
                        if let Err(err) = result {
                            tracing::debug!(error = %err, "connection failed");
                        }
                    });
                }
                Err(err) => {
                    tracing::error!(error = %err, "accept failed");
                }
            }
        }
    }
}

#[cfg(unix)]
mod install;

#[cfg(unix)]
fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mode = args.get(1).map(String::as_str);
    match mode {
        Some("install") => {
            // install <data-dir> <core-src> <allowed-uid>
            let (data_dir, core_src, allowed_uid) = match (args.get(2), args.get(3), args.get(4)) {
                (Some(dir), Some(core), Some(uid)) => match uid.parse::<u32>() {
                    Ok(uid) => (dir.clone(), core.clone(), uid),
                    Err(_) => {
                        println!(
                            "{}",
                            install::result_line(false, &format!("invalid allowed uid: {uid}"))
                        );
                        std::process::exit(1);
                    }
                },
                _ => {
                    println!(
                        "{}",
                        install::result_line(
                            false,
                            "usage: ice-helper install <data-dir> <core-src> <allowed-uid>"
                        )
                    );
                    std::process::exit(1);
                }
            };
            let result = install::install(
                std::path::Path::new(&data_dir),
                std::path::Path::new(&core_src),
                allowed_uid,
            );
            match result {
                Ok(()) => {
                    println!("{}", install::result_line(true, "helper installed"));
                    std::process::exit(0);
                }
                Err(err) => {
                    println!("{}", install::result_line(false, &err));
                    std::process::exit(1);
                }
            }
        }
        Some("uninstall") => {
            // uninstall <data-dir>
            let Some(data_dir) = args.get(2) else {
                println!(
                    "{}",
                    install::result_line(false, "usage: ice-helper uninstall <data-dir>")
                );
                std::process::exit(1);
            };
            match install::uninstall(std::path::Path::new(data_dir)) {
                Ok(()) => {
                    println!("{}", install::result_line(true, "helper uninstalled"));
                    std::process::exit(0);
                }
                Err(err) => {
                    println!("{}", install::result_line(false, &err));
                    std::process::exit(1);
                }
            }
        }
        _ => unix_main::run_daemon(),
    }
}
