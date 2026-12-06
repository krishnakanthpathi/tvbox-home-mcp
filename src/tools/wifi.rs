//! Wi-Fi management tools via NetworkManager (`nmcli`) with automatic fallback/rollback.
//!
//! Because headless boxes rely on Wi-Fi for SSH/MCP connectivity, `wifi_switch` always snapshots
//! the previous active connection, spawns a detached watchdog process, checks gateway reachability,
//! and automatically restores the previous Wi-Fi profile if the new network fails.

use std::fs;
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::exec::CmdRunner;
use crate::tools::{ToolHandler, opt_bool, opt_str, opt_u64, req_str, validate_iface};

const ROLLBACK_MARKER: &str = "/tmp/tvbox-wifi-rollback.pending";

pub fn tools() -> Vec<Box<dyn ToolHandler>> {
    vec![
        Box::new(WifiStatus),
        Box::new(WifiScan),
        Box::new(WifiSwitch),
        Box::new(WifiConfirm),
        Box::new(WifiDisconnect),
    ]
}

/// Splits an `nmcli -t` colon-delimited line while respecting `\:` escapes.
fn split_nmcli_escaped(line: &str) -> Vec<String> {
    let mut fields = Vec::new();
    let mut cur = String::new();
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\'
            && let Some(&next) = chars.peek()
            && (next == ':' || next == '\\')
        {
            cur.push(next);
            chars.next();
            continue;
        }
        if c == ':' {
            fields.push(std::mem::take(&mut cur));
        } else {
            cur.push(c);
        }
    }
    fields.push(cur);
    fields
}

#[derive(Debug, Clone)]
struct ActiveConn {
    uuid: String,
    name: String,
    ssid: String,
}

fn active_conn_for_iface(runner: &dyn CmdRunner, iface: &str) -> Option<ActiveConn> {
    let out = runner
        .run(
            "nmcli",
            &["-t", "-f", "UUID,NAME,TYPE,DEVICE", "con", "show", "--active"],
            5,
        )
        .ok()?;
    for line in out.stdout.lines() {
        let parts = split_nmcli_escaped(line);
        if parts.len() >= 4 && parts[3] == iface {
            let uuid = parts[0].clone();
            let name = parts[1].clone();
            let ssid = runner
                .run(
                    "nmcli",
                    &["-g", "802-11-wireless.ssid", "con", "show", "uuid", &uuid],
                    5,
                )
                .ok()
                .map(|o| o.stdout.trim().to_string())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| name.clone());
            return Some(ActiveConn { uuid, name, ssid });
        }
    }
    None
}

fn iface_ip_gateway(runner: &dyn CmdRunner, iface: &str) -> (Option<String>, Option<String>) {
    let mut ip = None;
    let mut gw = None;
    if let Ok(out) = runner.run(
        "nmcli",
        &["-t", "-f", "IP4.ADDRESS,IP4.GATEWAY", "dev", "show", iface],
        5,
    ) {
        for line in out.stdout.lines() {
            if let Some(rest) = line.strip_prefix("IP4.ADDRESS[1]:") {
                let v = rest.trim();
                if !v.is_empty() {
                    ip = Some(v.to_string());
                }
            } else if let Some(rest) = line.strip_prefix("IP4.GATEWAY:") {
                let v = rest.trim();
                if !v.is_empty() && v != "--" {
                    gw = Some(v.to_string());
                }
            }
        }
    }
    (ip, gw)
}

fn verify_wifi_health(
    runner: &dyn CmdRunner,
    iface: &str,
    expected_ssid: &str,
    wait_secs: u64,
) -> Result<(Option<String>, String), String> {
    let deadline = Instant::now() + Duration::from_secs(wait_secs.max(1));
    loop {
        if let Some(active) = active_conn_for_iface(runner, iface)
            && (active.ssid == expected_ssid || active.name == expected_ssid)
        {
            let (ip, gw) = iface_ip_gateway(runner, iface);
            if let Some(gateway) = gw {
                if let Ok(ping) = runner.run("ping", &["-c", "1", "-W", "2", &gateway], 4)
                    && ping.code == 0
                {
                    return Ok((ip, gateway));
                }
            }
        }
        if Instant::now() >= deadline {
            return Err(format!(
                "Wi-Fi `{expected_ssid}` did not obtain a reachable gateway within {wait_secs}s"
            ));
        }
        thread::sleep(Duration::from_millis(800));
    }
}

fn restore_previous(runner: &dyn CmdRunner, prev_uuid: &str) -> Result<String, String> {
    let res = runner.run("sudo", &["nmcli", "con", "up", "uuid", prev_uuid], 20)?;
    if res.code == 0 {
        Ok(res.combined())
    } else {
        Err(res.combined())
    }
}

/// Detached safety watchdog invoked as `tvbox-home-mcp --wifi-rollback-watchdog ...`.
pub fn run_rollback_watchdog(
    runner: &dyn CmdRunner,
    iface: &str,
    prev_uuid: &str,
    target_ssid: &str,
    wait_secs: u64,
    marker_path: &str,
    require_confirm: bool,
) {
    thread::sleep(Duration::from_secs(wait_secs.clamp(5, 180)));
    if !Path::new(marker_path).exists() {
        return;
    }

    let should_rollback = if require_confirm {
        true
    } else {
        verify_wifi_health(runner, iface, target_ssid, 5).is_err()
    };

    if should_rollback {
        let _ = restore_previous(runner, prev_uuid);
    }
    let _ = fs::remove_file(marker_path);
}

struct WifiStatus;
impl ToolHandler for WifiStatus {
    fn name(&self) -> &'static str {
        "wifi_status"
    }
    fn description(&self) -> &'static str {
        "Show current Wi-Fi interface state, active SSID, IP/gateway, and saved NetworkManager profiles."
    }
    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "interface": {
                    "type": "string",
                    "description": "Wi-Fi interface name (default wlan0).",
                    "default": "wlan0"
                }
            },
            "additionalProperties": false
        })
    }
    fn call(&self, args: &Value, runner: &dyn CmdRunner) -> Result<Value, String> {
        let iface = validate_iface(opt_str(args, "interface")?.unwrap_or("wlan0"))?;
        let devs = runner.run("nmcli", &["-t", "-f", "DEVICE,TYPE,STATE,CONNECTION", "dev"], 6)?;
        let active = active_conn_for_iface(runner, &iface);
        let (ip, gateway) = iface_ip_gateway(runner, &iface);
        let saved = runner.run("nmcli", &["-t", "-f", "NAME,UUID,TYPE,AUTOCONNECT", "con", "show"], 6)?;

        let profiles: Vec<Value> = saved
            .stdout
            .lines()
            .filter_map(|line| {
                let p = split_nmcli_escaped(line);
                if p.len() >= 4 && p[2].contains("wireless") {
                    Some(json!({
                        "name": p[0],
                        "uuid": p[1],
                        "autoconnect": p[3] == "yes"
                    }))
                } else {
                    None
                }
            })
            .collect();

        Ok(json!({
            "interface": iface,
            "active_ssid": active.as_ref().map(|a| &a.ssid),
            "active_profile": active.as_ref().map(|a| &a.name),
            "active_uuid": active.as_ref().map(|a| &a.uuid),
            "ip": ip,
            "gateway": gateway,
            "pending_rollback": Path::new(ROLLBACK_MARKER).exists(),
            "saved_wifi_profiles": profiles,
            "devices_raw": devs.stdout.lines().collect::<Vec<_>>()
        }))
    }
}

struct WifiScan;
impl ToolHandler for WifiScan {
    fn name(&self) -> &'static str {
        "wifi_scan"
    }
    fn description(&self) -> &'static str {
        "Scan for nearby Wi-Fi networks using NetworkManager (`nmcli`) and return SSID, signal, and security."
    }
    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "interface": { "type": "string", "default": "wlan0" },
                "rescan": { "type": "boolean", "default": true }
            },
            "additionalProperties": false
        })
    }
    fn call(&self, args: &Value, runner: &dyn CmdRunner) -> Result<Value, String> {
        let iface = validate_iface(opt_str(args, "interface")?.unwrap_or("wlan0"))?;
        let rescan = if opt_bool(args, "rescan", true) { "yes" } else { "no" };
        let out = runner.run(
            "nmcli",
            &[
                "-t",
                "-f",
                "IN-USE,SSID,SIGNAL,SECURITY",
                "dev",
                "wifi",
                "list",
                "ifname",
                &iface,
                "--rescan",
                rescan,
            ],
            15,
        )?;
        if out.code != 0 {
            return Err(format!("Wi-Fi scan failed: {}", out.combined()));
        }

        #[derive(serde::Serialize)]
        struct Net {
            in_use: bool,
            ssid: String,
            signal: u64,
            security: String,
        }

        let mut nets = Vec::new();
        for line in out.stdout.lines() {
            let p = split_nmcli_escaped(line);
            if p.len() >= 4 && !p[1].trim().is_empty() {
                nets.push(Net {
                    in_use: p[0].trim() == "*",
                    ssid: p[1].clone(),
                    signal: p[2].trim().parse().unwrap_or(0),
                    security: p[3].clone(),
                });
            }
        }
        nets.sort_by(|a, b| b.signal.cmp(&a.signal));
        Ok(json!({ "interface": iface, "count": nets.len(), "networks": nets }))
    }
}

struct WifiSwitch;
impl ToolHandler for WifiSwitch {
    fn name(&self) -> &'static str {
        "wifi_switch"
    }
    fn description(&self) -> &'static str {
        "Switch Wi-Fi safely to a new SSID with automatic fallback/rollback to the previous connection if gateway connectivity fails (or if `require_confirm` is true and `wifi_confirm` is not called in time)."
    }
    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "ssid": { "type": "string", "description": "Target Wi-Fi SSID." },
                "password": { "type": "string", "description": "Wi-Fi password (omit if using a saved profile or open network)." },
                "interface": { "type": "string", "default": "wlan0" },
                "rollback_secs": {
                    "type": "integer",
                    "description": "Seconds before watchdog auto-reverts if unhealthy/unconfirmed (10..=120, default 30).",
                    "default": 30,
                    "minimum": 10,
                    "maximum": 120
                },
                "require_confirm": {
                    "type": "boolean",
                    "description": "If true, rolls back unless `wifi_confirm` is called before `rollback_secs` (default false = auto-verify gateway reachability).",
                    "default": false
                }
            },
            "required": ["ssid"],
            "additionalProperties": false
        })
    }
    fn call(&self, args: &Value, runner: &dyn CmdRunner) -> Result<Value, String> {
        let ssid = req_str(args, "ssid")?.to_string();
        let password = opt_str(args, "password")?;
        let iface = validate_iface(opt_str(args, "interface")?.unwrap_or("wlan0"))?;
        let rollback_secs = opt_u64(args, "rollback_secs", 30, 10, 120);
        let require_confirm = opt_bool(args, "require_confirm", false);

        let prev = active_conn_for_iface(runner, &iface);
        if let Some(ref p) = prev
            && (p.ssid == ssid || p.name == ssid)
        {
            let (ip, gw) = iface_ip_gateway(runner, &iface);
            return Ok(json!({
                "switched": false,
                "already_connected": true,
                "ssid": ssid,
                "ip": ip,
                "gateway": gw
            }));
        }

        if let Some(ref p) = prev {
            let _ = fs::write(ROLLBACK_MARKER, format!("{}\n{}", p.uuid, p.name));
            if let Ok(exe) = std::env::current_exe() {
                let exe_str = exe.to_string_lossy().to_string();
                let secs_s = rollback_secs.to_string();
                let req_s = if require_confirm { "true" } else { "false" };
                let _ = runner.spawn_detached(
                    &exe_str,
                    &[
                        "--wifi-rollback-watchdog",
                        &iface,
                        &p.uuid,
                        &ssid,
                        &secs_s,
                        ROLLBACK_MARKER,
                        req_s,
                    ],
                    None,
                );
            }
        }

        let connect_res = if let Some(pw) = password {
            runner.run(
                "sudo",
                &[
                    "nmcli", "dev", "wifi", "connect", &ssid, "password", pw, "ifname", &iface,
                ],
                25,
            )
        } else {
            // Try saved profile first, else open network connect.
            let saved = runner.run("sudo", &["nmcli", "con", "up", &ssid], 20);
            match saved {
                Ok(ref o) if o.code == 0 => Ok(o.clone()),
                _ => runner.run(
                    "sudo",
                    &["nmcli", "dev", "wifi", "connect", &ssid, "ifname", &iface],
                    25,
                ),
            }
        };

        let failed_reason = match connect_res {
            Ok(out) if out.code == 0 => match verify_wifi_health(runner, &iface, &ssid, 10) {
                Ok((ip, gateway)) => {
                    if !require_confirm {
                        let _ = fs::remove_file(ROLLBACK_MARKER);
                    }
                    return Ok(json!({
                        "switched": true,
                        "ssid": ssid,
                        "previous_ssid": prev.as_ref().map(|p| &p.name),
                        "ip": ip,
                        "gateway": gateway,
                        "awaiting_confirm": require_confirm,
                        "rollback_secs": if require_confirm { Some(rollback_secs) } else { None }
                    }));
                }
                Err(e) => e,
            },
            Ok(out) => out.combined(),
            Err(e) => e,
        };

        // Immediate automatic fallback on switch/health failure.
        let _ = fs::remove_file(ROLLBACK_MARKER);
        let rollback_status = if let Some(ref p) = prev {
            match restore_previous(runner, &p.uuid) {
                Ok(_) => format!("automatically restored `{}`", p.name),
                Err(re) => format!("rollback to `{}` failed: {re}", p.name),
            }
        } else {
            "no previous Wi-Fi profile to restore".to_string()
        };

        Err(format!(
            "Failed to switch to `{ssid}` ({failed_reason}); {rollback_status}"
        ))
    }
}

struct WifiConfirm;
impl ToolHandler for WifiConfirm {
    fn name(&self) -> &'static str {
        "wifi_confirm"
    }
    fn description(&self) -> &'static str {
        "Confirm a pending Wi-Fi switch (started with `require_confirm: true`) to cancel automatic rollback."
    }
    fn input_schema(&self) -> Value {
        json!({ "type": "object", "properties": {}, "additionalProperties": false })
    }
    fn call(&self, _args: &Value, _runner: &dyn CmdRunner) -> Result<Value, String> {
        if Path::new(ROLLBACK_MARKER).exists() {
            fs::remove_file(ROLLBACK_MARKER)
                .map_err(|e| format!("Failed to clear rollback marker: {e}"))?;
            Ok(json!({ "confirmed": true, "rollback_cancelled": true }))
        } else {
            Ok(json!({ "confirmed": true, "rollback_cancelled": false, "note": "No pending rollback" }))
        }
    }
}

struct WifiDisconnect;
impl ToolHandler for WifiDisconnect {
    fn name(&self) -> &'static str {
        "wifi_disconnect"
    }
    fn description(&self) -> &'static str {
        "Disconnect Wi-Fi interface (DANGER on headless devices: cuts SSH/MCP access unless Ethernet is connected). Requires `force: true`."
    }
    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "interface": { "type": "string", "default": "wlan0" },
                "force": {
                    "type": "boolean",
                    "description": "Must be set to true to acknowledge SSH/MCP disconnect risk."
                }
            },
            "required": ["force"],
            "additionalProperties": false
        })
    }
    fn call(&self, args: &Value, runner: &dyn CmdRunner) -> Result<Value, String> {
        if !opt_bool(args, "force", false) {
            return Err(
                "Refusing to disconnect Wi-Fi without `force: true` (this will drop SSH/MCP on a Wi-Fi-only headless box). Use `wifi_switch` for safe switching with auto-rollback."
                    .to_string(),
            );
        }
        let iface = validate_iface(opt_str(args, "interface")?.unwrap_or("wlan0"))?;
        let out = runner.run("sudo", &["nmcli", "dev", "disconnect", &iface], 10)?;
        if out.code != 0 {
            return Err(format!("Failed to disconnect `{iface}`: {}", out.combined()));
        }
        Ok(json!({ "disconnected": iface, "output": out.combined() }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exec::CmdOutput;

    #[test]
    fn parses_escaped_nmcli_fields() {
        let parsed = split_nmcli_escaped(r"*:My\:Home\:WiFi:88:WPA2");
        assert_eq!(parsed, vec!["*", "My:Home:WiFi", "88", "WPA2"]);
    }

    struct FailConnectMock;
    impl CmdRunner for FailConnectMock {
        fn run(&self, program: &str, args: &[&str], _timeout: u64) -> Result<CmdOutput, String> {
            match (program, args) {
                ("nmcli", ["-t", "-f", "UUID,NAME,TYPE,DEVICE", "con", "show", "--active"]) => {
                    Ok(CmdOutput {
                        code: 0,
                        stdout: "uuid-old:HomeWiFi:802-11-wireless:wlan0\n".to_string(),
                        stderr: String::new(),
                    })
                }
                ("sudo", ["nmcli", "con", "up", "uuid", "uuid-old"]) => Ok(CmdOutput {
                    code: 0,
                    stdout: "Connection successfully activated".to_string(),
                    stderr: String::new(),
                }),
                ("sudo", ["nmcli", "dev", "wifi", "connect", ..]) => Ok(CmdOutput {
                    code: 4,
                    stdout: String::new(),
                    stderr: "Error: Connection activation failed".to_string(),
                }),
                _ => Ok(CmdOutput {
                    code: 1,
                    stdout: String::new(),
                    stderr: String::new(),
                }),
            }
        }
        fn spawn_detached(&self, _p: &str, _a: &[&str], _l: Option<&str>) -> Result<u32, String> {
            Ok(999)
        }
    }

    #[test]
    fn wifi_switch_rolls_back_immediately_on_failure() {
        let err = WifiSwitch
            .call(
                &json!({ "ssid": "BadWiFi", "password": "wrong" }),
                &FailConnectMock,
            )
            .unwrap_err();
        assert!(err.contains("automatically restored `HomeWiFi`"));
    }

    #[test]
    fn wifi_disconnect_requires_force_flag() {
        let err = WifiDisconnect
            .call(&json!({ "force": false }), &FailConnectMock)
            .unwrap_err();
        assert!(err.contains("force: true"));
    }
}
