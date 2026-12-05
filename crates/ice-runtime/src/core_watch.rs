// SPDX-License-Identifier: GPL-3.0-or-later

//! Background core health checks: reap exited sing-box and restore capture.

use crate::application::replace_transient_recovery_warning;
use crate::capture::TrafficCapture;
use crate::orchestrate::{current_settings, restore_proxy_after_unexpected_core_exit};
use crate::AppState;
use ice_core::CoreStatus;
use ice_proxy_sys::proxy_backup_indicates_ownership;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

const WATCH_INTERVAL: Duration = Duration::from_secs(2);
const DNS_CHECK_INTERVAL: Duration = Duration::from_secs(30);

/// Reap an unexpectedly exited sing-box child and restore the active capture
/// backend (system proxy via `proxy-backup.json`, or the TUN journal).
///
/// Uses `try_lock` on the orchestrate mutex so start/stop/apply are never blocked by
/// `networksetup` restore or TUN cleanup. Skips when a mutation is in flight (watchdog retries).
pub fn reconcile_unexpected_core_exit(state: &AppState) {
    {
        // Hold one orchestrate guard across reaping and capture teardown so a
        // concurrent start/stop cannot interleave between reap and restore.
        let Ok(_orch) = state.orchestrate.try_lock() else {
            return;
        };
        let (reaped, needs_restore) = {
            let Ok(mut core) = state.core.lock() else {
                return;
            };
            let reaped = core.reap_exited_child(&state.paths.pid());
            let needs_restore = reaped && core.state().status == CoreStatus::Error;
            (reaped, needs_restore)
        };

        if !reaped {
            return;
        }

        state.traffic.set_endpoints(None);

        if needs_restore {
            // TUN capture was claimed: run the controller's idempotent release
            // (journal + Diagnostic config) instead of the proxy-backup path.
            if state.capture.active_backend() == TrafficCapture::Tun {
                let settings = current_settings(&state.paths).unwrap_or_default();
                let warning = {
                    let Ok(mut core) = state.core.lock() else {
                        return;
                    };
                    state
                        .capture
                        .handle_unexpected_core_exit(&mut **core, &settings)
                };
                replace_transient_recovery_warning(state, warning);
            } else {
                let warning = {
                    let Ok(proxy) = state.proxy.lock() else {
                        return;
                    };
                    restore_proxy_after_unexpected_core_exit(&state.paths, proxy.as_ref())
                };
                if let Ok(mut cache) = state.proxy_applied_cache.lock() {
                    *cache = None;
                }
                if warning.is_none()
                    && !proxy_backup_indicates_ownership(&state.paths.proxy_backup())
                {
                    let _ = state.capture.set_inactive_after_proxy_restore();
                }
                replace_transient_recovery_warning(state, warning);
            }
        }
    }
    state.runtime_status.invalidate_probes();
    state.runtime_status.request_refresh();
}

/// While TUN capture is active, self-heal a drifted system DNS after wake /
/// network change: the interface and routes are intact but name resolution is
/// broken (the classic "TUN is on but nothing resolves" after sleep). Uses
/// `try_lock` so a mutation in flight is skipped and retried on the next tick.
fn heal_tun_dns(state: &AppState) -> bool {
    if state.capture.active_backend() != TrafficCapture::Tun {
        return true;
    }
    let Ok(_orch) = state.orchestrate.try_lock() else {
        return false;
    };
    let warning = state.capture.heal_tun_dns();
    if let Ok(mut slot) = state.proxy_recovery_warning.lock() {
        slot.retain(|msg| msg.key != "recover.tunDnsFailed");
        if let Some(msg) = warning {
            slot.push(msg);
        }
    }
    true
}

/// Poll core health for the app lifetime (independent of frontend tab visibility).
pub fn spawn_core_watchdog(state: Arc<AppState>) {
    let workers = state.workers.clone();
    workers.spawn("core-watch", move |cancel| {
        let mut last_dns_check: Option<Instant> = None;
        let mut last_tick = SystemTime::now();
        loop {
            if !cancel.wait(WATCH_INTERVAL) {
                break;
            }
            reconcile_unexpected_core_exit(&state);
            let now = Instant::now();
            let wall_now = SystemTime::now();
            let resumed = wall_now
                .duration_since(last_tick)
                .map_or(true, |gap| gap > WATCH_INTERVAL * 3);
            last_tick = wall_now;
            let requested = state.core_snapshot.take_probe_refresh();
            if resumed || requested {
                last_dns_check = None;
                // Clear the memo before waking the probe worker, which would
                // otherwise re-read the value being discarded.
                if let Ok(mut cache) = state.proxy_applied_cache.lock() {
                    *cache = None;
                }
                if resumed {
                    // The gap may have hidden any network/OS change: drop
                    // cached probes and DoT reachability results.
                    crate::dot_probe::invalidate_cache();
                    state.runtime_status.invalidate_probes();
                } else {
                    // Window activation or a core publish. The last sample
                    // stays served (core generation and settings signature
                    // are checked on read) while a fresh one is taken, so
                    // Home does not flash "unknown" for one probe.
                    state.runtime_status.request_refresh();
                }
            }
            if last_dns_check.is_none_or(|last| now.duration_since(last) >= DNS_CHECK_INTERVAL)
                && heal_tun_dns(&state)
            {
                last_dns_check = Some(now);
            }
            crate::application::cap_oversized_logs(&state);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capture::CaptureController;
    use ice_config::{write_json_atomic, AppPaths};
    use ice_core::{CoreError, CoreHandle, CorePaths, CoreState, CoreStatus, ReloadOutcome};
    use ice_proxy_sys::{ProxyBackup, ProxyBackupFile, ProxyEndpoints, ProxySysError, SystemProxy};
    use std::cell::Cell;
    use std::fs;
    use std::path::Path;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::thread;
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    struct TrackProxy {
        restore_calls: Arc<AtomicUsize>,
    }

    impl SystemProxy for TrackProxy {
        fn backup(&self) -> Result<ProxyBackup, ProxySysError> {
            Ok(ProxyBackup::default())
        }

        fn apply(&self, _endpoints: &ProxyEndpoints) -> Result<(), ProxySysError> {
            Ok(())
        }

        fn restore(&self, _backup: &ProxyBackup) -> Result<(), ProxySysError> {
            self.restore_calls.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    }

    struct MockExitedCore {
        state: CoreState,
        reaped: Cell<bool>,
    }

    impl MockExitedCore {
        fn running() -> Self {
            Self {
                state: CoreState {
                    status: CoreStatus::Running,
                    message: None,
                    inbound_host: Some("127.0.0.1".into()),
                    inbound_port: Some(17890),
                },
                reaped: Cell::new(false),
            }
        }
    }

    impl CoreHandle for MockExitedCore {
        fn state(&self) -> CoreState {
            self.state.clone()
        }

        fn start(&mut self, _: &CorePaths) -> Result<(), CoreError> {
            Err(CoreError::invalid_state("mock"))
        }

        fn stop(&mut self, _: &Path) -> Result<(), CoreError> {
            Ok(())
        }

        fn reload(&mut self, _: &CorePaths) -> Result<ReloadOutcome, CoreError> {
            Err(CoreError::invalid_state("mock"))
        }

        fn needs_proxy_restore(&self) -> bool {
            false
        }

        fn clear_needs_proxy_restore(&mut self) {}

        fn reap_exited_child(&mut self, _: &Path) -> bool {
            if self.reaped.get() {
                return false;
            }
            self.reaped.set(true);
            self.state.status = CoreStatus::Error;
            self.state.message = Some("sing-box exited unexpectedly (code 1)".into());
            self.state.inbound_host = None;
            self.state.inbound_port = None;
            true
        }

        fn adopt_external(&mut self, _pid: u32, _paths: &CorePaths) -> Result<(), CoreError> {
            Err(CoreError::invalid_state("mock adopt unsupported"))
        }

        fn reclaim_orphan_pid(&mut self, _: &Path, _: &[&Path]) -> Result<(), CoreError> {
            Ok(())
        }
    }

    fn temp_state(label: &str, restore_calls: Arc<AtomicUsize>) -> Arc<AppState> {
        let dir = std::env::temp_dir().join(format!(
            "ice-box-core-watch-{label}-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let paths = AppPaths::new(&dir);
        paths.ensure_dirs().unwrap();
        let (core, core_snapshot) = crate::core_snapshot::wrap_core(Box::new(
            MockExitedCore::running(),
        )
            as Box<dyn CoreHandle>);
        Arc::new(AppState {
            paths: paths.clone(),
            core,
            core_snapshot,
            runtime_status: crate::runtime_status::RuntimeReadModel::default(),
            workers: crate::workers::WorkerSupervisor::default(),
            proxy: Mutex::new(Box::new(TrackProxy {
                restore_calls: restore_calls.clone(),
            })),
            orchestrate: Mutex::new(()),
            proxy_recovery_warning: Mutex::new(Vec::new()),
            proxy_applied_cache: Mutex::new(None),
            system_proxy_available: true,
            capabilities: crate::HostCapabilities::headless(),
            shutdown_requested: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            instance_lock: crate::test_instance_lock(&paths),
            traffic: ice_core::TrafficMonitor::new(),
            capture: CaptureController::new(paths.clone(), None),
            profile_cache: Mutex::new(None),
            profile_parse_cache: std::sync::Arc::new(ice_engine::ProfileCache::new()),
            subscription_watchdog_alive: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(
                true,
            )),
            helper_probe_cache: Mutex::new(None),
            tun_task_cache: Mutex::new(None),
            clash_live_mode_cache: Mutex::new(true),
            launch_proxy_restore_attempted: std::sync::Arc::new(
                std::sync::atomic::AtomicBool::new(false),
            ),
            launch_bootstrap_lock: std::sync::Mutex::new(()),
            live_cache: crate::application::LiveCache::default(),
        })
    }

    fn seed_applied_proxy(paths: &AppPaths) {
        let record = ProxyBackupFile {
            applied: true,
            pending_apply: false,
            applied_at: None,
            endpoints: ProxyEndpoints {
                http_host: "127.0.0.1".into(),
                http_port: 17890,
                socks_host: None,
                socks_port: None,
            },
            backup: ProxyBackup::default(),
        };
        write_json_atomic(&paths.proxy_backup(), &record).unwrap();
    }

    #[test]
    fn reconcile_restores_proxy_after_unexpected_exit() {
        let restore_calls = Arc::new(AtomicUsize::new(0));
        let state = temp_state("restore", restore_calls.clone());
        seed_applied_proxy(&state.paths);
        state.capture.set_system_proxy_active().unwrap();
        state
            .proxy_recovery_warning
            .lock()
            .unwrap()
            .push(ice_config::ErrorCode::SettingsReset.ui_message());

        reconcile_unexpected_core_exit(state.as_ref());

        assert_eq!(state.core.lock().unwrap().state().status, CoreStatus::Error);
        assert_eq!(restore_calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            state.capture.active_backend(),
            TrafficCapture::Inactive,
            "capture controller must release SystemProxy after crash restore"
        );
        let backup = ProxyBackupFile::load(&state.paths.proxy_backup()).unwrap();
        assert!(!backup.applied);
        let warnings = state.proxy_recovery_warning.lock().unwrap();
        assert_eq!(warnings.len(), 1, "sticky warning must be preserved");
        assert_eq!(
            warnings[0].key,
            ice_config::ErrorCode::SettingsReset.message_key()
        );

        let _ = fs::remove_dir_all(state.paths.root());
    }

    #[test]
    fn reconcile_skips_when_orchestrate_lock_held() {
        let restore_calls = Arc::new(AtomicUsize::new(0));
        let state = temp_state("skip", restore_calls.clone());
        seed_applied_proxy(&state.paths);

        let state_bg = state.clone();
        let guard = state.orchestrate.lock().unwrap();
        let handle = thread::spawn(move || {
            let t0 = Instant::now();
            reconcile_unexpected_core_exit(state_bg.as_ref());
            t0.elapsed()
        });

        let elapsed = handle.join().expect("join");
        assert!(
            elapsed < Duration::from_millis(50),
            "must not block on orchestrate lock, took {elapsed:?}"
        );
        drop(guard);

        assert_eq!(
            state.core.lock().unwrap().state().status,
            CoreStatus::Running
        );
        assert_eq!(restore_calls.load(Ordering::SeqCst), 0);

        reconcile_unexpected_core_exit(state.as_ref());
        assert_eq!(state.core.lock().unwrap().state().status, CoreStatus::Error);
        assert_eq!(restore_calls.load(Ordering::SeqCst), 1);

        let _ = fs::remove_dir_all(state.paths.root());
    }

    #[test]
    fn cap_oversized_logs_drops_legacy_core_siblings_without_banner() {
        let restore_calls = Arc::new(AtomicUsize::new(0));
        let state = temp_state("cap-logs", restore_calls);
        let core = state.paths.core_log();
        fs::create_dir_all(core.parent().expect("parent")).unwrap();
        fs::write(&core, b"keep").unwrap();
        fs::write(core.with_file_name("sing-box.log.1"), b"old").unwrap();

        crate::application::cap_oversized_logs(state.as_ref());

        assert_eq!(fs::read(&core).unwrap(), b"keep");
        assert!(!core.with_file_name("sing-box.log.1").exists());
        assert!(state.proxy_recovery_warning.lock().unwrap().is_empty());

        let _ = fs::remove_dir_all(state.paths.root());
    }
}
