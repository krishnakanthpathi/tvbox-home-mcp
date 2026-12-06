//! Bluetooth and PipeWire audio sink management tools.
//!
//! Includes Amlogic W1 reliability fixes:
//! - Sets `pageto 16384` (10.24s) for R2 page-scan audio headsets
//! - Sets `lp none` (disables Sniff/Hold/Park/Rswitch) to stop ~30s idle drops
//! - Disables `PSCAN` (`hciconfig hci0 noscan`) before outbound `btmgmt pair` / `bluetoothctl connect`

use std::thread;
use std::time::Duration;

use serde_json::{Value, json};

use crate::exec::CmdRunner;
use crate::tools::{ToolHandler, opt_bool, opt_u64, req_str, validate_mac};

pub fn tools() -> Vec<Box<dyn ToolHandler>> {
    vec![
        Box::new(BtStatus),
        Box::new(BtScan),
        Box::new(BtPair),
        Box::new(BtUnpair),
        Box::new(BtConnect),
        Box::new(BtDisconnect),
    ]
}

fn prepare_hci(runner: &dyn CmdRunner) {
    let _ = runner.run("sudo", &["hciconfig", "hci0", "pageto", "16384"], 5);
    let _ = runner.run("sudo", &["hciconfig", "hci0", "lp", "none"], 5);
    let _ = runner.run("sudo", &["hciconfig", "hci0", "noscan"], 5);
}

#[derive(Debug, Clone, serde::Serialize)]
struct BtDevice {
    mac: String,
    name: String,
    icon: Option<String>,
    paired: bool,
    trusted: bool,
    connected: bool,
    is_audio: bool,
}

fn parse_device_list(runner: &dyn CmdRunner, filter: Option<&str>) -> Result<Vec<(String, String)>, String> {
    let mut args = vec!["devices"];
    if let Some(f) = filter {
        args.push(f);
    }
    let out = runner.run("bluetoothctl", &args, 8)?;
    if out.code != 0 {
        return Err(format!("bluetoothctl devices failed: {}", out.combined()));
    }
    let mut list = Vec::new();
    for line in out.stdout.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("Device ")
            && let Some((mac, name)) = rest.split_once(' ')
            && validate_mac(mac).is_ok()
        {
            list.push((mac.to_ascii_uppercase(), name.trim().to_string()));
        } else if let Some(rest) = trimmed.strip_prefix("Device ")
            && validate_mac(rest).is_ok()
        {
            let m = rest.to_ascii_uppercase();
            list.push((m.clone(), m));
        }
    }
    Ok(list)
}

fn inspect_device(runner: &dyn CmdRunner, mac: &str, fallback_name: &str) -> BtDevice {
    let mut dev = BtDevice {
        mac: mac.to_string(),
        name: fallback_name.to_string(),
        icon: None,
        paired: false,
        trusted: false,
        connected: false,
        is_audio: false,
    };
    if let Ok(out) = runner.run("bluetoothctl", &["info", mac], 6) {
        for line in out.stdout.lines() {
            let s = line.trim();
            if let Some(v) = s.strip_prefix("Name:") {
                dev.name = v.trim().to_string();
            } else if let Some(v) = s.strip_prefix("Icon:") {
                let icon = v.trim().to_string();
                if icon.contains("audio") {
                    dev.is_audio = true;
                }
                dev.icon = Some(icon);
            } else if s == "Paired: yes" {
                dev.paired = true;
            } else if s == "Trusted: yes" {
                dev.trusted = true;
            } else if s == "Connected: yes" {
                dev.connected = true;
            } else if s.contains("Audio Sink") || s.contains("0000110b") {
                dev.is_audio = true;
            }
        }
    }
    dev
}

fn activate_bt_sink(runner: &dyn CmdRunner, mac: &str) -> Option<String> {
    let target = format!("bluez_output.{mac}");
    for _ in 0..10 {
        if let Ok(out) = runner.run("pactl", &["list", "sinks", "short"], 5) {
            for line in out.stdout.lines() {
                if let Some(name) = line.split('\t').nth(1)
                    && name.trim() == target
                {
                    let _ = runner.run("pactl", &["set-default-sink", &target], 5);
                    return Some(target);
                }
            }
        }
        thread::sleep(Duration::from_millis(400));
    }
    None
}

struct BtStatus;
impl ToolHandler for BtStatus {
    fn name(&self) -> &'static str {
        "bt_status"
    }
    fn description(&self) -> &'static str {
        "Show Bluetooth controller state, paired/connected devices, and PipeWire audio sinks."
    }
    fn input_schema(&self) -> Value {
        json!({ "type": "object", "properties": {}, "additionalProperties": false })
    }
    fn call(&self, _args: &Value, runner: &dyn CmdRunner) -> Result<Value, String> {
        let ctrl = runner.run("bluetoothctl", &["show"], 6)?;
        let hci = runner.run("hciconfig", &["hci0", "lp", "pageto"], 5).ok();
        let paired_raw = parse_device_list(runner, Some("Paired"))?;
        let paired: Vec<BtDevice> = paired_raw
            .iter()
            .map(|(m, n)| inspect_device(runner, m, n))
            .collect();
        let sinks = runner.run("pactl", &["list", "sinks", "short"], 5).ok();
        let default_sink = runner
            .run("pactl", &["get-default-sink"], 5)
            .ok()
            .map(|o| o.stdout.trim().to_string());

        Ok(json!({
            "controller": ctrl.stdout.trim(),
            "hci": hci.map(|o| o.combined()),
            "paired_devices": paired,
            "default_sink": default_sink,
            "sinks": sinks.map(|o| o.stdout.lines().map(str::to_string).collect::<Vec<_>>()),
        }))
    }
}

struct BtScan;
impl ToolHandler for BtScan {
    fn name(&self) -> &'static str {
        "bt_scan"
    }
    fn description(&self) -> &'static str {
        "Scan for nearby Classic Bluetooth devices for `duration_secs` (default 8s) and return available devices so you can pick one to pair."
    }
    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "duration_secs": {
                    "type": "integer",
                    "description": "Scan duration in seconds (2..=30, default 8).",
                    "default": 8,
                    "minimum": 2,
                    "maximum": 30
                }
            },
            "additionalProperties": false
        })
    }
    fn call(&self, args: &Value, runner: &dyn CmdRunner) -> Result<Value, String> {
        let secs = opt_u64(args, "duration_secs", 8, 2, 30);
        let _ = runner.run("bluetoothctl", &["power", "on"], 5);
        let _ = runner.run("bluetoothctl", &["pairable", "on"], 5);

        let secs_s = secs.to_string();
        let _ = runner.run(
            "bluetoothctl",
            &["--timeout", &secs_s, "scan", "on"],
            secs + 6,
        );
        let _ = runner.run("bluetoothctl", &["scan", "off"], 5);

        let raw = parse_device_list(runner, None)?;
        let mut devices: Vec<BtDevice> = raw
            .iter()
            .map(|(m, n)| inspect_device(runner, m, n))
            .collect();
        devices.sort_by(|a, b| {
            (!a.is_audio, !a.paired, a.name.to_lowercase()).cmp(&(
                !b.is_audio,
                !b.paired,
                b.name.to_lowercase(),
            ))
        });

        Ok(json!({
            "duration_secs": secs,
            "count": devices.len(),
            "devices": devices
        }))
    }
}

struct BtPair;
impl ToolHandler for BtPair {
    fn name(&self) -> &'static str {
        "bt_pair"
    }
    fn description(&self) -> &'static str {
        "Pair, trust, and optionally connect a Bluetooth audio device by MAC address using Amlogic W1 reliability fixes."
    }
    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "mac": {
                    "type": "string",
                    "description": "Bluetooth MAC address (e.g. 78:5E:A2:35:AC:7E)."
                },
                "connect": {
                    "type": "boolean",
                    "description": "Whether to connect and activate PipeWire audio sink after pairing (default true).",
                    "default": true
                }
            },
            "required": ["mac"],
            "additionalProperties": false
        })
    }
    fn call(&self, args: &Value, runner: &dyn CmdRunner) -> Result<Value, String> {
        let mac = validate_mac(req_str(args, "mac")?)?;
        let should_connect = opt_bool(args, "connect", true);

        let _ = runner.run("bluetoothctl", &["scan", "off"], 5);
        prepare_hci(runner);

        let before = inspect_device(runner, &mac, &mac);
        let mut pair_log = String::new();
        if !before.paired {
            let mut res = runner.run(
                "sudo",
                &["timeout", "15", "btmgmt", "pair", "-c", "3", "-t", "0", &mac],
                18,
            )?;
            if res.code != 0 && res.combined().contains("Busy") {
                thread::sleep(Duration::from_millis(1500));
                prepare_hci(runner);
                res = runner.run(
                    "sudo",
                    &["timeout", "15", "btmgmt", "pair", "-c", "3", "-t", "0", &mac],
                    18,
                )?;
            }
            pair_log = res.combined();
            if res.code != 0 && !pair_log.contains("AlreadyExists") {
                let check = inspect_device(runner, &mac, &mac);
                if !check.paired {
                    return Err(format!("Pairing failed for {mac}: {pair_log}"));
                }
            }
        }

        let _ = runner.run("bluetoothctl", &["trust", &mac], 6);

        let mut sink = None;
        if should_connect {
            prepare_hci(runner);
            let conn = runner.run("bluetoothctl", &["connect", &mac], 15)?;
            if conn.code != 0 {
                return Err(format!(
                    "Paired {mac}, but connect failed: {}",
                    conn.combined()
                ));
            }
            sink = activate_bt_sink(runner, &mac);
        }

        let after = inspect_device(runner, &mac, &mac);
        Ok(json!({
            "device": after,
            "pipewire_sink": sink,
            "pair_output": pair_log
        }))
    }
}

struct BtUnpair;
impl ToolHandler for BtUnpair {
    fn name(&self) -> &'static str {
        "bt_unpair"
    }
    fn description(&self) -> &'static str {
        "Unpair and remove a saved Bluetooth device by MAC address."
    }
    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "mac": { "type": "string", "description": "Bluetooth MAC address to remove." }
            },
            "required": ["mac"],
            "additionalProperties": false
        })
    }
    fn call(&self, args: &Value, runner: &dyn CmdRunner) -> Result<Value, String> {
        let mac = validate_mac(req_str(args, "mac")?)?;
        let out = runner.run("bluetoothctl", &["remove", &mac], 10)?;
        if out.code != 0 {
            return Err(format!("Failed to unpair {mac}: {}", out.combined()));
        }
        Ok(json!({ "unpaired": mac, "output": out.combined() }))
    }
}

struct BtConnect;
impl ToolHandler for BtConnect {
    fn name(&self) -> &'static str {
        "bt_connect"
    }
    fn description(&self) -> &'static str {
        "Connect an already paired Bluetooth device and set it as the default PipeWire audio output."
    }
    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "mac": { "type": "string", "description": "Bluetooth MAC address to connect." }
            },
            "required": ["mac"],
            "additionalProperties": false
        })
    }
    fn call(&self, args: &Value, runner: &dyn CmdRunner) -> Result<Value, String> {
        let mac = validate_mac(req_str(args, "mac")?)?;
        prepare_hci(runner);
        let out = runner.run("bluetoothctl", &["connect", &mac], 15)?;
        if out.code != 0 {
            return Err(format!("Failed to connect {mac}: {}", out.combined()));
        }
        let sink = activate_bt_sink(runner, &mac);
        let dev = inspect_device(runner, &mac, &mac);
        Ok(json!({ "device": dev, "pipewire_sink": sink }))
    }
}

struct BtDisconnect;
impl ToolHandler for BtDisconnect {
    fn name(&self) -> &'static str {
        "bt_disconnect"
    }
    fn description(&self) -> &'static str {
        "Disconnect a connected Bluetooth device while keeping it paired/saved."
    }
    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "mac": { "type": "string", "description": "Bluetooth MAC address to disconnect." }
            },
            "required": ["mac"],
            "additionalProperties": false
        })
    }
    fn call(&self, args: &Value, runner: &dyn CmdRunner) -> Result<Value, String> {
        let mac = validate_mac(req_str(args, "mac")?)?;
        let out = runner.run("bluetoothctl", &["disconnect", &mac], 10)?;
        if out.code != 0 {
            return Err(format!("Failed to disconnect {mac}: {}", out.combined()));
        }
        Ok(json!({ "disconnected": mac, "output": out.combined() }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exec::CmdOutput;

    struct MockRunner;
    impl CmdRunner for MockRunner {
        fn run(&self, program: &str, args: &[&str], _timeout: u64) -> Result<CmdOutput, String> {
            let stdout = match (program, args) {
                ("bluetoothctl", ["devices"]) => {
                    "Device 11:22:33:44:55:66 Watch\nDevice AA:BB:CC:DD:EE:FF Speaker\n"
                        .to_string()
                }
                ("bluetoothctl", ["info", "AA:BB:CC:DD:EE:FF"]) => {
                    "Device AA:BB:CC:DD:EE:FF\n\tName: Speaker\n\tIcon: audio-card\n\tPaired: yes\n\tUUID: Audio Sink (0000110b)\n".to_string()
                }
                ("bluetoothctl", ["info", "11:22:33:44:55:66"]) => {
                    "Device 11:22:33:44:55:66\n\tName: Watch\n\tPaired: no\n".to_string()
                }
                _ => String::new(),
            };
            Ok(CmdOutput {
                code: 0,
                stdout,
                stderr: String::new(),
            })
        }

        fn spawn_detached(
            &self,
            _program: &str,
            _args: &[&str],
            _log: Option<&str>,
        ) -> Result<u32, String> {
            Ok(1234)
        }
    }

    #[test]
    fn bt_scan_prioritizes_audio_devices() {
        let res = BtScan.call(&json!({ "duration_secs": 4 }), &MockRunner).unwrap();
        let devs = res["devices"].as_array().unwrap();
        assert_eq!(devs.len(), 2);
        assert_eq!(devs[0]["mac"], "AA:BB:CC:DD:EE:FF");
        assert_eq!(devs[0]["is_audio"], true);
        assert_eq!(devs[1]["mac"], "11:22:33:44:55:66");
    }

    #[test]
    fn bt_pair_rejects_bad_mac() {
        let err = BtPair.call(&json!({ "mac": "not-a-mac" }), &MockRunner).unwrap_err();
        assert!(err.contains("Invalid Bluetooth MAC"));
    }
}
