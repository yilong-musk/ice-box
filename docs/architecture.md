# ice-box Architecture

ice-box is a local proxy client for macOS, Windows, Linux, and Android. The
desktop apps and the Android app share one React UI. Each native shell manages a
bundled sing-box core; sing-box owns protocol handling and traffic forwarding.
This document describes the system's structure, ownership boundaries, and key
design decisions.

## System structure

```mermaid
flowchart LR
    UI["React UI"] <-->|"Commands and events"| App["Tauri / Rust application"]
    Agent["MCP Agent"] <-->|"stdio bridge"| Mcp["Desktop MCP listener"]
    Mcp <-->|"Shared use cases"| App
    Subs["Subscription sources"] -->|"Fetch and normalize"| Engine["Configuration engine"]
    Engine -->|"Runtime configuration"| App
    App -->|"Start, reload, observe"| Core["sing-box process"]
    App -->|"Configure and restore"| OS["OS traffic capture"]
    OS -->|"Application traffic"| Core
    Core -->|"Forward"| Network["Destination or proxy server"]
```

The diagram is the desktop path. Android runs libbox in the VPN service
process, and the website has no core.

The Rust application is the control plane: it owns user intent, configuration,
and OS integration. sing-box is the data plane: user traffic does not pass
through React or the application's configuration code.

## Clients

| Client | Shell | Core | Capture |
|--------|-------|------|---------|
| macOS, Windows, and Linux | [`apps/desktop`](../apps/desktop) | One sing-box process. TUN starts it through a privileged runner | System proxy or [TUN](tun.md) |
| Android | [`apps/mobile`](../apps/mobile) | libbox inside the VPN service process (`:tunnel`) | Android VPN service |
| Website | [`apps/website`](../apps/website) | None | None. The Live Demo binds a simulated backend to the desktop and phone UIs |

Only the desktop shell (macOS, Windows, and Linux) exposes a real MCP service.
Android neither starts nor renders that control surface; the website Live Demo
renders it with a simulated service. See [`mcp.md`](mcp.md).

The Android application id is `com.yilongmusk.icebox`, and `minSdk` is 34. The
published build is one `arm64-v8a` APK. The phone UI hides desktop ports, the
TUN switch, launch-at-login, the tray, and subscription auto-update. A profile
changes when the user imports or refreshes it. The power button connects or
disconnects the VPN, and the first start asks for the system VPN permission.
The app's own package is excluded from the tunnel, so subscription fetches and
update checks stay direct. The phone Home page also carries the node list, so
exits can be selected and probed without leaving Home. The Apps page lists
installed applications and assigns each one a routing override: follow the
active rules, use the selected proxy, connect directly, or block. These choices
are emitted as sing-box `package_name` rules ahead of the clash-mode rules, so
an explicit per-app choice wins in every routing mode. A window narrower than
768px uses a bottom tab bar; a wider window uses the sidebar, with the same
phone capabilities. Settings checks GitHub Releases, downloads the arm64 APK,
and hands it to the system installer. The same page explains
battery-optimization exemption, strict Private DNS, and always-on VPN.

The sections below describe the desktop shell. Android differences are the
table and the paragraph above.

## Responsibilities

| Component | Responsibility |
|-----------|----------------|
| [React UI](../apps/desktop/src) | Views, user commands, and shared runtime status from IPC events with polling fallback |
| [Tauri application](../apps/desktop/src-tauri/src) | IPC, tray, background workers, updates, and orchestration across core and capture |
| [ice-engine](../crates/ice-engine/src/lib.rs) | Public entry point for subscription normalization and runtime config generation |
| [ice-subscription](../crates/ice-subscription/src/lib.rs) | Fetching, parsing, caching, and managing subscription profiles |
| [ice-config](../crates/ice-config/src/lib.rs) | Local settings, rule overrides, configuration composition, and validation |
| [ice-core](../crates/ice-core/src/lib.rs) | Core process lifecycle, reload, health checks, and Clash API access |
| [ice-proxy-sys](../crates/ice-proxy-sys/src/lib.rs) | Platform system-proxy changes, backup, and restoration |
| [TUN components](tun.md) | Capture, privileged execution, resource ownership, and recovery |
| [ice-types](../crates/ice-types/src/lib.rs) | Shared settings, IPC types, errors, paths, and the core compatibility version |

Dependencies point from the application toward reusable libraries. The
configuration engine combines subscription and config logic without depending
on desktop process or OS capture backends. Core and capture libraries do not
invoke each other; the application coordinates them. Shared types prevent
low-level modules from depending on a higher-level subsystem just to exchange
data.

## Configuration flow

A subscription is fetched and normalized into a profile containing nodes,
groups, routing, and DNS. One subscription is active at a time. The engine
combines that profile with local settings, selections, rule overrides, and
capture intent to produce the runtime configuration. Without a usable profile,
the application can generate a direct-only configuration.

On the desktop, subscription refreshes follow the OS system proxy like any
browser request: while the app's proxy is applied they go through the local
mixed inbound, and when no system proxy is set (including TUN-only mode) they
connect directly. Only explicit HTTP/HTTPS/SOCKS endpoints are followed; PAC
and WPAD scripts and the OS bypass list are not evaluated.

Proxy mode deliberately leaves DNS resolution to the proxy, so the DNS-based
SSRF check only runs on the direct path. Literal private hosts, restricted
names (normalized for a trailing DNS root dot), URL scheme/credential checks,
and the https→http redirect downgrade check still run on every hop.

A proxy sees subscription requests: plain HTTP exposes the full URL, including
any token in the path, to the proxy, while HTTPS exposes only the CONNECT
target. Treat the configured system proxy as trusted for subscription
credentials. When both HTTP and HTTPS endpoints are set, each scheme uses its
matching endpoint and falls back to the other scheme, then SOCKS.

Raw subscriptions, normalized profiles, local preferences, and generated
runtime configuration remain separate. This preserves provider input and user
intent across regeneration. Persistent writes use atomic replacement, with
backups or journals where rollback and recovery require them.

The app owns the outbound tags `direct`, `block`, `dns`, and `proxy`; parsers
rename a subscription outbound that claims one to `name-2`, `name-3`, and so
on. A node tagged `direct` or `block` would otherwise shadow the built-in
outbound, so every `direct` rule — including the reserved TUN bypass rules —
would route through the subscription server. A node tagged `proxy` on a
group-less profile would duplicate the injected selector and fail validation
(`duplicate tag proxy`); the exception is a profile that already has groups
and only one outbound with that tag, where the outbound is the profile's own
group or node, and renaming it would drop favorites and stored selections.
Rule references follow the renamed tag, except `direct` / `block`, which keep
pointing at the app-owned outbound (the fail-safe direction). Sharing a
profile writes the names the profile carries, so a sing-box subscription is
shared from its raw document.

Local preferences include per-group selections (`group-selections.json`), rule
overrides (`rules.json`), and per-subscription node favorites
(`node-favorites.json`). The favorites file is a versioned wrapper keyed by
subscription UUID with an ordered tag list per subscription, newest first,
capped at 500 tags. On read, an unknown file version is treated as empty
rather than parsed with the current schema; writes refuse to replace that file,
so a downgraded build cannot erase newer data. Stale tags stay on disk across
provider refreshes and are hidden until the same tag reappears. A favorite
toggle is a UI preference only: it never regenerates the runtime configuration
or reloads the core.

Provider-reported usage and expiry ride along with the subscription metadata
rather than the profile, in both shapes providers use: the `subscription-userinfo`
counters (used / quota / expiry) and the info entries panels embed in the proxy
list (`Traffic: 10 GB | 100 GB`, or the same counts worded in any of the 16
supported provider languages). Both are stored with
the subscription, so quota is visible without opening the node list. Embedded
entries are matched by label and kept verbatim as provider input. The core
classifies each line (expiry, remaining, used, quota, or other); the UI parses
amounts and dates from that class (and falls back to the header counters for
values an entry leaves out) into one usage / expiry readout, because each panel
words and scales its own entries differently. A fetch that omits the header keeps the last
reported counters, and a conditional refresh may update them without replacing
the cached body.

The generated configuration targets the bundled core's compatibility version.
That version is `third_party/sing-box/VERSION`. Desktop downloads, the Android
libbox build, and `ENGINE_COMPAT_CORE_VERSION` all read it, so a core upgrade
starts there. The project follows each stable sing-box release: update the
version file, `third_party/sing-box/CHECKSUMS.sha256`, and the version written in
the READMEs, `tun.md`, and `NOTICE` (the gates fail on a mismatch), and bump
`.go-version` when that release needs a newer Go. Then review config
generation against that release's schema before shipping it. The client owns
configuration generation; sing-box never fetches subscriptions or interprets
application preferences.

Hysteria2 outbounds that rely on a self-signed or pinned certificate are
generated with `disable_chrome_parrot: true`. sing-box 1.14 parrots Chrome's
QUIC handshake by default, but Chrome does not advertise Ed25519, so an
Ed25519 server certificate would fail the handshake. Share links cannot carry
the certificate key type, so the generated config keeps the pre-1.14 handshake
for the non-standard-certificate nodes; normal CA-issued nodes keep the new
fingerprint.

DNS blocks keep the legacy/modern split valid for the pinned core. Inline
legacy address filters and IP-only rule-set references (`geoip-*` sets, plus
source-format local rule-sets inspected on disk) force legacy mode, so
`query_type` / `ip_version` are stripped from the block; pairing those filters
with `match_response` / `evaluate` / `respond` is rejected with a clear config
error. Source-format sets are read at build time to distinguish a pure
`ip_cidr` filter from a domain-only set, which keeps modern fake-IP rules.
Binary `.srs` sets cannot be inspected: an arbitrarily named one is treated as
domain-only, so a profile using it as an IP filter needs `match_response` to
stay loadable.

## Runtime ownership

Core availability and traffic capture are separate states. A running core can
serve its local Mixed inbound while OS capture is disabled. The runtime capture
controller owns the active backend; persisted settings represent user intent
and do not establish which backend currently owns OS resources. Capture
selection is also independent of Rule / Global / Direct routing policy.

Start, stop, config apply, and recovery are serialized by the application's
orchestration lock. Background workers perform blocking operations while the UI
reads runtime snapshots and receives events. This prevents overlapping
operations from racing to replace the core or restore the same OS state.

### Application services and shell adapters

Shared runtime and use cases live in [`crates/ice-runtime`](../crates/ice-runtime): `AppState`, core/capture lifecycle, settings, subscriptions, node/rule selection, profile caches, log reads, background watchdogs, and the local MCP/control server. Tauri commands marshal IPC arguments and schedule blocking work; tray actions, background workers, and [`crates/ice-cli`](../crates/ice-cli) call the same application services, never Tauri commands. `AppResources` and `AppHost` expose resource paths, post-mutation notifications, and interactive elevation policy. The Tauri implementation (`TauriHost`) lives in `apps/desktop/src-tauri/src/app_host.rs`, outside `ice-runtime`, keeping `ice-runtime` and `ice-cli` completely free of Tauri and GUI toolkit dependencies. The configuration-only scope of `ice-engine` and the existing capture rollback paths are unchanged.

### MCP control surface

The desktop process owns the MCP listener as well as `AppState`. A lightweight
stdio bridge invokes the same executable with `--mcp-stdio`; it forwards
protocol messages to the authenticated loopback listener and exits with the
Agent connection. It never opens the data directory as a second runtime owner
and never starts another core or capture controller.

MCP tool handlers are thin adapters over existing `application` use cases. They
share orchestration locks, validation, filesystem state, and GUI event
broadcasts with Tauri commands. The server is opt-in and disabled by default.
Its endpoint and token are regenerated for each service generation. Android has
no MCP implementation or navigation entry. The browser demo has no MCP
implementation, but it renders the navigation entry and page with simulated
status.

### Runtime reads and diagnostics

`RuntimeReadModel` publishes immutable, monotonically versioned status values.
Short read assemblies serialize separately, then try the orchestration lock;
when a mutation holds it, a reader receives the last committed revision with
`refresh_pending=true`, not a mixture of old settings and new capture state.
The initial view is established before startup recovery. Application mutation
guards publish again after releasing their write lock, including error paths.
The Home power control treats a pending refresh as busy. Frontend requests use
both mutation generations and request sequence numbers, so reversed responses
cannot replace the newest requested status.

Helper IPC, binary drift checks, and system-proxy/elevation probes run on a
separate background worker, never inside status reads. Probe metadata reports
last successful check time, age, staleness, and errors. Results that cross a
mutation are discarded; core generation and settings signatures also identify
outdated samples. Probe freshness is independent of the complete status
revision: a core generation alone is not an application-wide version.

The Home memory card measures only the processes the app owns: the core and
the app's main process. WebView helpers and the privileged helper daemon are
out of scope, so the figure is lower than the whole-app number in Activity
Monitor or Task Manager. macOS reports the physical footprint
(`ri_phys_footprint`, Activity Monitor's "Memory" column), Windows the private
working set, and Linux `VmRSS`; macOS and Windows deliberately avoid a
resident-set figure, which adds shared framework pages. A privileged core's
memory is unreadable from the unelevated app, so the caller falls back to the
app-only figure rather than elevating to read it.

### Background worker lifecycle

`WorkerSupervisor` owns recurring core health, subscription refresh, rule-set
refresh, runtime probe, tray state/speed, and instance-focus workers. Each
retains an independent thread so a slow subscription fetch cannot delay health
reconciliation. Named workers expose liveness and restart counts; panics retry
with a delay.
Condition-variable waits use monotonic deadlines and can interrupt hourly
timers on cancellation. Quit pauses workers during cleanup, resumes them if
cleanup fails, and cancels/joins them within a shared bounded budget on success.
In-flight subscription fetches recheck the pause before applying their results.
Update installation retains its pause through installation and releases it on
failure. Startup one-shot initialization remains separate from recurring work.

### Frontend platform contract

`api/contracts.ts` defines DTOs and `ApiContract` without native dependencies;
`api/format.ts` owns shared error and diagnostic presentation. Views import the
`api/client.ts` facade. Desktop and website composition roots explicitly bind
`@platform/api` and `@platform/windowChrome` to their adapters, instead of
rewriting imports based on the importing file's directory. Both API adapters
must satisfy the same contract. Architecture regression tests guard the service
and UI dependency directions; builds typecheck both platform bindings.

Configuration changes are validated before application. Reload is preferred
where supported, with restart as a fallback; health checks determine success.
Failures attempt to restore the previous configuration and release capture
when service cannot be recovered. OS proxy settings are backed up before
mutation and restored on stop, failure, or session shutdown (on Linux,
`ice-proxy-sys` supports GNOME/GTK `gsettings` — with partial effect on
non-GNOME GTK/Wayland desktops such as XFCE, Sway, and Hyprland, where GTK,
Chromium/Electron, and Firefox honor GSettings while apps reading only
environment variables do not — and KDE Plasma `kreadconfig` / `kwriteconfig`
with KIO D-Bus reload; `session_end_unix.rs` catches `SIGTERM`/`SIGHUP` over a
self-pipe to run the graceful quit path within a bounded deadline, falling back
to `proxy-backup.json` restore and a hard `_exit` watchdog on logout).
Spawning the bundled core — in the
app process and in the elevated core launchers — retries a transiently locked
executable (an in-place update or antivirus scan still holding the freshly
replaced binary) for about seven seconds before surfacing the spawn error
(`core.spawn_failed` in the app process), so the first launch after an update
does not fail on a sharing violation.

Startup reconciles leftover processes and capture state before starting the
core. Recovery itself does not enable capture; restoring the user's saved
service choice is a separate action. A login-item launch (`--autostart`) is a
startup with the window suppressed: `tauri.conf.json` creates the window
hidden, the shell shows it only for a user launch, and a login start that finds
the data-dir lock already held exits without raising the running session. The
login item itself is a per-user OS entry — a LaunchAgent plist on macOS,
`HKCU\...\Run` on Windows, or `${XDG_CONFIG_HOME:-~/.config}/autostart/com.yilong-musk.icebox.desktop`
on Linux (preferring `$APPIMAGE` when verified to be running from its own AppImage mount) — owned by the
shared runtime (`crates/ice-runtime/src/autostart.rs`), rewritten to
the running executable on every launch, and recorded in
`settings.json` (`launch_at_login`) only after the OS write succeeded. The
Settings card is rendered only where the platform can register the entry
(`launch_at_login_supported` in the status snapshot), and a macOS instance
running from the read-only App Translocation mount is refused before anything
is written.
Closing the window leaves the app in the tray, whose menu mirrors the Home
power switch (start / stop the proxy service), exposes the MCP service switch
and a copy action for its client configuration, and carries the routing-mode
selector, the Subscriptions page for switching the active subscription, and the
Nodes page for switching the active exit (one node per strategy group, nested
one level down); all of them call the same application services the window
does. Quitting releases capture before stopping the core. TUN state transitions
and recovery rules are maintained only in [tun.md](tun.md).

### Tray surfaces

The tray has two front ends over one model: the native macOS menu
(`apps/desktop/src-tauri/src/tray.rs`, `tray_delay_view.rs`) and the Windows
custom WebView2 panel (`tray_panel.rs` with
`apps/desktop/src/tray-panel/TrayPanel.tsx` and `tray-panel.css`). Item order,
labels, separators, icons, and delay styling are maintained in strict parity: a
change to menu structure or style on one platform must be applied to the other
in the same change.

The Nodes menu carries a delay test per page (`tray_delay.rs`): the top page
probes every strategy group's current exit, a group page probes its members,
the measured delay lands in the row labels, and closing the menu cancels a run
that is still in flight and drops its results, so reopening shows the plain
labels rather than the last test's numbers. macOS draws that button as a custom
`NSView` on its menu item, because picking a normal item closes the menu and a
close is the cancel gesture; the view takes the whole press itself, and every
press it handles is marked (`ClickInFlight`) so the menu watcher can tell a
close the click brought from a dismissal. The Windows panel reuses the same
menu ids, keeps the panel open while a run streams results, and cancels and
drops them on dismissal.

On macOS the icon also carries a live traffic readout next to it, re-derived
once a second from the same `/traffic` stream the Home chart reads. It is drawn
into one image together with the icon (`tray_speed.rs`), because a status item
centres an image but pins a title to the top of the item, and two lines of the
menu-bar font would not fit either way. The text uses tabular figures in a cell
measured from the widest unit, with the number right-aligned by figure spaces
rather than a leading zero, so the item keeps one width whether the rate is
`0.0` or `99.9 M/s`; a detached stream or a stale tick reads `0.0 B/s` instead
of clearing the text, and the text dims while the proxy service is off — the
power control's state, not the core process, which can run on its own — so
those zeroes read as idle rather than as live traffic. The Settings page picks
what the item shows — icon + readout, icon only, or readout only — through
`tray_display_mode`, which the same watchdog reads once a second; readout-only
always has that text to draw, which is what keeps the item clickable.

On Windows right-clicking the tray icon opens a borderless transparent WebView2
popup (`tray_panel.rs` + `tray-panel.html`) styled to match the macOS tray menu
— including cascading submenus (Proxy Mode, Nodes, Strategy Group members,
Subscriptions), native wheel scrolling, and live inline delay testing — while
left-clicking still raises the main window. The popup keeps a fixed transparent
canvas sized for all three cascading columns and clips the HWND with Win32
`CreateRoundRectRgn` + `CombineRgn` + `SetWindowRgn` strictly to the visible
cards, so unused area stays click-through and submenu expansion never flickers;
`tray_compat.rs` subclasses the tray message window so third-party tray hosts
that fail `Shell_NotifyIconGetRect` fall back to the cursor position.

## Trust boundaries

React issues typed Tauri commands; Rust owns subscription networking, filesystem
access, core control, and privileged operations. IPC errors use shared stable
codes with localized UI messages, keeping presentation separate from failure
classification.

Subscriptions are untrusted input. Fetching applies address and redirect
restrictions, TLS validation, and size limits; parsing and configuration
generation constrain what reaches the core. Desktop subscription fetches
follow the OS system proxy and connect directly when none is set, as described
in [Configuration flow](#configuration-flow); the DNS-based address check runs
only on that direct path.

The Clash control API stays on loopback and requires a per-install `secret`
(`Authorization: Bearer`). Privileged runners authenticate callers
and validate executable/configuration inputs before execution; the shared
[config guard](../crates/ice-config-guard/src/lib.rs) restricts elevated configs
(including DNS server types: filesystem `hosts.path` is not a DoH URL path;
mixed inbound listen/port; `urltest` health-check URLs; `experimental` keys
other than `clash_api` / `cache_file`). User-mode generation drops remote
`rule_set` URLs and disallowed DNS types so the unelevated core has the same
fetch/file surface.

The core never downloads a rule-set. A subscription's `https` remote
rule-set, and a `geoip` / `geosite` code with no local file, is downloaded by
the unprivileged app with the subscription fetcher (same SSRF, redirect,
deadline and size rules). [ice-rule-set](../crates/ice-rule-set/src/lib.rs)
decodes the `.srs` or JSON body into a strict model (fixed matcher fields,
value checks, size limits, no catch-all CIDRs) and re-encodes canonical source
JSON into the data-dir rule-set cache. Generation takes a `download` set from
the cache first and falls back to a bundled copy of the same upstream file; a
legacy `geoip` / `geosite` code takes a local file of the same stem under the
app's `geoip/` directory first and falls back to its cached download. Rules
whose set resolves to neither are dropped. Cached copies are re-checked
(conditional requests) in the background after a subscription update, manual
or automatic, and on a manual rule-set refresh; other passes only download sets
that have no cached copy yet. The config guard runs every local rule-set
through the same sanitizer again before staging it, so an elevated core only
parses JSON the privileged side wrote.
Platform privilege and ownership rules live in [tun.md](tun.md).

The Home card and the tray also expose session-only terminal helpers: they set
the Mixed env for one new process and never touch shell profiles or user
environment. Rust owns both the command text and the clipboard, so a copied
command cannot drift from the env a terminal opened by the app receives; the
one-liner follows the login shell (POSIX `export`, fish `set -gx`) and the
Terminal.app launch passes the vars through `env` and resolves the login shell
in `/bin/sh -c`, so the typed line stays within syntax every login shell accepts
(a fish or csh window cannot abort it) and needs no shell-specific form.
Its do-script line wipes screen and saved lines (`2J`/`3J`, the latter ignored
where unsupported) before it replaces the shell: Terminal types that line into
a shell it has already started, so the login banner and the echoed command
would otherwise stay in the new window.
`mixed_listen` is unvalidated while Allow LAN is on, so the resolved host is
allow-listed (hostname / IPv4 / bracketed IPv6 characters) before it is
embedded in a generated `export` / `set` / AppleScript string, and a denied
macOS Automation consent surfaces as an IPC error instead of a silent no-op.
Both helpers stay available while the proxy service is stopped — the port falls
back to the saved settings so a command can be prepared before starting it —
and they never read or write the user's environment outside the process they
start.

While the core is running and Settings → Inbound → **Probe public exit IP**
(`probe_exit_ip`, default on) is enabled, status assembly may start two
background HTTPS probes to `https://www.cloudflare.com/cdn-cgi/trace`:

- **Exit probe (proxied)**: sent through the local Mixed inbound. The
  response’s public IP populates Home’s landing address, and the `loc` country
  on that same response is drawn as a flag in front of the address and locates
  the exit on the landing globe/map. Keyed by the selected outbound and cached
  for about 30 seconds.
- **Origin probe (direct)**: sent directly (without the local proxy; under TUN
  the reserved `process_name` bypass routes `ice-box` / `ice-box.exe` to
  `direct`) so the expanded landing map can show the user’s own region alongside
  the exit. Cached for about 5 minutes, with exponential backoff on repeated
  failures; if unavailable, the dialog falls back to a local time-zone /
  language guess marked as inferred.

In both responses, `XX` and any value that is not an ISO alpha-2 code are
omitted. Neither probe runs when `probe_exit_ip` is off or the core is stopped.
Turning the setting off is the supported opt-out; the app does not use
plaintext third-party IP lookup fallbacks.

On macOS, Windows, and Linux AppImage installs, app updates run in Rust and
verify signed artifacts before installation. Although `tauri-plugin-updater`
supports `.deb` installs, our `latest.json` manifest currently publishes
`linux-x86_64` and `linux-aarch64` entries pointing to AppImages only, so
in-app installation is restricted to AppImage installs; non-AppImage Linux
installs (such as `.deb` packages) still check GitHub Releases for newer
versions, report `in_app_update_supported: false`, and open the release
download page in the browser. Android downloads the arm64 APK from the same
GitHub release and hands it to the system installer. The APK and `.deb`
packages are release assets and are absent from `latest.json`.
On desktop, installation uses the same capture/core shutdown path as
Quit. Update integrity signing is separate from OS application signing;
artifact production and distribution policy are defined in
[release-process.md](release-process.md).
Every launch on those platforms runs one background check round after the
first UI frame. That
launch round ignores the 24-hour cooldown, so restarting always reaches GitHub.
A successful background GitHub fetch starts the cooldown in
`update-check.json`, which paces the rounds that follow while the app keeps
running. A manual check from Settings reaches GitHub without waiting out that
cooldown and does not rewrite `last_check_at`, so it cannot postpone the next
automatic round. A failure is logged and retried silently with exponential
backoff (sooner if the core becomes Running) through one 15-minute attempt;
that last failure records `last_check_at` and starts the same cooldown.
Retries inside a round, from the launch or an in-session round, do not write
the cooldown.
A newer version is surfaced in two places the window keeps in step: the sidebar
arrow beside the version label and a tray menu prompt carrying the same green
arrow (`set_tray_update_available`). Both point at Settings → App Updates, and
turning automatic checks off clears both.

## Further reading

- [README](../README.md): installation, usage, and local development.
- [CLI](cli.md): cross-platform headless daemon, CLI commands, and Agent automation.
- [TUN](tun.md): capture behavior, platform configuration, privileges, and limits.
- [Testing](testing.md): local/CI coverage and manual acceptance tests.
- [Release process](release-process.md): versioning, signing, packaging, and publication.

Field schemas, command signatures, and implementation details are maintained
with their owning source modules.
