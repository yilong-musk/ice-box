// SPDX-License-Identifier: GPL-3.0-or-later

//! Cross-platform graceful termination signals for the headless daemon.
//!
//! - Unix (macOS and Linux): async-signal-safe self-pipe catching `SIGINT`,
//!   `SIGTERM`, and `SIGHUP` so the main thread wakes immediately and runs the
//!   bounded `request_headless_quit` cleanup.
//! - Windows: `SetConsoleCtrlHandler` catching `CTRL_C_EVENT`,
//!   `CTRL_BREAK_EVENT`, `CTRL_CLOSE_EVENT`, `CTRL_LOGOFF_EVENT`, and
//!   `CTRL_SHUTDOWN_EVENT`, paired with `ice_runtime::session_end::install`.
//!   Close/logoff/shutdown events wait for cleanup completion before returning
//!   because Windows terminates the process as soon as the handler returns.

use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// Handle that blocks until an OS termination signal arrives (or until
/// `trigger()` is called programmatically in tests), and coordinates
/// shutdown completion for platform handlers that terminate the process once
/// their callback returns (Windows console close/logoff/shutdown).
#[derive(Clone)]
pub struct ShutdownSignal {
    triggered: Arc<(Mutex<bool>, Condvar)>,
    done: Arc<(Mutex<bool>, Condvar)>,
}

impl ShutdownSignal {
    pub fn new() -> Self {
        Self {
            triggered: Arc::new((Mutex::new(false), Condvar::new())),
            done: Arc::new((Mutex::new(false), Condvar::new())),
        }
    }

    /// Wake any thread waiting in [`Self::wait`].
    pub fn trigger(&self) {
        let (lock, cvar) = &*self.triggered;
        let mut fired = lock.lock().unwrap_or_else(|e| e.into_inner());
        *fired = true;
        cvar.notify_all();
    }

    pub fn is_triggered(&self) -> bool {
        let (lock, _) = &*self.triggered;
        *lock.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Block until triggered.
    pub fn wait(&self) {
        let (lock, cvar) = &*self.triggered;
        let mut fired = lock.lock().unwrap_or_else(|e| e.into_inner());
        while !*fired {
            fired = cvar.wait(fired).unwrap_or_else(|e| e.into_inner());
        }
    }

    /// Block until triggered or `timeout` elapses. Returns `true` if triggered.
    pub fn wait_timeout(&self, timeout: Duration) -> bool {
        wait_flag_timeout(&self.triggered, timeout)
    }

    /// Signal that graceful daemon shutdown has completed.
    pub fn mark_done(&self) {
        let (lock, cvar) = &*self.done;
        let mut finished = lock.lock().unwrap_or_else(|e| e.into_inner());
        *finished = true;
        cvar.notify_all();
    }

    /// Returns whether the flag was set within `timeout`.
    pub fn wait_done(&self, timeout: Duration) -> bool {
        wait_flag_timeout(&self.done, timeout)
    }
}

fn wait_flag_timeout(pair: &(Mutex<bool>, Condvar), timeout: Duration) -> bool {
    let (lock, cvar) = pair;
    let deadline = Instant::now() + timeout;
    let mut flag = lock.lock().unwrap_or_else(|e| e.into_inner());
    while !*flag {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return false;
        }
        let (next, _) = cvar
            .wait_timeout(flag, remaining)
            .unwrap_or_else(|e| e.into_inner());
        flag = next;
    }
    true
}

impl Default for ShutdownSignal {
    fn default() -> Self {
        Self::new()
    }
}

/// Install OS signal handlers that trigger `signal`. Idempotent per process
/// once installation succeeds.
pub fn install_shutdown_handlers(signal: ShutdownSignal) -> Result<(), String> {
    static INSTALLED: Mutex<bool> = Mutex::new(false);
    let mut installed = INSTALLED.lock().unwrap_or_else(|e| e.into_inner());
    if *installed {
        return Ok(());
    }
    platform::install(signal)?;
    *installed = true;
    Ok(())
}

#[cfg(unix)]
mod platform {
    use super::ShutdownSignal;
    use std::os::fd::RawFd;
    use std::sync::atomic::{AtomicI32, Ordering};

    static PIPE_WR: AtomicI32 = AtomicI32::new(-1);

    /// Pointer to this thread's `errno` slot. Sound to call from a signal
    /// handler: no allocation, no locks, and the slot is thread-local.
    #[cfg(target_os = "linux")]
    unsafe fn errno_ptr() -> *mut libc::c_int {
        // SAFETY: `__errno_location` returns a valid thread-local pointer.
        unsafe { libc::__errno_location() }
    }

    /// See the Linux definition; `__error` is the Darwin name.
    #[cfg(target_os = "macos")]
    unsafe fn errno_ptr() -> *mut libc::c_int {
        // SAFETY: `__error` returns a valid thread-local pointer.
        unsafe { libc::__error() }
    }

    /// Fallback for other Unix hosts: the glibc symbol.
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    unsafe fn errno_ptr() -> *mut libc::c_int {
        // SAFETY: `__errno_location` returns a valid thread-local pointer.
        unsafe { libc::__errno_location() }
    }

    extern "C" fn handle_signal(sig: libc::c_int) {
        // SAFETY: `errno_ptr` returns this thread's errno slot, and reading it
        // is async-signal-safe.
        let saved_errno = unsafe { *errno_ptr() };
        let fd = PIPE_WR.load(Ordering::Relaxed);
        if fd >= 0 {
            let byte = (sig & 0xff) as u8;
            // SAFETY: `fd` is the self-pipe write end kept by `install`, and
            // `byte` is one live local; writing one byte never sleeps.
            unsafe {
                let _ = libc::write(fd, (&byte as *const u8).cast::<libc::c_void>(), 1);
            }
        }
        // SAFETY: `errno_ptr` returns this thread's errno slot, restored to the
        // value saved above.
        unsafe {
            *errno_ptr() = saved_errno;
        }
    }

    fn create_self_pipe() -> Result<(RawFd, RawFd), std::io::Error> {
        let mut fds = [-1 as RawFd; 2];
        // SAFETY: `fds` is a valid 2-element output array for `pipe`.
        if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        for fd in fds {
            // SAFETY: `fd` came from `pipe` above and `F_GETFD` only reads its
            // descriptor flags.
            let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
            // SAFETY: `fd` is still the pipe end and `F_SETFD` only writes its
            // descriptor flags.
            if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC) } != 0
            {
                let err = std::io::Error::last_os_error();
                // SAFETY: both pipe ends are still open here and are closed
                // exactly once before returning.
                unsafe {
                    libc::close(fds[0]);
                    libc::close(fds[1]);
                }
                return Err(err);
            }
        }
        // SAFETY: `fds[1]` is the pipe write end and `F_GETFL` only reads its
        // status flags.
        let flags = unsafe { libc::fcntl(fds[1], libc::F_GETFL) };
        // SAFETY: `fds[1]` is still the pipe write end and `F_SETFL` only
        // writes its status flags.
        if flags < 0 || unsafe { libc::fcntl(fds[1], libc::F_SETFL, flags | libc::O_NONBLOCK) } != 0
        {
            let err = std::io::Error::last_os_error();
            // SAFETY: both pipe ends are still open here and are closed exactly
            // once before returning.
            unsafe {
                libc::close(fds[0]);
                libc::close(fds[1]);
            }
            return Err(err);
        }
        Ok((fds[0], fds[1]))
    }

    fn register_handlers() -> Result<(), std::io::Error> {
        for sig in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
            // SAFETY: `action` is zeroed then filled locally, the handler is
            // async-signal-safe, and `sa_mask` is cleared in place.
            unsafe {
                let mut action: libc::sigaction = std::mem::zeroed();
                action.sa_sigaction = handle_signal as *const () as usize;
                action.sa_flags = libc::SA_RESTART;
                libc::sigemptyset(&mut action.sa_mask);
                if libc::sigaction(sig, &action, std::ptr::null_mut()) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
            }
        }
        Ok(())
    }

    fn reset_handlers_to_default() {
        for sig in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
            // SAFETY: `action` is zeroed then filled locally, and `SIG_DFL` is a
            // valid disposition for `sigaction`.
            unsafe {
                let mut action: libc::sigaction = std::mem::zeroed();
                action.sa_sigaction = libc::SIG_DFL;
                libc::sigemptyset(&mut action.sa_mask);
                let _ = libc::sigaction(sig, &action, std::ptr::null_mut());
            }
        }
    }

    pub fn install(signal: ShutdownSignal) -> Result<(), String> {
        let (read_fd, write_fd) =
            create_self_pipe().map_err(|e| format!("create signal pipe: {e}"))?;
        PIPE_WR.store(write_fd, Ordering::SeqCst);
        if let Err(err) = register_handlers() {
            reset_handlers_to_default();
            PIPE_WR.store(-1, Ordering::SeqCst);
            // SAFETY: both descriptors came from `create_self_pipe` and are
            // closed exactly once on this path.
            unsafe {
                libc::close(read_fd);
                libc::close(write_fd);
            }
            return Err(format!("register signal handlers: {err}"));
        }
        if let Err(err) = std::thread::Builder::new()
            .name("ice-cli-signal".into())
            .spawn(move || {
                let mut buf = [0u8; 1];
                loop {
                    // SAFETY: `read_fd` is this thread's pipe end and `buf` is
                    // one live byte.
                    let n =
                        unsafe { libc::read(read_fd, buf.as_mut_ptr().cast::<libc::c_void>(), 1) };
                    if n > 0 {
                        let sig = i32::from(buf[0]);
                        tracing::info!(signal = sig, "received termination signal");
                        PIPE_WR.store(-1, Ordering::SeqCst);
                        reset_handlers_to_default();
                        signal.trigger();
                        break;
                    }
                    if n == 0 {
                        break;
                    }
                    if std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
                        break;
                    }
                }
                // Intentionally keep `read_fd` and `write_fd` open until
                // process exit so a concurrent signal handler that already
                // loaded `write_fd` before `PIPE_WR.store(-1)` can never write
                // into a reused file descriptor opened during shutdown.
            })
        {
            reset_handlers_to_default();
            PIPE_WR.store(-1, Ordering::SeqCst);
            return Err(format!("spawn signal watcher: {err}"));
        }
        Ok(())
    }
}

#[cfg(windows)]
mod platform {
    use super::ShutdownSignal;
    use std::sync::OnceLock;
    use std::time::Duration;
    use windows_sys::Win32::Foundation::{BOOL, TRUE};
    use windows_sys::Win32::System::Console::{
        SetConsoleCtrlHandler, CTRL_BREAK_EVENT, CTRL_CLOSE_EVENT, CTRL_C_EVENT, CTRL_LOGOFF_EVENT,
        CTRL_SHUTDOWN_EVENT,
    };

    /// Windows allows roughly 5 seconds for `CTRL_CLOSE_EVENT` cleanup before
    /// forcibly terminating the process.
    const CLOSE_CLEANUP_WAIT: Duration = Duration::from_millis(4_500);

    static SIGNAL: OnceLock<ShutdownSignal> = OnceLock::new();

    unsafe extern "system" fn ctrl_handler(ctrl_type: u32) -> BOOL {
        match ctrl_type {
            CTRL_C_EVENT | CTRL_BREAK_EVENT => {
                if let Some(signal) = SIGNAL.get() {
                    signal.trigger();
                }
                TRUE
            }
            CTRL_CLOSE_EVENT | CTRL_LOGOFF_EVENT | CTRL_SHUTDOWN_EVENT => {
                if let Some(signal) = SIGNAL.get() {
                    signal.trigger();
                    let _ = signal.wait_done(CLOSE_CLEANUP_WAIT);
                }
                TRUE
            }
            _ => 0,
        }
    }

    pub fn install(signal: ShutdownSignal) -> Result<(), String> {
        let _ = SIGNAL.set(signal);
        // SAFETY: `ctrl_handler` matches the Win32 `PHANDLER_ROUTINE` contract.
        let ok = unsafe { SetConsoleCtrlHandler(Some(ctrl_handler), TRUE) };
        if ok == 0 {
            return Err(format!(
                "SetConsoleCtrlHandler failed: {}",
                std::io::Error::last_os_error()
            ));
        }
        Ok(())
    }
}
