// SPDX-License-Identifier: GPL-3.0-or-later

//! Windows TUN backend (`docs/tun.md`).
//!
//! Identity is the interface **index** from `netsh`; DNS is observed only,
//! because the adapter's DNS dies with the adapter. Adapter creation needs an
//! Administrator context, which is why the core runs elevated. Compiled on every
//! platform so the logic stays host-free testable.

use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::backend::{
    AppliedTun, PreparedTun, RecoveryOutcome, TunBackend, TunCapability, TunConfig, TunHealth,
};
use crate::coordinator::CoreCoordinator;
use crate::error::{ErrorCode, TunError};
use crate::journal::{steps, CidrRecord, DnsSnapshot, JournalState, RouteRecord, TunJournal};
use crate::routes;

mod netsh_locale;

pub const DEFAULT_WINTUN_NAME: &str = "Wintun";
/// Non-excluded public CIDRs probed to verify Windows auto-route capture
/// (RFC1918, CGNAT, and ULA are in `route_exclude_address`).
pub const WINDOWS_OWNED_ROUTE_PROBES: &[&str] =
    &["1.0.0.0/8", "8.8.8.0/24", "128.0.0.0/1", "2000::/3"];
/// `wintun.h`'s `WINTUN_MAX_ADAPTER_NAME`.
const ADAPTER_NAME_MAX: usize = 128;
/// Bounded wait for the adapter to appear after the elevated core starts.
const INTERFACE_APPEAR_TRIES: u32 = 15;
const INTERFACE_APPEAR_DELAY_MS: u64 = 200;
/// Bounded wait for the adapter to converge to the required addresses and
/// routes after it appears (dual-stack + route locks).
const APPLY_CONVERGE_TRIES: u32 = 15;
const APPLY_CONVERGE_DELAY_MS: u64 = 200;
/// Bounded wait for the adapter to disappear after the core stops.
const INTERFACE_TEARDOWN_TRIES: u32 = 10;
const INTERFACE_TEARDOWN_DELAY_MS: u64 = 200;
/// Wait for a physical adapter to own `0.0.0.0` before starting the core (why:
/// `docs/tun.md`, "Windows").
const DEFAULT_ROUTE_TRIES: u32 = 10;
const DEFAULT_ROUTE_DELAY_MS: u64 = 150;

/// Host state of one interface as reported by the `netsh` probes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowsInterfaceState {
    /// Media is connected (`State` column of `netsh interface show
    /// interface`).
    pub up: bool,
    /// Addresses as CIDRs. IPv4 entries carry the prefix from the
    /// `Subnet Prefix` line; IPv6 entries are bare addresses (netsh does not
    /// report an IPv6 prefix), compared by [`routes::address_key`].
    pub addresses: Vec<String>,
    /// Interface index (identity token) from `netsh interface ipv4 show
    /// interfaces`.
    pub index: Option<u32>,
}

/// How an interface's IPv4 DNS servers were configured.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DnsSource {
    Dhcp,
    Static,
}

/// Per-interface IPv4 DNS state (`netsh interface ipv4 show dnsservers`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InterfaceDns {
    pub name: String,
    pub source: DnsSource,
    pub servers: Vec<String>,
}

/// Host reads the Windows backend needs. Implementations must be read-only:
/// they never mutate the OS. `ProcessWindowsHost` shells out to `netsh` /
/// `route print`; tests inject a fake.
pub trait WindowsHost {
    /// All interface names (`netsh interface ipv4 show interfaces`).
    fn list_interface_names(&self) -> Result<Vec<String>, TunError>;
    /// Parsed state of one interface; `None` when it does not exist.
    fn interface_state(&self, name: &str) -> Result<Option<WindowsInterfaceState>, TunError>;
    /// The interface identity the route table resolves `destination`
    /// through. IPv4 returns the owning interface's IP; IPv6 returns the
    /// owning interface's index as a string. `None` when no route exists.
    fn route_interface(&self, destination: &str) -> Result<Option<String>, TunError>;
    /// Resolve many destinations. The default probes one-by-one; the process
    /// host snapshots `route print` once per address family so apply/verify
    /// do not spawn a full table dump per CIDR.
    fn route_interfaces(&self, destinations: &[&str]) -> Result<Vec<Option<String>>, TunError> {
        destinations
            .iter()
            .map(|destination| self.route_interface(destination))
            .collect()
    }
    /// Per-interface IPv4 DNS servers (`netsh interface ipv4 show
    /// dnsservers`). The TUN adapter appears here with the TUN peers once
    /// sing-box has claimed DNS.
    fn dns_v4_servers(&self) -> Result<Vec<InterfaceDns>, TunError>;
}

/// Host reads via subprocess (`netsh`, `route print`). Read-only.
#[derive(Debug, Default)]
pub struct ProcessWindowsHost;

#[cfg(target_os = "windows")]
fn decode_windows_console_output(bytes: &[u8]) -> String {
    if let Ok(text) = std::str::from_utf8(bytes) {
        return text.to_string();
    }
    decode_oem_bytes(bytes).unwrap_or_else(|| String::from_utf8_lossy(bytes).into_owned())
}

#[cfg(target_os = "windows")]
fn decode_oem_bytes(bytes: &[u8]) -> Option<String> {
    use windows_sys::Win32::Globalization::{GetOEMCP, MultiByteToWideChar};
    if bytes.is_empty() {
        return Some(String::new());
    }
    // SAFETY: `GetOEMCP` takes no arguments and cannot fail.
    let code_page = unsafe { GetOEMCP() };
    // SAFETY: `bytes` outlives the call and a null destination queries required length.
    let needed = unsafe {
        MultiByteToWideChar(
            code_page,
            0,
            bytes.as_ptr(),
            bytes.len() as i32,
            std::ptr::null_mut(),
            0,
        )
    };
    if needed <= 0 {
        return None;
    }
    let mut wide = vec![0u16; needed as usize];
    // SAFETY: `wide` holds `needed` writable UTF-16 code units.
    let n = unsafe {
        MultiByteToWideChar(
            code_page,
            0,
            bytes.as_ptr(),
            bytes.len() as i32,
            wide.as_mut_ptr(),
            needed,
        )
    };
    if n <= 0 {
        return None;
    }
    Some(String::from_utf16_lossy(&wide[..n as usize]))
}

fn run_command(program: &str, args: &[&str]) -> Result<CommandOutput, TunError> {
    #[cfg(target_os = "windows")]
    let mut command = {
        let exe_name = if program.ends_with(".exe") {
            program.to_string()
        } else {
            format!("{program}.exe")
        };
        Command::new(ice_tun_pin::system32_tool(&exe_name))
    };
    #[cfg(not(target_os = "windows"))]
    let mut command = Command::new(program);
    command.args(args);
    #[cfg(target_os = "windows")]
    {
        // CREATE_NO_WINDOW: the netsh probes run from the GUI app; without it
        // every probe flashes a console window (an infinite storm while the
        // recovery watchdog retries).
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    let output = command.output().map_err(|err| {
        TunError::new(
            ErrorCode::TunHealthcheckFailed,
            format!("run {program}: {err}"),
        )
    })?;
    #[cfg(target_os = "windows")]
    let (stdout, stderr) = (
        decode_windows_console_output(&output.stdout),
        decode_windows_console_output(&output.stderr),
    );
    #[cfg(not(target_os = "windows"))]
    let (stdout, stderr) = (
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    );
    Ok(CommandOutput {
        status: output.status.code(),
        stdout,
        stderr,
    })
}

struct CommandOutput {
    status: Option<i32>,
    stdout: String,
    stderr: String,
}

/// Whether a netsh failure output means the named interface does not exist.
/// Only this case lets `interface_state` report the interface as "gone";
/// every other non-zero exit is a probe failure and fails closed, so a
/// transient netsh error can never be misread as a verified missing
/// interface (which would let restore/recovery journal cleanup that never
/// happened). netsh error text is localized; the markers cover the English
/// output the parsers in this module already assume.
fn netsh_interface_missing(stderr: &str, stdout: &str) -> bool {
    let haystack = format!("{stderr}\n{stdout}").to_lowercase();
    [
        "does not exist",
        "not found",
        "cannot be found",
        "is not present",
        "not enabled on this system",
        "not a valid interface",
    ]
    .iter()
    .any(|marker| haystack.contains(marker))
}

/// Whether a failed probe should be read as "the interface is verified
/// gone". The English error markers are locale-dependent — a zh-CN netsh
/// reports `此名称的接口未与路由器一起注册` ("the interface with this name is
/// not registered with the router"), which matches no marker and would fail
/// closed forever. The authoritative, locale-proof cross-check is the
/// `netsh interface ipv4 show interfaces` listing: the interface absent from
/// the listing is verified gone regardless of the error text. `listing` is
/// `None` when the listing probe itself failed → fail closed (not verified
/// gone).
fn probe_means_interface_gone(
    stderr: &str,
    stdout: &str,
    listing: Option<Vec<String>>,
    name: &str,
) -> bool {
    if netsh_interface_missing(stderr, stdout) {
        return true;
    }
    listing.is_some_and(|names| !names.iter().any(|existing| existing == name))
}

fn probe_error(program: &str, out: &CommandOutput) -> TunError {
    let detail = out.stderr.trim();
    let detail = if detail.is_empty() {
        out.stdout.trim()
    } else {
        detail
    };
    TunError::new(
        ErrorCode::TunHealthcheckFailed,
        format!("{program} failed: {detail}"),
    )
}

impl ProcessWindowsHost {
    fn ipv4_interface_listing(&self) -> Result<Vec<Ipv4InterfaceRow>, TunError> {
        let out = run_command("netsh", &["interface", "ipv4", "show", "interfaces"])?;
        if out.status != Some(0) {
            return Err(TunError::new(
                ErrorCode::TunHealthcheckFailed,
                format!(
                    "netsh interface ipv4 show interfaces failed: {}",
                    out.stderr.trim()
                ),
            ));
        }
        Ok(parse_netsh_interface_rows(&out.stdout))
    }
}

impl WindowsHost for ProcessWindowsHost {
    fn list_interface_names(&self) -> Result<Vec<String>, TunError> {
        Ok(self
            .ipv4_interface_listing()?
            .into_iter()
            .map(|row| row.name)
            .collect())
    }

    fn interface_state(&self, name: &str) -> Result<Option<WindowsInterfaceState>, TunError> {
        let listing = self.ipv4_interface_listing()?;
        let Some(row) = listing.into_iter().find(|row| row.name == name) else {
            return Ok(None);
        };

        let v4_out = run_command(
            "netsh",
            &[
                "interface",
                "ipv4",
                "show",
                "addresses",
                &format!("name={name}"),
            ],
        )?;
        let mut addresses = if v4_out.status == Some(0) {
            parse_netsh_ipv4_addresses(&v4_out.stdout, name)
        } else {
            // Re-query the listing after the failed probe so an interface that
            // disappeared mid-probe is verified gone even on localized Windows.
            let fresh_names = self.list_interface_names().ok();
            if probe_means_interface_gone(&v4_out.stderr, &v4_out.stdout, fresh_names, name) {
                return Ok(None);
            }
            return Err(probe_error("netsh interface ipv4 show addresses", &v4_out));
        };

        // IPv6 probe: `netsh interface ipv6` accepts only `interface=` (not
        // `name=`; netsh probe syntax fact, design-note item 8).
        let v6_out = run_command(
            "netsh",
            &[
                "interface",
                "ipv6",
                "show",
                "addresses",
                &format!("interface={name}"),
            ],
        )?;
        if v6_out.status == Some(0) {
            addresses.extend(parse_netsh_ipv6_addresses(&v6_out.stdout, name));
        } else {
            let fresh_names = self.list_interface_names().ok();
            let still_present = fresh_names
                .as_ref()
                .is_some_and(|names| names.iter().any(|existing| existing == name));
            if still_present {
                // An IPv4-only physical NIC (with IPv6 unbound) exits non-zero
                // on `netsh interface ipv6 show addresses`; keep its IPv4 state
                // with empty IPv6 addresses so dual-stack locks see missing IPv6
                // on Wintun while physical NIC discovery still succeeds.
                tracing::debug!(
                    interface = name,
                    "netsh ipv6 show addresses failed for live IPv4 interface; treating IPv6 addresses as empty"
                );
            } else if probe_means_interface_gone(&v6_out.stderr, &v6_out.stdout, fresh_names, name)
            {
                return Ok(None);
            } else {
                return Err(probe_error("netsh interface ipv6 show addresses", &v6_out));
            }
        }

        Ok(Some(WindowsInterfaceState {
            up: row.up,
            addresses,
            index: Some(row.index),
        }))
    }

    fn route_interface(&self, destination: &str) -> Result<Option<String>, TunError> {
        let identities = self.route_interfaces(&[destination])?;
        Ok(identities.into_iter().next().flatten())
    }

    fn route_interfaces(&self, destinations: &[&str]) -> Result<Vec<Option<String>>, TunError> {
        let mut v4_rows: Option<Vec<RoutePrintV4Row>> = None;
        let mut v6_rows: Option<Vec<RoutePrintV6Row>> = None;
        let mut result = Vec::with_capacity(destinations.len());
        for destination in destinations {
            let probe = routes::route_probe_address(destination);
            if probe.contains(':') {
                if v6_rows.is_none() {
                    let out = run_command("route", &["print", "-6"])?;
                    if out.status != Some(0) {
                        return Err(TunError::new(
                            ErrorCode::TunHealthcheckFailed,
                            format!("route print -6 failed: {}", out.stderr.trim()),
                        ));
                    }
                    v6_rows = Some(route_print_v6_rows(&out.stdout));
                }
                result.push(
                    v6_interface_for_probe(v6_rows.as_deref().unwrap_or(&[]), &probe)
                        .map(|index| index.to_string()),
                );
            } else {
                if v4_rows.is_none() {
                    let out = run_command("route", &["print", "-4"])?;
                    if out.status != Some(0) {
                        return Err(TunError::new(
                            ErrorCode::TunHealthcheckFailed,
                            format!("route print -4 failed: {}", out.stderr.trim()),
                        ));
                    }
                    v4_rows = Some(route_print_v4_rows(&out.stdout));
                }
                result.push(v4_interface_for_probe(
                    v4_rows.as_deref().unwrap_or(&[]),
                    &probe,
                ));
            }
        }
        Ok(result)
    }

    fn dns_v4_servers(&self) -> Result<Vec<InterfaceDns>, TunError> {
        let out = run_command("netsh", &["interface", "ipv4", "show", "dnsservers"])?;
        if out.status != Some(0) {
            return Err(TunError::new(
                ErrorCode::TunHealthcheckFailed,
                format!(
                    "netsh interface ipv4 show dnsservers failed: {}",
                    out.stderr.trim()
                ),
            ));
        }
        Ok(parse_netsh_dnsservers(&out.stdout))
    }
}

/// `netsh interface ipv4 show dnsservers` → per-interface IPv4 DNS state.
///
/// The interface boundary is the quoted name (`接口 "以太网" 的配置`,
/// `Configuration for interface "Ethernet"`). Servers are the IPv4 tokens
/// in the block. DHCP versus static is the first exact token on a line;
/// a later line does not relabel it.
/// Interfaces without DNS servers have an empty server list.
pub fn parse_netsh_dnsservers(output: &str) -> Vec<InterfaceDns> {
    let mut result = Vec::new();
    let mut current: Option<InterfaceDns> = None;
    let mut source_set = false;
    for line in output.lines() {
        let name = line.split('"').nth(1).filter(|name| !name.is_empty());
        if let Some(name) = name {
            if let Some(prev) = current.take() {
                result.push(prev);
            }
            current = Some(InterfaceDns {
                name: name.to_string(),
                source: DnsSource::Dhcp,
                servers: Vec::new(),
            });
            source_set = false;
            continue;
        }
        if let Some(entry) = current.as_mut() {
            let trimmed = line.trim();
            if !source_set {
                if let Some(source) = netsh_locale::dns_source_on_line(trimmed) {
                    entry.source = source;
                    source_set = true;
                }
            }
            for word in trimmed.split_whitespace() {
                if word.parse::<std::net::Ipv4Addr>().is_ok() {
                    entry.servers.push(word.to_string());
                }
            }
        }
    }
    if let Some(entry) = current.take() {
        result.push(entry);
    }
    result
}

/// One row of `netsh interface ipv4 show interfaces`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ipv4InterfaceRow {
    pub index: u32,
    pub up: bool,
    pub name: String,
}

/// `netsh interface ipv4 show interfaces` → index, media state, name.
pub fn parse_netsh_interface_rows(output: &str) -> Vec<Ipv4InterfaceRow> {
    let mut result = Vec::new();
    for line in output.lines().skip(2) {
        let tokens: Vec<&str> = line.split_whitespace().collect();
        if tokens.len() < 4 {
            continue;
        }
        let Some(index) = tokens[0].parse::<u32>().ok() else {
            continue;
        };
        // Idx, Met, MTU, then the state phrase, then the name.
        let Some((up, state_len)) = netsh_locale::link_phrase_at(&tokens, 3) else {
            let name = tokens[4..].join(" ");
            if !name.is_empty() {
                result.push(Ipv4InterfaceRow {
                    index,
                    up: false,
                    name,
                });
            }
            continue;
        };
        let name_at = 3 + state_len;
        if name_at >= tokens.len() {
            continue;
        }
        let name = tokens[name_at..].join(" ");
        if !name.is_empty() {
            result.push(Ipv4InterfaceRow { index, up, name });
        }
    }
    result
}

/// `netsh interface ipv4 show interfaces` → `(index, name)` pairs.
pub fn parse_netsh_interfaces(output: &str) -> Vec<(u32, String)> {
    parse_netsh_interface_rows(output)
        .into_iter()
        .map(|row| (row.index, row.name))
        .collect()
}

#[cfg(test)]
fn parse_netsh_interfaces_names(lines: &[String]) -> Vec<(u32, String)> {
    parse_netsh_interface_rows(&format!("\n\n{}", lines.join("\n")))
        .into_iter()
        .map(|row| (row.index, row.name))
        .collect()
}

/// `netsh interface show interface` → `(name, up)` pairs. Handles both the
/// table form (`Admin State | State | Type | Interface Name`) and the
/// single-interface block form (`<name>` on the first line, key/value lines
/// after). Link phrases are exact windows from [`netsh_locale`]. The
/// table-vs-block shapes are told apart by the separator line only the
/// table form carries.
pub fn parse_netsh_interface_show(output: &str) -> Vec<(String, bool)> {
    let lines: Vec<&str> = output
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    let is_separator = |line: &str| line.starts_with("---") || line.starts_with("===");
    if lines.iter().any(|line| is_separator(line)) {
        let mut result = Vec::new();
        for line in lines.iter().skip(1) {
            if is_separator(line) {
                continue;
            }
            let tokens: Vec<&str> = line.split_whitespace().collect();
            if let Some((name, up)) = netsh_locale::interface_show_row(&tokens) {
                result.push((name, up));
            }
        }
        return result;
    }
    // Block form: the first non-empty line is the interface name; a later
    // line with an exact link phrase decides `up`. The name itself is not
    // scanned, so an adapter called "Connected" does not count as a link
    // state. A token that only contains an up word (`未接続`) does not match.
    let mut up = false;
    let mut name: Option<String> = None;
    for line in &lines {
        if name.is_none() {
            name = Some((*line).to_string());
            continue;
        }
        if let Some(is_up) = netsh_locale::line_link_up(line) {
            up = is_up;
        }
    }
    name.map(|name| vec![(name, up)]).unwrap_or_default()
}

/// `netsh interface ipv4 show addresses name="<name>"` → CIDR addresses.
///
/// Locale-proof: the interface boundary is the quoted name (zh-CN:
/// `接口 "以太网" 的配置`, English: `Configuration for interface "Ethernet"`).
/// Both locales lay out the interface IP on the line right before the
/// subnet-prefix line (`IP 地址:` / `IP Address:` then `子网前缀: .../24 (掩码
/// ...)` / `Subnet Prefix: .../24 (mask ...)`), so the interface IP is the
/// bare IPv4 token of the line preceding the CIDR-token line.
pub fn parse_netsh_ipv4_addresses(output: &str, name: &str) -> Vec<String> {
    let mut result = Vec::new();
    let mut in_interface = false;
    let mut last_ip: Option<String> = None;
    for line in output.lines() {
        let line = line.trim();
        if line.contains(&format!("\"{name}\"")) {
            in_interface = true;
            last_ip = None;
            continue;
        }
        if !in_interface {
            continue;
        }
        let tokens: Vec<&str> = line.split_whitespace().collect();
        let cidr = tokens.iter().find_map(|token| {
            let (ip, prefix) = token.split_once('/')?;
            if ip.parse::<std::net::Ipv4Addr>().is_ok() && prefix.parse::<u32>().is_ok() {
                Some((ip.to_string(), prefix.to_string()))
            } else {
                None
            }
        });
        if let Some((_, prefix)) = cidr {
            if let Some(ip) = last_ip.take() {
                result.push(format!("{ip}/{prefix}"));
            }
            continue;
        }
        for token in tokens {
            if !token.contains('/') && token.parse::<std::net::Ipv4Addr>().is_ok() {
                last_ip = Some(token.to_string());
                break;
            }
        }
    }
    result
}

/// `netsh interface ipv6 show addresses interface="<name>"` → bare IPv6
/// addresses (netsh reports no prefix length).
///
/// Locale-proof: the probe is interface-scoped, so every IPv6 token in the
/// output is claimed (zh-CN: `地址 fe80::...%5 参数` — the address precedes
/// the `接口 Luid : 以太网` name line — English: `Address fdfe:dcba:9876::1`).
/// Link-local zone suffixes (`%5`) are stripped.
pub fn parse_netsh_ipv6_addresses(output: &str, _name: &str) -> Vec<String> {
    let mut result = Vec::new();
    for line in output.lines() {
        for token in line.split_whitespace() {
            let bare = token.split('%').next().unwrap_or(token);
            if bare.parse::<std::net::Ipv6Addr>().is_ok() {
                result.push(bare.to_string());
            }
        }
    }
    result
}

/// `route print -4` → for the probe address, the `Interface` column of the
/// most specific matching route (the owning interface's IP).
pub fn parse_route_print_v4(output: &str, probe: &str) -> Option<String> {
    v4_interface_for_probe(&route_print_v4_rows(output), probe)
}

fn v4_interface_for_probe(rows: &[RoutePrintV4Row], probe: &str) -> Option<String> {
    let table: Vec<(String, u32, u32)> = rows
        .iter()
        .map(|row| (row.network.clone(), row.netmask_bits, row.metric))
        .collect();
    let index = routes::longest_prefix_route_with_metric(&table, probe)?;
    Some(rows[index].interface_ip.clone())
}

/// `route print -6` → for the probe address, the `If` column (interface
/// index) of the most specific matching route (ties broken by lowest metric).
pub fn parse_route_print_v6(output: &str, probe: &str) -> Option<u32> {
    v6_interface_for_probe(&route_print_v6_rows(output), probe)
}

fn v6_interface_for_probe(rows: &[RoutePrintV6Row], probe: &str) -> Option<u32> {
    let table: Vec<(String, u32, u32)> = rows
        .iter()
        .map(|row| (row.destination.clone(), row.prefix_bits, row.metric))
        .collect();
    let index = routes::longest_prefix_route_with_metric(&table, probe)?;
    Some(rows[index].if_index)
}

/// One IPv4 route table row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoutePrintV4Row {
    pub network: String,
    pub netmask_bits: u32,
    pub gateway: String,
    pub interface_ip: String,
    pub metric: u32,
}

/// Parse the `Active Routes:` section of `route print -4`.
///
/// Locale-proof: the section markers (`Active Routes:` / `活动路由:`) are
/// localized, so the table is located structurally — the `=====`-delimited
/// blocks; the active table is the first block containing valid rows. Row
/// validity is decided by the dotted netmask token (column 2), and the trailing
/// `(interface_ip, metric)` pair is anchored from the right so multi-word
/// localized `"On-link"` gateways (e.g. `"En vínculo"`, `"На связи"`) parse
/// cleanly.
pub fn route_print_v4_rows(output: &str) -> Vec<RoutePrintV4Row> {
    for block in route_print_blocks(output) {
        let mut rows = Vec::new();
        for line in block {
            let tokens: Vec<&str> = line.split_whitespace().collect();
            if tokens.len() < 5 {
                continue;
            }
            let Some(netmask_bits) = routes::dotted_netmask_to_prefix(tokens[1]) else {
                continue;
            };
            let Ok(metric) = tokens[tokens.len() - 1].parse::<u32>() else {
                continue;
            };
            let interface_ip = tokens[tokens.len() - 2];
            if interface_ip.parse::<std::net::Ipv4Addr>().is_err() {
                continue;
            }
            let gateway = tokens[2..tokens.len() - 2].join(" ");
            rows.push(RoutePrintV4Row {
                network: tokens[0].to_string(),
                netmask_bits,
                gateway,
                interface_ip: interface_ip.to_string(),
                metric,
            });
        }
        if !rows.is_empty() {
            return rows;
        }
    }
    Vec::new()
}

/// One IPv6 route table row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoutePrintV6Row {
    pub if_index: u32,
    pub metric: u32,
    pub destination: String,
    pub prefix_bits: u32,
    pub gateway: String,
}

/// Parse the `Active Routes:` section of `route print -6`.
///
/// Locale-proof like [`route_print_v4_rows`]: the active table is the first
/// `=====`-delimited block containing rows whose first two columns are
/// numeric (interface index, metric). Wrapped rows (destination on one line,
/// gateway on the next — the zh-CN output wraps long destinations) are
/// accepted with an empty gateway: only the interface index matters.
pub fn route_print_v6_rows(output: &str) -> Vec<RoutePrintV6Row> {
    for block in route_print_blocks(output) {
        let mut rows = Vec::new();
        for line in block {
            let tokens: Vec<&str> = line.split_whitespace().collect();
            if tokens.len() < 3 {
                continue;
            }
            let Some(if_index) = tokens[0].parse::<u32>().ok() else {
                continue;
            };
            let Ok(metric) = tokens[1].parse::<u32>() else {
                continue;
            };
            let (destination, prefix_bits) = split_prefix(tokens[2]);
            rows.push(RoutePrintV6Row {
                if_index,
                metric,
                destination,
                prefix_bits,
                gateway: tokens.get(3).unwrap_or(&"").to_string(),
            });
        }
        if !rows.is_empty() {
            return rows;
        }
    }
    Vec::new()
}

fn route_print_blocks(output: &str) -> Vec<Vec<&str>> {
    let mut blocks = Vec::new();
    let mut current = Vec::new();
    for line in output.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("=====") {
            if !current.is_empty() {
                blocks.push(std::mem::take(&mut current));
            }
            continue;
        }
        if !trimmed.is_empty() {
            current.push(trimmed);
        }
    }
    if !current.is_empty() {
        blocks.push(current);
    }
    blocks
}

/// `dest/prefix` → `(dest, prefix_bits)`; `default` → `(::, 0)`.
fn split_prefix(token: &str) -> (String, u32) {
    if token == "default" || token == "::/0" {
        return ("::".to_string(), 0);
    }
    match token.split_once('/') {
        Some((dest, prefix)) => {
            let bits = prefix.parse::<u32>().unwrap_or(0);
            (dest.to_string(), bits)
        }
        None => (token.to_string(), 128),
    }
}

/// Whether `name` is a valid WinTUN adapter name (at most 128 chars, no
/// control characters, no Windows path separators).
fn valid_adapter_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= ADAPTER_NAME_MAX
        && !name.chars().any(|c| {
            c.is_control() || matches!(c, '<' | '>' | '"' | '/' | '\\' | '|' | ':' | '*' | '?')
        })
}

/// Windows NIC names (`Ethernet`, `Wi-Fi`, localized strings) are valid pin
/// targets; leftover Wintun / TAP / loopback adapters are not.
fn windows_outbound_interface_is_safe(name: &str) -> bool {
    crate::plausible_pin_interface_name(name) && !crate::is_tunnel_interface(name)
}

pub struct WindowsTunBackend {
    owner_token: String,
    host: Box<dyn WindowsHost + Send>,
    coordinator: Box<dyn CoreCoordinator + Send>,
    config_path: PathBuf,
    journal_path: Option<PathBuf>,
}

/// Owned resources observed after full convergence.
struct OwnedState {
    addresses: Vec<CidrRecord>,
    routes: Vec<RouteRecord>,
}

impl WindowsTunBackend {
    pub fn new(
        owner_token: impl Into<String>,
        host: Box<dyn WindowsHost + Send>,
        coordinator: Box<dyn CoreCoordinator + Send>,
        config_path: PathBuf,
    ) -> Self {
        Self {
            owner_token: owner_token.into(),
            host,
            coordinator,
            config_path,
            journal_path: None,
        }
    }

    pub fn with_journal(mut self, path: PathBuf) -> Self {
        self.journal_path = Some(path);
        self
    }

    fn journal_record(
        &self,
        step: &str,
        mutate: impl FnOnce(&mut TunJournal),
    ) -> Result<(), TunError> {
        crate::backend::record_journal_step(
            self.journal_path.as_deref(),
            &self.owner_token,
            step,
            mutate,
        )
    }

    /// If stopping the core also fails, ownership is unknowable: fail closed.
    fn rollback_after_apply_failure(&mut self, apply_err: TunError) -> TunError {
        match self.coordinator.stop() {
            Ok(()) => apply_err,
            Err(stop_err) => TunError::new(
                ErrorCode::TunRecoveryRequired,
                format!(
                    "apply failed ({}) and elevated core cleanup was not verified ({})",
                    apply_err.message, stop_err.message
                ),
            ),
        }
    }

    /// Serialized per-interface IPv4 DNS snapshot (JSON, human-readable and
    /// parseable for the compare-before-restore in [`restore`](TunBackend::restore)).
    fn dns_snapshot_string(&self) -> Result<String, TunError> {
        let entries = self.host.dns_v4_servers()?;
        serde_json::to_string(&entries).map_err(|err| {
            TunError::new(
                ErrorCode::TunHealthcheckFailed,
                format!("serialize DNS snapshot: {err}"),
            )
        })
    }

    /// Wait until `0.0.0.0` resolves to a physical NIC. Leftover TUN teardown
    /// can leave Wintun as the default route for a short window; starting the
    /// elevated core in that window makes capture look healthy with no path
    /// off the host.
    fn wait_physical_default_interface(&self) -> Result<String, TunError> {
        let mut last = String::from("no default route");
        for _ in 0..DEFAULT_ROUTE_TRIES {
            match self.inspect_default_interface()? {
                Ok(name) => return Ok(name),
                Err(detail) => last = detail,
            }
            std::thread::sleep(Duration::from_millis(DEFAULT_ROUTE_DELAY_MS));
        }
        Err(TunError::new(
            ErrorCode::TunApplyFailed,
            format!("no physical default route before TUN start ({last})"),
        ))
    }

    fn inspect_default_interface(&self) -> Result<Result<String, String>, TunError> {
        let Some(identity) = self.host.route_interface("0.0.0.0")? else {
            return Ok(Err("no default route".into()));
        };
        let names = self.host.list_interface_names()?;
        for name in names {
            let Some(state) = self.host.interface_state(&name)? else {
                continue;
            };
            let owns = state
                .addresses
                .iter()
                .any(|addr| routes::address_key(addr) == identity);
            if !owns {
                continue;
            }
            if windows_outbound_interface_is_safe(&name) {
                return Ok(Ok(name));
            }
            return Ok(Err(format!("default route still on {name}")));
        }
        Ok(Err(format!(
            "default route identity {identity} is not on a live interface"
        )))
    }

    /// Resolve the adapter name: the requested name when free, else a
    /// deterministic collision probe (`Wintun 2`, `Wintun 3`, ...), else fail
    /// closed. Mirrors the macOS utun fallback probe.
    fn resolve_interface_name(&self, requested: Option<&str>) -> Result<String, TunError> {
        let base = match requested {
            Some(name) => {
                if !valid_adapter_name(name) {
                    return Err(TunError::new(
                        ErrorCode::TunApplyFailed,
                        format!("invalid Windows adapter name: {name}"),
                    ));
                }
                name.to_string()
            }
            None => DEFAULT_WINTUN_NAME.to_string(),
        };
        let existing = self.host.list_interface_names()?;
        if !existing.contains(&base) {
            return Ok(base);
        }
        for suffix in 2..100u32 {
            let candidate = format!("{base} {suffix}");
            if !existing.contains(&candidate) {
                tracing::warn!(
                    base,
                    candidate,
                    "adapter name already in use; probing a numbered variant"
                );
                return Ok(candidate);
            }
        }
        Err(TunError::new(
            ErrorCode::TunApplyFailed,
            format!("no free adapter name derived from {base}"),
        ))
    }

    /// Whether `identity` (IPv4 interface IP or IPv6 index) belongs to this
    /// adapter for `destination`.
    fn identity_is_ours(destination: &str, identity: &str, applied: &AppliedTun) -> bool {
        if routes::route_probe_address(destination).contains(':') {
            return applied.interface_id.as_deref() == Some(identity);
        }
        applied
            .expected_addresses
            .iter()
            .filter(|address| !address.contains(':'))
            .any(|address| routes::address_key(address) == identity)
    }

    /// Owned resources observed after full convergence: the required
    /// addresses and the routes the route table resolves to the adapter.
    fn observe_owned_state(
        &self,
        config: &TunConfig,
        name: &str,
        interface_id: &str,
    ) -> Result<OwnedState, TunError> {
        let expected_addresses = &config.addresses;
        let mut last_diagnostic = String::from("interface not observed");
        for _ in 0..APPLY_CONVERGE_TRIES {
            let state = self.host.interface_state(name)?;
            let missing_addresses = state.as_ref().map_or_else(
                || expected_addresses.to_vec(),
                |interface| {
                    expected_addresses
                        .iter()
                        .filter(|address| {
                            !interface.addresses.iter().any(|actual| {
                                routes::address_key(actual) == routes::address_key(address)
                            })
                        })
                        .cloned()
                        .collect::<Vec<_>>()
                },
            );
            let addresses_ok = state.is_some() && missing_addresses.is_empty();
            let owned_routes = if addresses_ok {
                let expected_v4: Vec<String> = expected_addresses
                    .iter()
                    .filter(|address| !address.contains(':'))
                    .map(|address| routes::address_key(address).to_string())
                    .collect();
                self.observe_owned_routes(name, &expected_v4, interface_id)?
            } else {
                Vec::new()
            };
            if addresses_ok && !owned_routes.is_empty() {
                let owned_addresses = expected_addresses
                    .iter()
                    .map(|cidr| CidrRecord {
                        cidr: cidr.clone(),
                        owned: true,
                    })
                    .collect();
                return Ok(OwnedState {
                    addresses: owned_addresses,
                    routes: owned_routes,
                });
            }
            let interface_summary = state.as_ref().map_or_else(
                || "<missing>".to_string(),
                |interface| format!("up={} addresses={:?}", interface.up, interface.addresses),
            );
            last_diagnostic = format!(
                "{interface_summary}; missing_addresses={missing_addresses:?}; owned_routes={owned_routes:?}"
            );
            std::thread::sleep(Duration::from_millis(APPLY_CONVERGE_DELAY_MS));
        }
        Err(TunError::new(
            ErrorCode::TunHealthcheckFailed,
            format!(
                "interface {name} did not converge to the required addresses and routes within {} ms; last observation: {last_diagnostic}",
                APPLY_CONVERGE_TRIES * APPLY_CONVERGE_DELAY_MS as u32
            ),
        ))
    }

    /// Observe the routes the route table actually resolves to the adapter
    /// after convergence. Probes non-excluded public IPv4/IPv6 destinations;
    /// routes that resolve to this adapter's addresses (v4) or index (v6) are
    /// recorded as owned.
    fn observe_owned_routes(
        &self,
        _name: &str,
        expected_v4: &[String],
        interface_id: &str,
    ) -> Result<Vec<RouteRecord>, TunError> {
        let destinations = WINDOWS_OWNED_ROUTE_PROBES;
        let identities = self.host.route_interfaces(destinations)?;
        let mut owned = Vec::new();
        for (destination, identity) in destinations.iter().copied().zip(identities) {
            let Some(identity) = identity else {
                continue;
            };
            let probe = routes::route_probe_address(destination);
            let is_ours = if probe.contains(':') {
                identity == interface_id
            } else {
                expected_v4.iter().any(|address| address == &identity)
            };
            if is_ours {
                owned.push(RouteRecord {
                    destination: destination.to_string(),
                    gateway: None,
                    metric: 0,
                    owned: true,
                });
            }
        }
        Ok(owned)
    }

    /// Whether any journaled owned route still resolves to the adapter.
    fn owned_routes_remain(&self, applied: &AppliedTun) -> Result<bool, TunError> {
        let destinations: Vec<&str> = applied
            .routes
            .iter()
            .filter(|route| route.owned)
            .map(|route| route.destination.as_str())
            .collect();
        if destinations.is_empty() {
            return Ok(false);
        }
        let identities = self.host.route_interfaces(&destinations)?;
        for (destination, identity) in destinations.into_iter().zip(identities) {
            if let Some(identity) = identity {
                if Self::identity_is_ours(destination, &identity, applied) {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }
}

impl TunBackend for WindowsTunBackend {
    fn capability(&self) -> TunCapability {
        TunCapability {
            supported: true,
            reason: None,
            ipv4: true,
            ipv6: true,
            // Locked by the host spike (`docs/tun.md`): sing-box sets the
            // TUN adapter's DNS to the TUN peers, so the backend journals
            // dns_before / dns_after and verifies the adapter still owns DNS.
            dns_hijack: true,
        }
    }

    fn prepare(&self, config: &TunConfig) -> Result<PreparedTun, TunError> {
        if config.addresses.is_empty() {
            return Err(TunError::new(
                ErrorCode::TunApplyFailed,
                "tun config requires at least one address",
            ));
        }
        // Dual-stack requirement (`docs/tun.md`): an IPv4-only tun silently leaks
        // IPv6; IPv4 itself is mandatory.
        if !routes::has_v4(&config.addresses) {
            return Err(TunError::new(
                ErrorCode::TunApplyFailed,
                "tun config must include an IPv4 address (IPv4 is mandatory)",
            ));
        }
        if !routes::has_v6(&config.addresses) {
            return Err(TunError::new(
                ErrorCode::TunApplyFailed,
                "tun config must include an IPv6 address (dual-stack lock: an IPv4-only tun silently leaks IPv6)",
            ));
        }
        for cidr in &config.addresses {
            validate_cidr(cidr, cidr.contains(':'))?;
        }
        if !(1280..=9000).contains(&config.mtu) {
            return Err(TunError::new(
                ErrorCode::TunApplyFailed,
                format!("tun mtu must be in 1280..=9000, got {}", config.mtu),
            ));
        }
        let interface_name = self.resolve_interface_name(config.interface_name.as_deref())?;
        Ok(PreparedTun {
            config: TunConfig {
                interface_name: Some(interface_name),
                ..config.clone()
            },
        })
    }

    fn apply(&mut self, prepared: &PreparedTun) -> Result<AppliedTun, TunError> {
        let config = &prepared.config;
        let Some(name) = config.interface_name.as_deref() else {
            return Err(TunError::new(
                ErrorCode::TunApplyFailed,
                "prepare must resolve the interface name before apply",
            ));
        };
        let expected_addresses = config.addresses.clone();

        // DNS ownership (locked by the spike): snapshot the per-interface
        // IPv4 DNS before the core starts; after convergence the TUN adapter
        // carries the TUN peers. The journal stores both snapshots so restore
        // can compare-before-restore and verify can prove the adapter still
        // owns DNS. Read-only; the backend never mutates DNS itself.
        let dns_before = Some(DnsSnapshot {
            platform_snapshot: self.dns_snapshot_string()?,
        });

        // Snapshot the physical default NIC *before* auto_route. Launch restore
        // often follows leftover TUN teardown: the route table may still list
        // Wintun as default, and `auto_detect_interface` would then bind
        // Direct / proxy dials to that dying tunnel.
        let default_iface = self.wait_physical_default_interface()?;
        crate::pin_outbound_interface(&self.config_path, &default_iface)?;

        // Mutation boundary: the elevated core starts and sing-box creates
        // the adapter, assigns addresses, and installs routes in one go.
        let core_pid = self.coordinator.start_with_config(&self.config_path)?;
        // Bounded wait for the adapter to appear. Listing is one netsh per
        // try; full address/route probes wait until the name exists.
        let mut appeared = false;
        for _ in 0..INTERFACE_APPEAR_TRIES {
            match self.host.list_interface_names() {
                Ok(names) if names.iter().any(|existing| existing == name) => {
                    appeared = true;
                    break;
                }
                Ok(_) => {}
                Err(err) => {
                    return Err(self.rollback_after_apply_failure(err));
                }
            }
            std::thread::sleep(Duration::from_millis(INTERFACE_APPEAR_DELAY_MS));
        }
        if !appeared {
            return Err(self.rollback_after_apply_failure(TunError::new(
                ErrorCode::TunHealthcheckFailed,
                format!(
                    "core started but interface {name} is not present after {} ms",
                    INTERFACE_APPEAR_TRIES * INTERFACE_APPEAR_DELAY_MS as u32
                ),
            )));
        }
        let interface = match self.host.interface_state(name) {
            Ok(Some(interface)) => interface,
            Ok(None) => {
                return Err(self.rollback_after_apply_failure(TunError::new(
                    ErrorCode::TunHealthcheckFailed,
                    format!("core started but interface {name} vanished after it appeared"),
                )));
            }
            Err(err) => {
                return Err(self.rollback_after_apply_failure(err));
            }
        };
        let interface_id = interface.index.map(|index| index.to_string());

        // Journal INTERFACE_CREATED; a failed journal write rolls the
        // mutation back (stop the core).
        if let Err(err) = self.journal_record(steps::INTERFACE_CREATED, |journal| {
            journal.interface_name = Some(name.to_string());
            journal.interface_id = interface_id.clone();
            journal.expected_addresses = expected_addresses.clone();
        }) {
            return Err(self.rollback_after_apply_failure(err));
        }

        // Dual-stack + route locks at apply time.
        let observed =
            match self.observe_owned_state(config, name, interface_id.as_deref().unwrap_or("")) {
                Ok(observed) => observed,
                Err(err) => {
                    return Err(self.rollback_after_apply_failure(err));
                }
            };

        if let Err(err) = self.journal_record(steps::ADDRESSES_ASSIGNED, |journal| {
            journal.addresses = observed.addresses.clone();
        }) {
            return Err(self.rollback_after_apply_failure(err));
        }

        if let Err(err) = self.journal_record(steps::ROUTES_ADDED, |journal| {
            journal.routes = observed.routes.clone();
            journal.expected_routes = observed
                .routes
                .iter()
                .map(|r| r.destination.clone())
                .collect();
        }) {
            return Err(self.rollback_after_apply_failure(err));
        }

        // The adapter now owns DNS (sing-box set the peers); snapshot it and
        // journal both snapshots. A probe failure rolls the apply back.
        let dns_after = match self.dns_snapshot_string() {
            Ok(snapshot) => Some(DnsSnapshot {
                platform_snapshot: snapshot,
            }),
            Err(err) => return Err(self.rollback_after_apply_failure(err)),
        };
        if let Err(err) = self.journal_record(steps::DNS_APPLIED, |journal| {
            journal.dns_before = dns_before.clone();
            journal.dns_after = dns_after.clone();
        }) {
            return Err(self.rollback_after_apply_failure(err));
        }

        let owned_routes = observed.routes.clone();
        Ok(AppliedTun {
            interface_name: Some(name.to_string()),
            interface_id,
            addresses: observed.addresses,
            routes: owned_routes.clone(),
            expected_addresses,
            expected_routes: owned_routes.iter().map(|r| r.destination.clone()).collect(),
            dns_before,
            dns_after,
            core_pid: Some(core_pid),
        })
    }

    fn verify(&self, applied: &AppliedTun) -> Result<TunHealth, TunError> {
        let name = applied.interface_name.as_deref();
        let Some(name) = name else {
            return Ok(TunHealth {
                interface_up: false,
                addresses_present: false,
                routes_owned: false,
                dns_consistent: true,
                control_path_reachable: true,
                nothing_owned: true,
            });
        };
        let expected_id = applied.interface_id.as_deref();
        let state = self.host.interface_state(name)?;
        // Identity lock: exact name AND interface index must match the journal.
        let id_matches = expected_id.is_some_and(|id| {
            state
                .as_ref()
                .and_then(|state| state.index.map(|index| index.to_string()))
                .as_deref()
                == Some(id)
        });
        let interface_up = state.as_ref().is_some_and(|state| state.up && id_matches);
        if !interface_up {
            tracing::warn!(
                name,
                expected_id = ?expected_id,
                observed = ?state,
                "tun verify: interface up/id lock failed"
            );
        }
        // Exact-address lock: every address the config *required* must still
        // be on the interface (compared by bare address; netsh IPv6 entries
        // carry no prefix).
        let addresses_present = state.as_ref().is_some_and(|state| {
            applied.expected_addresses.iter().all(|address| {
                state
                    .addresses
                    .iter()
                    .any(|actual| routes::address_key(actual) == routes::address_key(address))
            })
        });
        // Full-route lock + control path: one `route print` snapshot per family.
        let mut destinations: Vec<&str> =
            applied.expected_routes.iter().map(String::as_str).collect();
        destinations.push("127.0.0.1");
        let mut identities = self.host.route_interfaces(&destinations)?;
        let control_path = identities.pop().flatten();
        let mut routes_owned = true;
        for (destination, identity) in applied.expected_routes.iter().zip(identities.iter()) {
            match identity {
                Some(identity) if Self::identity_is_ours(destination, identity, applied) => {}
                _ => {
                    routes_owned = false;
                    break;
                }
            }
        }
        let control_path_reachable = control_path.as_deref().is_some_and(|identity| {
            applied
                .expected_addresses
                .iter()
                .filter(|address| !address.contains(':'))
                .all(|address| routes::address_key(address) != identity)
        });
        let interface_gone = state.is_none();
        // Reuse the single `route_interfaces` snapshot above when `applied.routes`
        // is already covered by `applied.expected_routes` (or when `interface_gone`
        // is false, where `nothing_owned` is already false).
        let owned_routes_remain = if !interface_gone {
            true
        } else {
            let owned_dests: Vec<&str> = applied
                .routes
                .iter()
                .filter(|r| r.owned)
                .map(|r| r.destination.as_str())
                .collect();
            if owned_dests.is_empty() {
                false
            } else if owned_dests
                .iter()
                .all(|d| applied.expected_routes.iter().any(|e| e == d))
            {
                applied
                    .expected_routes
                    .iter()
                    .zip(identities.iter())
                    .any(|(dest, id)| {
                        owned_dests.contains(&dest.as_str())
                            && id
                                .as_deref()
                                .is_some_and(|ident| Self::identity_is_ours(dest, ident, applied))
                    })
            } else {
                self.owned_routes_remain(applied)?
            }
        };
        let nothing_owned = interface_gone && !owned_routes_remain;
        // DNS lock: nothing changed since apply AND the TUN adapter still
        // carries DNS servers (the peers). A probe failure fails closed.
        let dns_consistent = match &applied.dns_after {
            Some(after) => {
                let current = self.host.dns_v4_servers()?;
                let tun_has_dns = current
                    .iter()
                    .any(|entry| entry.name == name && !entry.servers.is_empty());
                let snapshot = serde_json::to_string(&current).unwrap_or_default();
                if snapshot != after.platform_snapshot {
                    tracing::debug!(
                        interface = name,
                        current = %snapshot,
                        after = %after.platform_snapshot,
                        "tun verify: dns snapshot drifted since apply"
                    );
                }
                snapshot == after.platform_snapshot && tun_has_dns
            }
            None => true,
        };
        Ok(TunHealth {
            interface_up,
            addresses_present,
            routes_owned,
            dns_consistent,
            control_path_reachable,
            nothing_owned,
        })
    }

    fn restore(&mut self, applied: &AppliedTun) -> Result<(), TunError> {
        self.journal_record(steps::RESTORE_STARTED, |_| {})?;

        // Release: stop the core; sing-box removes its routes and the adapter
        // on a graceful stop (`docs/tun.md`). A stranded `strict_route` WFP
        // filter set black-holes host TCP, so `coordinator.stop` is
        // graceful-first. If the adapter survives, this backend fails closed
        // into recovery_required.
        self.coordinator.stop().map_err(|err| {
            TunError::new(
                err.code,
                format!("stop core during restore: {}", err.message),
            )
        })?;

        let name = applied.interface_name.as_deref();
        let mut interface_gone = false;
        for _ in 0..INTERFACE_TEARDOWN_TRIES {
            let state = match name {
                Some(name) => self.host.interface_state(name)?,
                None => None,
            };
            if state.is_none() {
                interface_gone = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(
                INTERFACE_TEARDOWN_DELAY_MS,
            ));
        }
        if !interface_gone {
            return Err(TunError::new(
                ErrorCode::TunRecoveryRequired,
                format!(
                    "interface {} still present after core stop; removal needs the privileged helper path",
                    name.unwrap_or("<unknown>")
                ),
            ));
        }
        if self.owned_routes_remain(applied)? {
            return Err(TunError::new(
                ErrorCode::TunRecoveryRequired,
                format!("owned routes still resolve to {name:?} after core stop"),
            ));
        }

        // DNS compare-before-restore: the TUN adapter (and its DNS) died with
        // the core above, so the remaining interfaces must match the
        // pre-start snapshot. A third-party DNS change during the session is
        // preserved — the backend never mutates DNS itself (no elevated
        // context on the app side; `set_dns` is unsupported).
        if let Some(before) = &applied.dns_before {
            let current = self.dns_snapshot_string()?;
            if current != before.platform_snapshot {
                tracing::warn!(
                    "system DNS no longer matches the pre-start snapshot; external change preserved (Windows backend never mutates DNS)"
                );
            }
        }
        self.journal_record(steps::DNS_RESTORED, |journal| {
            journal.dns_before = None;
            journal.dns_after = None;
        })?;

        self.journal_record(steps::ROUTES_REMOVED, |journal| {
            journal.routes.clear();
            journal.expected_routes.clear();
        })?;
        self.journal_record(steps::INTERFACE_REMOVED, |journal| {
            journal.interface_name = None;
            journal.interface_id = None;
            journal.addresses.clear();
            journal.expected_addresses.clear();
        })?;
        Ok(())
    }

    fn recover(&mut self, journal: &TunJournal) -> Result<RecoveryOutcome, TunError> {
        if journal.state == JournalState::Clean {
            return Ok(RecoveryOutcome::NothingToDo);
        }
        let applied = AppliedTun::from_journal(journal);
        if applied.interface_name.is_none() && applied.dns_after.is_none() {
            self.coordinator.stop()?;
        }
        // Kill residue: the adapter may already be gone (driver cleanup on
        // process death); verification alone proves cleanup.
        let health = self.verify(&applied)?;
        if health.nothing_owned {
            return Ok(RecoveryOutcome::Cleaned);
        }
        // Otherwise run the idempotent release (stop any remaining core) and
        // re-verify. Never enables capture.
        match self.restore(&applied) {
            Ok(()) => {}
            Err(err) if err.code == ErrorCode::TunRecoveryRequired => {
                return Ok(RecoveryOutcome::RecoveryRequired);
            }
            Err(err) => return Err(err),
        }
        let refreshed = self
            .journal_path
            .as_deref()
            .and_then(|p| TunJournal::load(p).ok().flatten())
            .map(|j| AppliedTun::from_journal(&j))
            .unwrap_or(applied);
        let health = self.verify(&refreshed)?;
        if health.nothing_owned {
            Ok(RecoveryOutcome::Cleaned)
        } else {
            Ok(RecoveryOutcome::RecoveryRequired)
        }
    }

    fn stop_elevated_core(&mut self) -> Result<(), TunError> {
        self.coordinator.stop()
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }

    fn attach_journal(&mut self, path: PathBuf) {
        self.journal_path = Some(path);
    }
}

fn validate_cidr(cidr: &str, ipv6: bool) -> Result<(), TunError> {
    let (addr, prefix) = cidr.split_once('/').ok_or_else(|| {
        TunError::new(
            ErrorCode::TunApplyFailed,
            format!("tun address must be a CIDR, got {cidr}"),
        )
    })?;
    let prefix: u32 = prefix.parse().map_err(|_| {
        TunError::new(
            ErrorCode::TunApplyFailed,
            format!("tun address has a non-numeric prefix: {cidr}"),
        )
    })?;
    let parsed: Result<(), _> = if ipv6 {
        addr.parse::<std::net::Ipv6Addr>().map(|_| ())
    } else {
        addr.parse::<std::net::Ipv4Addr>().map(|_| ())
    };
    parsed.map_err(|_| {
        TunError::new(
            ErrorCode::TunApplyFailed,
            format!("invalid tun address: {cidr}"),
        )
    })?;
    let max = if ipv6 { 128 } else { 32 };
    if prefix == 0 || prefix > max {
        return Err(TunError::new(
            ErrorCode::TunApplyFailed,
            format!("tun address prefix must be in 1..={max}, got {prefix}"),
        ));
    }
    Ok(())
}

#[cfg(test)]
#[path = "windows_tests.rs"]
mod parsing_tests;
