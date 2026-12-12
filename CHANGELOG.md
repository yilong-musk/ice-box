# Changelog

All notable changes to this project are documented in this file.
The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

## [Unreleased]

### Fixed

- TUN DNS no longer treats a handshake, or a forged answer, as a usable
  resolver. The probe keeps a public resolver only when `dns.google` comes
  back as `8.8.8.8` or `8.8.4.4`. DNS-over-TLS is preferred; plain UDP/53
  counts when TLS does not. If none of Cloudflare, Quad9, Google, AdGuard, or
  Mullvad returns a genuine answer, TUN still starts and sends hijacked
  queries through the selected proxy. Proxy server names keep using the
  resolvers that were already configured on the host.
- Enabling TUN, switching back to a diagnostic core, and recovery no longer
  start sing-box while its listen port is still unbindable. A leftover
  listener from this install's sing-box is stopped first. Another program is
  reported by name and pid. A port with no listener is retried until it can
  be bound, for up to the kernel TCP close window (60s). The core is not
  started while that bind still fails. A failed TUN enable still reports the
  original error and skips the diagnostic restart when the port stays blocked.
  Stopping the proxy service while TUN is on, turning the TUN switch off, and
  starting the service again waits for that same port instead of failing
  immediately and requiring a later retry.

## [0.4.4] - 2026-12-08

### Highlights

- Desktop Home lists the busiest live connections and an Allow LAN switch.
  The proxy badge follows the exit probe: green, yellow, or red.
- The phone imports a subscription from a `clash://` or `sing-box://` QR code.
- Switching between system proxy and TUN no longer drops traffic or points
  the OS proxy at a closed port, and quitting waits when TUN cleanup cannot
  be confirmed.
- A helper that does not match the app refreshes through the usual
  authorization dialog. Linux falls back from `pkexec` to `sudo` when no
  polkit agent is available.
- sing-box is 1.14.7. The default TUN address is `172.19.0.1/30`.

### Added

- Desktop Home scrolls the busiest 100 live connections beside the traffic
  chart. Each row is the target, the outbound chain, and the byte counts,
  with rounded stripes. The session total stays the full count.
- Proxy status on desktop Home replaces the current-node row with an Allow
  LAN switch. Saving it waits out the same way as TUN, and the phone Home
  still shows the selected node.
- On the phone, scanning a subscription QR code imports it through the
  existing subscription path. The camera replaces the import dialog. Only
  `clash://` and `sing-box://` links are accepted; desktop import stays URL
  and file.
- The website gives the headless CLI its own section after the downloads,
  with a CLI link in the nav.

### Changed

- The Home proxy badge follows the exit probe: green when an address is
  known, yellow while probing, and red after a miss.
- An installed helper whose core or helper binary does not match the app is
  refreshed through the normal authorization dialog at launch and again when
  TUN is enabled. Linux falls back from `pkexec` to `sudo` when no polkit
  agent is available. Stopping the elevated core requires the session from
  the start that launched it.
- Bundle sing-box 1.14.7. Android libbox builds use `.go-version`
  (1.26.11, the toolchain that release was built with). 1.14.7's `go.mod`
  requires Go 1.26.
- Quitting while TUN is active keeps the app open with a warning when TUN
  cleanup cannot be confirmed, instead of exiting with routes or DNS possibly
  still in place. Retry recovery from Home, then quit again.
- Uninstalling the privileged helper is refused while a TUN session is still
  recorded as outstanding; run recovery first. Installing or updating the
  helper stays allowed so a broken helper can be repaired.
- The default TUN IPv4 address is `172.19.0.1/30`, and TUN routes also exclude
  CGNAT (`100.64.0.0/10`), limited broadcast, IPv6 loopback, and IPv6
  multicast.

### Fixed

- Switching from system proxy to TUN checks TUN availability, recovery state,
  helper version, and DNS-over-TLS reachability before turning the system proxy
  off, so a refused switch no longer leaves traffic uncaptured.
- Switching from TUN back to system proxy restarts the core directly on the
  new ports, so a combined port change no longer points the OS proxy at a port
  nothing listens on.
- A TUN start that fails after the elevated core came up now tears it down and
  restores DNS and routes before reporting the error; an unconfirmed teardown
  blocks TUN until recovery instead of being reported as a retryable error.
- Stopping TUN can no longer stay stuck in "Stopping", and a full disk no
  longer prevents the elevated core from being stopped.
- A TUN journal left by another installation blocks TUN with a recovery
  warning instead of being silently discarded.
- After sing-box exits unexpectedly or the service stops, the app no longer
  keeps reporting the system proxy as active once it was restored, and earlier
  warnings (such as a settings reset) are no longer cleared.
- Changing settings while TUN is active saves them only after TUN comes back
  up with them, so a failed re-apply no longer leaves the new values on disk.
- Status keeps updating during a TUN switch, the TUN switch and helper buttons
  are disabled until it finishes, and only one authorization prompt can be open
  at a time.
- A helper installed or repaired while the app is open is picked up right away,
  including while the system proxy is active or recovery is pending.
- macOS picks the network service for the active interface more reliably
  (including PPP and duplicate hardware ports), keeps DNS changes the user made
  while TUN was on, and always restores DNS even when a service was removed.
- Linux no longer leaves the TUN using the system stub resolver, chooses the
  default interface from the kernel route lookup, and only rewrites a
  `resolv.conf` that the app manages.
- Windows parses localized `route print` output using the console code page,
  breaks ties between equal-prefix default routes by metric, and stops the TUN
  core gracefully before forcing it.
- The Windows system proxy backup frees WinInet strings with the allocator
  that returned them, and a macOS proxy restore falls back to the saved backup
  when the service list cannot be read.

### Security

- Release assets carry Sigstore build-provenance attestations
  (`gh attestation verify <file> --repo yilong-musk/ice-box`).
- The privileged helper checks the caller before reading a request, writes
  files relative to verified directories without following symlinks, and
  keeps its macOS token file `0600`. The Linux systemd unit is sandboxed
  further.
- The runtime config guard rejects case-variant keys, unknown top-level keys,
  and out-of-range ports, and the Clash API must listen on loopback.
- Windows TUN setup runs system tools from `System32` by absolute path,
  refuses reparse points in protected directories, keeps the TUN config and
  cache in an ACL-restricted directory, and uses a per-user stop event.

### Internal

Release pipeline:

- A final release becomes GitHub latest only when its version is at least as
  high as every published final release, so republishing an older draft cannot
  move `/releases/latest` backwards. Updater key rotation is removed; the
  signing key must match the committed public key, and replacing it means
  installed clients have to reinstall.
- Release preflight now refuses a new tag while `CHANGELOG.md` still has
  `[Unreleased]` entries, so a delayed release cannot silently ship unlisted
  changes; an existing tag is exempt so recovery reruns still work.
- `scripts/release.sh` warns when the version section has no non-empty
  `### Highlights`, because the GitHub release body and updater notes then fall
  back to `Fixes and improvements`.
- `release.sh` checks the new version against every local tag and published
  GitHub release before running the full local gate.
- A failed or cancelled `Release` workflow opens or updates a GitHub issue
  with the run, tag/draft state, job results, and recovery steps. A later
  successful run of the same kind closes it. `preflight` failures share one
  issue per tag and `rehearse` failures one rolling issue, instead of one
  issue per run.
- The `Release` workflow takes an optional `sha` input to tag an earlier
  commit on `main`, and its preflight lists the commits that landed after the
  version bump in the job summary, so a delayed release no longer ships them
  unnoticed.
- Manual `Release` runs must be dispatched from `main`; another ref's workflow
  file could otherwise build and publish `main`'s code.
- `preflight` and `rehearse` runs no longer share the `release` concurrency
  group, where a dry run could cancel a queued tag release.
- A `Release` run for a tag that is already published skips the builds and
  only re-verifies the published assets.
- The preflight warns when the `release` environment has no required
  reviewers, the only human check before publication.
- Release builds reuse the Android libbox and Rust caches already populated by
  the main-branch Android release dry run, and `bump-version.sh` refreshes
  `Cargo.lock` with `cargo metadata` instead of compiling the workspace.
- The Android libbox cache key includes `.go-version` and the NDK pin, so a
  Go or NDK bump rebuilds libbox instead of reusing the cached AAR. The three
  workflows share one composite action for it.

CI and supply chain:

- macOS and Windows bundle verification and the Tauri toolset cache live in
  shared scripts and a composite action used by both CI and the release
  workflow, so the two pipelines cannot drift apart.
- Jobs that compile run on pinned images (`macos-26`, `windows-2025`,
  `ubuntu-26.04`, `ubuntu-22.04` for the glibc floor) instead of `*-latest`;
  `scripts/check-runner-pins.sh` enforces it, including jobs that compile
  through a local composite action such as the Linux gate.
- `ci` is the only required check on `main`. It aggregates every CI job,
  including a single `audit` job that installs the pinned, checksum-verified
  `cargo-deny` binary (`scripts/install-cargo-deny.sh`), runs cargo deny and
  the three crate dependency boundaries, and runs npm audit on Node 24's
  bundled npm 11 in sequence. `ci` runs with `if: always() && !cancelled()`,
  so a failed `changes` job still fails it while a cancelled run concludes as
  `cancelled` rather than turning a superseded PR run red. A pull request
  reports 11 checks instead of 22. The `Audit` workflow keeps only its weekly
  and manual runs, through the same composite action.
- Documentation-only pull requests run the Linux gate's frontend half (doc
  version checks, workflow lint, shellcheck, and fixtures) and skip packaging
  and `audit`.
- Website-only pull requests run the Linux gate's frontend half. Packaging and
  the Rust audits stay queued off, and `audit` runs only npm audit for the
  website, only when its manifest or lockfile changed. `ci` accepts exactly
  those skips. A push to `main` still runs the full set.
- `CI` no longer cancels superseded runs on `main`, so every main commit
  keeps the required check result the release preflight reads, and
  `scripts/verify-ci-status.sh` requires GitHub Actions checks to belong to a
  `push` run on `main`.
- Every GitHub Action is pinned to a commit SHA (Dependabot keeps them
  current with a 7-day cooldown, except the branch-pinned
  `dtolnay/rust-toolchain`, which is bumped by hand), no checkout persists
  the token, workflow permissions are least-privilege per job, and every
  workflow job sets `timeout-minutes`.
- Desktop frontend and website installs run `npm ci --ignore-scripts`, so no
  dependency lifecycle script runs in CI, website deploys, or release jobs
  that later receive the signing secrets.
- The gate lints `.github/` with actionlint (including ShellCheck on inline
  scripts) and zizmor.
- The settled-miss exit probe check reads a local cache, so a parallel
  test cannot clear the shared one between assertions.
- Home documentation screenshots look for the Allow LAN switch. The proxy
  status card no longer shows the selected node.

## [0.4.3] - 2026-12-03

### Fixed

- Windows in-app updates now replace the running installation instead of
  installing beside it. v0.4.2 added `bundle.publisher`, which moved the
  `HKCU\Software\<manufacturer>\<productName>` key the NSIS template reads the
  previous install directory from, so it fell back to `%LOCALAPPDATA%` and left
  the 0.4.1 copy in place; the Start Menu shortcut kept launching the old
  version. The installer hooks now adopt the pre-0.4.2 directories, repoint an
  existing shortcut, and drop the superseded copy's uninstaller (which would
  otherwise delete this installation's shared uninstall entry). The updater
  records the running directory before launching the installer.
- The installer hooks define the `NSIS_HOOK_*` macros tauri-bundler expands.
  The `customInstall` / `customUnInstall` names they used were never inserted,
  so the uninstall cleanup (scheduled task, login item, ProgramData tree) had
  never run.
- `scripts/check-nsis-install-identity.sh` freezes the installer identity in
  both gates, and `scripts/verify-nsis-in-place-update.sh` replays a pre-0.4.2
  upgrade in the Windows release build.
- Windows system-proxy mode no longer emits the TUN DNS shape. The public
  DNS-over-TLS pair the TUN path must use was also applied to a system-proxy
  build, which has no TUN peer: any network that filters port 853 then failed
  every node server name lookup while the app itself started cleanly. A
  system-proxy build keeps the OS resolver (`local`), and the config builder
  repairs cached profiles that an older build persisted in the TUN shape (no
  `local`, `final` on a marked or 853 DoT anchor) by restoring the `local`
  server, `final`, and the `domain_resolver` / rule references that pointed at
  the DoT anchor. Only that shape is repaired: a provider resolver on another
  port keeps its own `final`. The built-in IP anchor is removed instead of
  rewritten, so no DoT endpoint survives outside TUN, and the DoT probe now
  runs only for a Windows TUN build.
- The macOS app icon no longer sits on the system's grey plate. macOS 26 and
  later normalize every app icon into its own 1024 px grid (an opaque 824 px
  rounded square inset 100 px, radius 185.4) and set art that does not fill it
  on a grey rounded plate. The bundle shipped the bare switch on a transparent
  canvas, so Finder showed the plate while the app was closed; a runtime
  `setApplicationIconImage` override drew the bare artwork in the Dock while it
  ran, which made the icon change when the app quit. `app-icon.png` is now drawn
  on a white plate in Apple's grid
  (`docs/brand/switch-logo/tools/mac-app-icon.swift`) before `tauri icon`
  generates the set, and the override is gone so the running and closed icons
  come from the same system pipeline.

## [0.4.2] - 2026-12-01

### Highlights

- Setting changes now confirm with the same floating capsule the other pages
  use, instead of a banner that pushed the page around on every autosave.
- Release pages list what changed in the version, with a link to the full
  changelog.

### Added

- Settings ends with a GitHub icon that opens the project page in the system
  browser, on desktop and Android.
- oxlint with architecture boundary rules (no direct `api/tauri` imports in
  shared views, a transport-neutral `contracts.ts`, no user-agent gating in
  views), per-crate `cargo-deny` bans (`deny/headless.toml` keeps Tauri and GUI
  toolkits out of `ice-runtime`/`ice-cli`, `deny/ice-app.toml` keeps Tauri and
  desktop capture crates out of `ice-app`), and shellcheck. All three run in
  the gates and the Audit workflow.
- `ice-codegen` generates `apps/desktop/src/api/errorCodes.ts` and
  `connectionSearchFields.ts` from the Rust sources, and both gates fail when
  the generated files are stale.
- `scripts/cargo-test-lib.sh` fails when a test filter selects no test.

### Changed

- Settings saves and actions (launch at login, TUN switch, helper install, open
  data directory) confirm through the floating capsule toast the other pages
  already use, instead of a banner above the cards that reflowed the page on
  every autosave. A failed settings load keeps its inline alert, because the
  page stays read-only until a reload succeeds.
- Tray menu translations moved to `tray_labels.rs`; an empty label or a
  malformed delay-progress template now fails the build instead of shipping
  blank text.
- `ErrorCode` is declared once through a macro, and duplicate codes fail to
  compile.

### Fixed

- The platform acceptance scripts ran test filters that matched no test, so
  the headless and live proxy/TUN steps passed without running anything. They
  now target the `ice-runtime` tests that hold those scenarios.
- The `ice-runtime` library tests did not compile on macOS and Windows
  (missing `RuntimeOp` import).
- `gate-local.sh --help` printed a hard-coded line range instead of the
  script's header.

### Removed

- The tests that grepped source files for dependency, import, and user-agent
  rules; the static checks above cover them.
- Plan labels (`G9.12`, `CI-2`, `T0 spike`, …) from test names, comments, and
  fixtures; `ice-subscription`'s `tests_g5.rs` is now `tests.rs`.
