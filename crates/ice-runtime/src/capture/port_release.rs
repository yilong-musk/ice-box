// SPDX-License-Identifier: GPL-3.0-or-later

//! Make the mixed and Clash API ports bindable before sing-box listens again.
//!
//! One policy for every restart: stop this install's sing-box, name any other
//! holder, and retry only a port that nobody is listening on. Callers must
//! not start the core when [`release_for_restart`] returns an error.

use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use ice_config::{AppError, AppSettings, ErrorCode};
use ice_core::ListenOwner;

const PORT_RELEASE_POLL: Duration = Duration::from_millis(200);
/// No process is listening, but the wildcard bind still fails after the
/// elevated core's connections close. macOS holds that port until
/// `net.inet.tcp.fin_timeout` (60s). The wait ends as soon as the bind works.
const UNOWNED_PORT_WAIT: Duration = Duration::from_secs(60);
/// After this install's listener is signaled, or the helper is asked to stop
/// a root-owned one. The helper's own stop already waits out its reap.
const OWN_LISTENER_WAIT: Duration = Duration::from_secs(2);

struct PortTarget {
    kind: &'static str,
    host: String,
    port: u16,
}

struct PortReleaseBudget {
    poll: Duration,
    unowned: Duration,
    own: Duration,
}

trait PortOps {
    fn bindable(&mut self, host: &str, port: u16) -> bool;
    fn owners_of(&mut self, port: u16) -> Vec<ListenOwner>;
    fn stop(&mut self, pid: u32, image: &str) -> io::Result<()>;
    fn stop_elevated(&mut self) -> Result<(), AppError>;
}

struct LivePorts<E> {
    stop_elevated: E,
}

impl<E> PortOps for LivePorts<E>
where
    E: FnMut() -> Result<(), AppError>,
{
    fn bindable(&mut self, host: &str, port: u16) -> bool {
        ice_core::tcp_bind_available(host, port)
    }

    fn owners_of(&mut self, port: u16) -> Vec<ListenOwner> {
        ice_core::tcp_listen_owners(port)
    }

    fn stop(&mut self, pid: u32, image: &str) -> io::Result<()> {
        ice_core::stop_listen_owner(pid, image)
    }

    fn stop_elevated(&mut self) -> Result<(), AppError> {
        (self.stop_elevated)()
    }
}

impl super::CaptureController {
    /// Free the mixed and Clash API ports before a diagnostic core start.
    ///
    /// Stopping the proxy service while TUN is on does not restart the core,
    /// so the wildcard port can stay unbindable for the kernel close window.
    /// The next start, including after the TUN switch was turned off while the
    /// service was already stopped, waits here instead of failing at once.
    pub(crate) fn release_ports_before_start(
        &self,
        settings: &AppSettings,
        app_binary: &Path,
    ) -> Result<(), AppError> {
        let mut backend = self
            .backend
            .lock()
            .map_err(|_| crate::lock_poisoned("capture backend"))?;
        release_for_restart(settings, app_binary, || {
            backend.stop_elevated_core().map_err(super::map_tun)
        })
    }
}

/// Make the mixed and Clash API ports bindable before sing-box binds them.
///
/// A listener whose image is this install's sing-box is stopped. Any other
/// program fails with its name and pid. A port with no listener is retried
/// until it can be bound. `app_binary` is the user-level core; the elevated
/// copy is included with it.
pub(super) fn release_for_restart(
    settings: &AppSettings,
    app_binary: &Path,
    stop_elevated: impl FnMut() -> Result<(), AppError>,
) -> Result<(), AppError> {
    let own_bins = install_bins(app_binary);
    release_blocked_ports(
        &port_targets(settings),
        &own_bins,
        &mut LivePorts { stop_elevated },
        PortReleaseBudget {
            poll: PORT_RELEASE_POLL,
            unowned: UNOWNED_PORT_WAIT,
            own: OWN_LISTENER_WAIT,
        },
    )
}

fn install_bins(app_binary: &Path) -> Vec<PathBuf> {
    let mut bins = vec![app_binary.to_path_buf()];
    bins.extend(crate::orchestrate::elevated_core_binaries());
    bins
}

fn port_targets(settings: &AppSettings) -> [PortTarget; 2] {
    let mixed_host = if settings.allow_lan {
        "0.0.0.0".to_string()
    } else {
        settings.mixed_listen.clone()
    };
    [
        PortTarget {
            kind: "mixed",
            host: mixed_host,
            port: settings.mixed_port,
        },
        PortTarget {
            kind: "clash API",
            host: settings.clash_api_listen.clone(),
            port: settings.clash_api_port,
        },
    ]
}

fn image_is_ours(image: &str, own_bins: &[PathBuf]) -> bool {
    own_bins
        .iter()
        .any(|bin| ice_core::process_image_string_matches_core(image, bin))
}

fn owner_name(image: &str) -> &str {
    Path::new(image)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(image)
}

fn port_conflict(target: &PortTarget, owner: &ListenOwner, still: bool) -> AppError {
    let state = if still {
        "is still in use"
    } else {
        "is in use"
    };
    AppError::new(
        ErrorCode::CoreSpawnFailed,
        format!(
            "{} port {}:{} {state} by {} (pid {})",
            target.kind,
            target.host,
            target.port,
            owner_name(&owner.image),
            owner.pid
        ),
    )
}

fn release_blocked_ports(
    targets: &[PortTarget],
    own_bins: &[PathBuf],
    ops: &mut impl PortOps,
    budget: PortReleaseBudget,
) -> Result<(), AppError> {
    let mut settle_until: Option<Instant> = None;
    let mut elevated_requested = false;
    let mut unowned_since: Option<Instant> = None;
    let mut logged_unowned = false;

    loop {
        let blocked: Vec<&PortTarget> = targets
            .iter()
            .filter(|target| !ops.bindable(&target.host, target.port))
            .collect();
        if blocked.is_empty() {
            return Ok(());
        }

        let mut rows: Vec<(usize, ListenOwner)> = Vec::new();
        for (index, target) in blocked.iter().enumerate() {
            for owner in ops.owners_of(target.port) {
                if owner.pid == 0 {
                    continue;
                }
                if rows.iter().any(|(_, existing)| existing.pid == owner.pid) {
                    continue;
                }
                rows.push((index, owner));
            }
        }

        if let Some((index, owner)) = rows
            .iter()
            .find(|(_, owner)| !image_is_ours(&owner.image, own_bins))
        {
            return Err(port_conflict(blocked[*index], owner, false));
        }

        if rows.is_empty() {
            settle_until = None;
            if !logged_unowned {
                tracing::info!(
                    port = blocked[0].port,
                    "core port has no listener; waiting for it to become bindable"
                );
                logged_unowned = true;
            }
            let since = unowned_since.get_or_insert_with(Instant::now);
            if since.elapsed() >= budget.unowned {
                let message = format!(
                    "{} port {}:{} could not be bound and no process is listening",
                    blocked[0].kind, blocked[0].host, blocked[0].port
                );
                tracing::warn!("{message}");
                return Err(AppError::new(ErrorCode::CoreSpawnFailed, message));
            }
            std::thread::sleep(budget.poll);
            continue;
        }
        unowned_since = None;

        if let Some(until) = settle_until {
            if Instant::now() >= until {
                let (index, owner) = &rows[0];
                return Err(port_conflict(blocked[*index], owner, true));
            }
            std::thread::sleep(budget.poll);
            continue;
        }

        let mut need_elevated = false;
        for (index, owner) in &rows {
            match ops.stop(owner.pid, &owner.image) {
                Ok(()) => {
                    tracing::info!(
                        pid = owner.pid,
                        port = blocked[*index].port,
                        "stopped leftover sing-box listener"
                    );
                }
                Err(err) if err.kind() == io::ErrorKind::PermissionDenied => {
                    need_elevated = true;
                }
                Err(err) => {
                    return Err(AppError::new(
                        ErrorCode::CoreSpawnFailed,
                        format!(
                            "{} port {}:{} is in use by {} (pid {}): {err}",
                            blocked[*index].kind,
                            blocked[*index].host,
                            blocked[*index].port,
                            owner_name(&owner.image),
                            owner.pid
                        ),
                    ));
                }
            }
        }
        if need_elevated && !elevated_requested {
            tracing::info!("stopping root-owned sing-box listener through the privileged helper");
            ops.stop_elevated()?;
            elevated_requested = true;
        }
        settle_until = Some(Instant::now() + budget.own);
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::rc::Rc;
    use std::slice::from_ref;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Duration;

    type BindFn = Box<dyn Fn(&str, u16) -> bool>;
    type OwnersFn = Box<dyn Fn(u16) -> Vec<ListenOwner>>;
    type StopFn = Box<dyn Fn(u32, &str) -> io::Result<()>>;
    type ElevatedFn = Box<dyn Fn() -> Result<(), AppError>>;

    use super::*;

    struct Fake {
        bindable: BindFn,
        owners_of: OwnersFn,
        stop: StopFn,
        stop_elevated: ElevatedFn,
    }

    impl PortOps for Fake {
        fn bindable(&mut self, host: &str, port: u16) -> bool {
            (self.bindable)(host, port)
        }

        fn owners_of(&mut self, port: u16) -> Vec<ListenOwner> {
            (self.owners_of)(port)
        }

        fn stop(&mut self, pid: u32, image: &str) -> io::Result<()> {
            (self.stop)(pid, image)
        }

        fn stop_elevated(&mut self) -> Result<(), AppError> {
            (self.stop_elevated)()
        }
    }

    fn count() -> Rc<Cell<i32>> {
        Rc::new(Cell::new(0))
    }

    static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

    struct TempBin {
        path: PathBuf,
    }

    impl TempBin {
        fn new() -> Self {
            let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir()
                .join(format!("ice-box-listen-owner-{}-{seq}", std::process::id()));
            std::fs::write(&path, b"x").unwrap();
            Self { path }
        }

        fn image(&self) -> String {
            self.path
                .canonicalize()
                .unwrap()
                .to_string_lossy()
                .into_owned()
        }
    }

    impl Drop for TempBin {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.path);
        }
    }

    fn target(kind: &'static str, host: &str, port: u16) -> PortTarget {
        PortTarget {
            kind,
            host: host.to_string(),
            port,
        }
    }

    fn budget(unowned_ms: u64, own_ms: u64) -> PortReleaseBudget {
        PortReleaseBudget {
            poll: Duration::from_millis(1),
            unowned: Duration::from_millis(unowned_ms),
            own: Duration::from_millis(own_ms),
        }
    }

    #[test]
    fn image_matches_only_the_canonical_path() {
        let bin = TempBin::new();
        let image = bin.image();
        assert!(image_is_ours(&image, from_ref(&bin.path)));
        assert!(!image_is_ours("sing-box", from_ref(&bin.path)));
        assert!(!image_is_ours(&image, &[]));
    }

    #[test]
    fn same_path_matches_when_the_file_is_gone() {
        let bin = TempBin::new();
        let image = bin.path.to_string_lossy().into_owned();
        let bins = vec![bin.path.clone()];
        drop(bin);
        assert!(image_is_ours(&image, &bins));
    }

    #[test]
    fn bindable_ports_skip_the_owner_lookup() {
        let looked = Rc::new(Cell::new(false));
        let looked_in_lookup = Rc::clone(&looked);
        let result = release_blocked_ports(
            &[target("mixed", "0.0.0.0", 17890)],
            &[],
            &mut Fake {
                bindable: Box::new(|_host, _port| true),
                owners_of: Box::new(move |_port| {
                    looked_in_lookup.set(true);
                    Vec::new()
                }),
                stop: Box::new(|_pid, _image| Ok(())),
                stop_elevated: Box::new(|| Ok(())),
            },
            budget(8_000, 2_000),
        );
        assert!(result.is_ok());
        assert!(!looked.get());
    }

    #[test]
    fn foreign_listener_is_named_and_not_signaled() {
        let stopped = count();
        let stopped_in_stop = Rc::clone(&stopped);
        let err = release_blocked_ports(
            &[target("mixed", "0.0.0.0", 17890)],
            &[],
            &mut Fake {
                bindable: Box::new(|_host, _port| false),
                owners_of: Box::new(|_port| {
                    vec![ListenOwner {
                        pid: 77,
                        image: "/no/such/ice-box-holder".to_string(),
                    }]
                }),
                stop: Box::new(move |_pid, _image| {
                    stopped_in_stop.set(stopped_in_stop.get() + 1);
                    Ok(())
                }),
                stop_elevated: Box::new(|| Ok(())),
            },
            budget(8_000, 2_000),
        )
        .unwrap_err();
        assert!(err.is_code(ErrorCode::CoreSpawnFailed));
        assert!(err.message.contains("ice-box-holder"), "{}", err.message);
        assert!(err.message.contains("77"), "{}", err.message);
        assert!(!err.message.contains("still in use"), "{}", err.message);
        assert_eq!(stopped.get(), 0);
    }

    #[test]
    fn command_name_is_not_treated_as_this_install() {
        let bin = TempBin::new();
        let stopped = count();
        let stopped_in_stop = Rc::clone(&stopped);
        let err = release_blocked_ports(
            &[target("mixed", "0.0.0.0", 17890)],
            from_ref(&bin.path),
            &mut Fake {
                bindable: Box::new(|_host, _port| false),
                owners_of: Box::new(|_port| {
                    vec![ListenOwner {
                        pid: 7,
                        image: "sing-box".to_string(),
                    }]
                }),
                stop: Box::new(move |_pid, _image| {
                    stopped_in_stop.set(stopped_in_stop.get() + 1);
                    Ok(())
                }),
                stop_elevated: Box::new(|| Ok(())),
            },
            budget(8_000, 2_000),
        )
        .unwrap_err();
        assert!(err.message.contains("sing-box"), "{}", err.message);
        assert!(err.message.contains("(pid 7)"), "{}", err.message);
        assert_eq!(stopped.get(), 0);
    }

    #[test]
    fn own_listener_is_stopped_before_the_port_is_reused() {
        let bin = TempBin::new();
        let image = bin.image();
        let stopped = count();
        let elevated = count();
        let released = Rc::new(Cell::new(false));
        let stopped_in_stop = Rc::clone(&stopped);
        let elevated_in_stop = Rc::clone(&elevated);
        let released_for_bind = Rc::clone(&released);
        let released_for_stop = Rc::clone(&released);
        let result = release_blocked_ports(
            &[target("mixed", "0.0.0.0", 17890)],
            from_ref(&bin.path),
            &mut Fake {
                bindable: Box::new(move |_host, _port| released_for_bind.get()),
                owners_of: Box::new({
                    let image = image.clone();
                    move |_port| {
                        vec![ListenOwner {
                            pid: 4248,
                            image: image.clone(),
                        }]
                    }
                }),
                stop: Box::new({
                    let image = image.clone();
                    move |pid, seen| {
                        assert_eq!(pid, 4248);
                        assert_eq!(seen, image);
                        stopped_in_stop.set(stopped_in_stop.get() + 1);
                        released_for_stop.set(true);
                        Ok(())
                    }
                }),
                stop_elevated: Box::new(move || {
                    elevated_in_stop.set(elevated_in_stop.get() + 1);
                    Ok(())
                }),
            },
            budget(8_000, 0),
        );
        assert!(result.is_ok(), "{result:?}");
        assert_eq!(stopped.get(), 1);
        assert_eq!(elevated.get(), 0);
    }

    #[test]
    fn unowned_port_is_retried_until_it_binds() {
        let checks = count();
        let stopped = count();
        let checks_in_bind = Rc::clone(&checks);
        let stopped_in_stop = Rc::clone(&stopped);
        let result = release_blocked_ports(
            &[target("mixed", "0.0.0.0", 17890)],
            &[],
            &mut Fake {
                bindable: Box::new(move |_host, _port| {
                    let seen = checks_in_bind.get();
                    checks_in_bind.set(seen + 1);
                    seen >= 1
                }),
                owners_of: Box::new(|_port| Vec::new()),
                stop: Box::new(move |_pid, _image| {
                    stopped_in_stop.set(stopped_in_stop.get() + 1);
                    Ok(())
                }),
                stop_elevated: Box::new(|| Ok(())),
            },
            budget(8_000, 2_000),
        );
        assert!(result.is_ok(), "{result:?}");
        assert_eq!(checks.get(), 2);
        assert_eq!(stopped.get(), 0);
    }

    #[test]
    fn unowned_port_fails_when_nobody_is_listening() {
        let err = release_blocked_ports(
            &[target("mixed", "0.0.0.0", 17890)],
            &[],
            &mut Fake {
                bindable: Box::new(|_host, _port| false),
                owners_of: Box::new(|_port| Vec::new()),
                stop: Box::new(|_pid, _image| Ok(())),
                stop_elevated: Box::new(|| Ok(())),
            },
            budget(0, 2_000),
        )
        .unwrap_err();
        assert!(err.is_code(ErrorCode::CoreSpawnFailed));
        assert!(
            err.message
                .contains("could not be bound and no process is listening"),
            "{}",
            err.message
        );
        assert!(err.message.contains("0.0.0.0:17890"), "{}", err.message);
    }

    #[test]
    fn root_owned_listener_asks_the_helper_once() {
        let bin = TempBin::new();
        let image = bin.image();
        let elevated = count();
        let elevated_in_stop = Rc::clone(&elevated);
        let err = release_blocked_ports(
            &[target("mixed", "0.0.0.0", 17890)],
            from_ref(&bin.path),
            &mut Fake {
                bindable: Box::new(|_host, _port| false),
                owners_of: Box::new({
                    let image = image.clone();
                    move |_port| {
                        vec![ListenOwner {
                            pid: 4248,
                            image: image.clone(),
                        }]
                    }
                }),
                stop: Box::new(|_pid, _image| {
                    Err(io::Error::new(io::ErrorKind::PermissionDenied, "root"))
                }),
                stop_elevated: Box::new(move || {
                    elevated_in_stop.set(elevated_in_stop.get() + 1);
                    Ok(())
                }),
            },
            budget(8_000, 0),
        )
        .unwrap_err();
        assert_eq!(elevated.get(), 1);
        assert!(err.message.contains("still in use"), "{}", err.message);
        assert!(err.message.contains("(pid 4248)"), "{}", err.message);
    }

    #[test]
    fn foreign_port_blocks_stopping_our_other_listener() {
        let bin = TempBin::new();
        let image = bin.image();
        let stopped = count();
        let stopped_in_stop = Rc::clone(&stopped);
        let err = release_blocked_ports(
            &[
                target("mixed", "0.0.0.0", 17890),
                target("clash API", "127.0.0.1", 19090),
            ],
            from_ref(&bin.path),
            &mut Fake {
                bindable: Box::new(|_host, _port| false),
                owners_of: Box::new({
                    let image = image.clone();
                    move |port| {
                        if port == 17890 {
                            vec![ListenOwner {
                                pid: 4248,
                                image: image.clone(),
                            }]
                        } else {
                            vec![ListenOwner {
                                pid: 9,
                                image: "caddy".to_string(),
                            }]
                        }
                    }
                }),
                stop: Box::new(move |_pid, _image| {
                    stopped_in_stop.set(stopped_in_stop.get() + 1);
                    Ok(())
                }),
                stop_elevated: Box::new(|| Ok(())),
            },
            budget(8_000, 2_000),
        )
        .unwrap_err();
        assert!(err.message.contains("clash API"), "{}", err.message);
        assert!(err.message.contains("127.0.0.1:19090"), "{}", err.message);
        assert!(err.message.contains("caddy"), "{}", err.message);
        assert!(err.message.contains("(pid 9)"), "{}", err.message);
        assert_eq!(stopped.get(), 0);
    }
}
