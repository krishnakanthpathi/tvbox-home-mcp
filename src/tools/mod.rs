//! Extensible tool registry and shared argument validation helpers.
//!
//! To add a new category of home automation tools:
//! 1. Create `src/tools/<domain>.rs` exporting `pub fn tools() -> Vec<Box<dyn ToolHandler>>`.
//! 2. Add `pub mod <domain>;` below.
//! 3. Extend the list in `ToolRegistry::with_defaults()`.

pub mod audio;
pub mod bluetooth;
pub mod wifi;

use serde_json::{Value, json};

use crate::exec::CmdRunner;

pub trait ToolHandler: Send + Sync {
    fn name(&self) -> &'static str;
    fn description(&self) -> &'static str;
    fn input_schema(&self) -> Value;
    fn call(&self, args: &Value, runner: &dyn CmdRunner) -> Result<Value, String>;
}

pub struct ToolRegistry {
    handlers: Vec<Box<dyn ToolHandler>>,
}

impl ToolRegistry {
    pub fn with_defaults() -> Self {
        let mut handlers: Vec<Box<dyn ToolHandler>> = Vec::new();
        handlers.extend(bluetooth::tools());
        handlers.extend(wifi::tools());
        handlers.extend(audio::tools());
        Self { handlers }
    }

    pub fn list_definitions(&self) -> Vec<Value> {
        self.handlers
            .iter()
            .map(|h| {
                json!({
                    "name": h.name(),
                    "description": h.description(),
                    "inputSchema": h.input_schema(),
                })
            })
            .collect()
    }

    pub fn call(&self, name: &str, args: &Value, runner: &dyn CmdRunner) -> Result<Value, String> {
        let handler = self
            .handlers
            .iter()
            .find(|h| h.name() == name)
            .ok_or_else(|| format!("Unknown tool: {name}"))?;
        handler.call(args, runner)
    }
}

pub fn req_str<'a>(args: &'a Value, key: &str) -> Result<&'a str, String> {
    let val = args
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("Missing required non-empty string parameter `{key}`"))?;
    reject_control_chars(val, key)?;
    Ok(val)
}

pub fn opt_str<'a>(args: &'a Value, key: &str) -> Result<Option<&'a str>, String> {
    let Some(raw) = args.get(key) else {
        return Ok(None);
    };
    if raw.is_null() {
        return Ok(None);
    }
    let s = raw
        .as_str()
        .map(str::trim)
        .ok_or_else(|| format!("Parameter `{key}` must be a string"))?;
    if s.is_empty() {
        return Ok(None);
    }
    reject_control_chars(s, key)?;
    Ok(Some(s))
}

pub fn opt_u64(args: &Value, key: &str, default: u64, min: u64, max: u64) -> u64 {
    args.get(key)
        .and_then(Value::as_u64)
        .unwrap_or(default)
        .clamp(min, max)
}

pub fn opt_bool(args: &Value, key: &str, default: bool) -> bool {
    args.get(key).and_then(Value::as_bool).unwrap_or(default)
}

pub fn reject_control_chars(s: &str, label: &str) -> Result<(), String> {
    if s.chars().any(|c| c.is_control()) {
        return Err(format!("Parameter `{label}` contains invalid control characters"));
    }
    Ok(())
}

/// Validates and normalizes a Bluetooth MAC address to uppercase `AA:BB:CC:DD:EE:FF`.
pub fn validate_mac(raw: &str) -> Result<String, String> {
    let s = raw.trim().to_ascii_uppercase();
    let parts: Vec<&str> = s.split(':').collect();
    if parts.len() != 6
        || parts
            .iter()
            .any(|p| p.len() != 2 || !p.chars().all(|c| c.is_ascii_hexdigit()))
    {
        return Err(format!(
            "Invalid Bluetooth MAC address `{raw}` (expected AA:BB:CC:DD:EE:FF)"
        ));
    }
    Ok(s)
}

pub fn validate_iface(raw: &str) -> Result<String, String> {
    let s = raw.trim();
    if s.is_empty()
        || s.len() > 32
        || !s
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err(format!("Invalid network interface `{raw}`"));
    }
    Ok(s.to_string())
}
