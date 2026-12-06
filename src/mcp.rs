//! Minimal, spec-compliant MCP JSON-RPC 2.0 server over stdio.

use std::io::{self, BufRead, Write};

use serde::Deserialize;
use serde_json::{Value, json};

use crate::exec::CmdRunner;
use crate::tools::ToolRegistry;

const DEFAULT_PROTOCOL_VERSION: &str = "2024-11-05";

#[derive(Debug, Deserialize)]
struct JsonRpcRequest {
    #[allow(dead_code)]
    jsonrpc: Option<String>,
    id: Option<Value>,
    method: String,
    #[serde(default)]
    params: Value,
}

pub fn serve_stdio(registry: &ToolRegistry, runner: &dyn CmdRunner) -> io::Result<()> {
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut out = io::BufWriter::new(stdout.lock());

    for line in stdin.lock().lines() {
        let line = line?;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        let response = match serde_json::from_str::<JsonRpcRequest>(trimmed) {
            Ok(req) => handle_request(req, registry, runner),
            Err(e) => Some(error_response(Value::Null, -32700, format!("Parse error: {e}"))),
        };

        if let Some(resp) = response {
            serde_json::to_writer(&mut out, &resp)?;
            out.write_all(b"\n")?;
            out.flush()?;
        }
    }
    Ok(())
}

fn handle_request(
    req: JsonRpcRequest,
    registry: &ToolRegistry,
    runner: &dyn CmdRunner,
) -> Option<Value> {
    // JSON-RPC notifications omit `id` and must not receive a response.
    let id = req.id?;

    let resp = match req.method.as_str() {
        "initialize" => {
            let client_ver = req
                .params
                .get("protocolVersion")
                .and_then(Value::as_str)
                .unwrap_or(DEFAULT_PROTOCOL_VERSION);
            let proto = match client_ver {
                "2025-03-26" | "2024-11-05" => client_ver,
                _ => DEFAULT_PROTOCOL_VERSION,
            };
            ok_response(
                id,
                json!({
                    "protocolVersion": proto,
                    "capabilities": {
                        "tools": {}
                    },
                    "serverInfo": {
                        "name": env!("CARGO_PKG_NAME"),
                        "version": env!("CARGO_PKG_VERSION")
                    }
                }),
            )
        }
        "ping" => ok_response(id, json!({})),
        "tools/list" => ok_response(
            id,
            json!({
                "tools": registry.list_definitions()
            }),
        ),
        "tools/call" => {
            let Some(name) = req.params.get("name").and_then(Value::as_str) else {
                return Some(error_response(id, -32602, "Missing tool `name`".to_string()));
            };
            let args = req.params.get("arguments").cloned().unwrap_or_else(|| json!({}));
            match registry.call(name, &args, runner) {
                Ok(result) => {
                    let text = serde_json::to_string_pretty(&result)
                        .unwrap_or_else(|_| result.to_string());
                    ok_response(
                        id,
                        json!({
                            "content": [{ "type": "text", "text": text }],
                            "isError": false
                        }),
                    )
                }
                Err(err) => ok_response(
                    id,
                    json!({
                        "content": [{ "type": "text", "text": err }],
                        "isError": true
                    }),
                ),
            }
        }
        _ => error_response(id, -32601, format!("Method not found: {}", req.method)),
    };

    Some(resp)
}

fn ok_response(id: Value, result: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result
    })
}

fn error_response(id: Value, code: i64, message: String) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": message
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exec::CmdOutput;

    struct DummyRunner;
    impl CmdRunner for DummyRunner {
        fn run(&self, _p: &str, _a: &[&str], _t: u64) -> Result<CmdOutput, String> {
            Ok(CmdOutput {
                code: 0,
                stdout: String::new(),
                stderr: String::new(),
            })
        }
        fn spawn_detached(&self, _p: &str, _a: &[&str], _l: Option<&str>) -> Result<u32, String> {
            Ok(1)
        }
    }

    #[test]
    fn handles_initialize_and_tools_list() {
        let reg = ToolRegistry::with_defaults();
        let init_req: JsonRpcRequest = serde_json::from_value(json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": { "protocolVersion": "2025-03-26" }
        }))
        .unwrap();
        let init_resp = handle_request(init_req, &reg, &DummyRunner).unwrap();
        assert_eq!(init_resp["result"]["protocolVersion"], "2025-03-26");

        let list_req: JsonRpcRequest = serde_json::from_value(json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/list"
        }))
        .unwrap();
        let list_resp = handle_request(list_req, &reg, &DummyRunner).unwrap();
        let tools = list_resp["result"]["tools"].as_array().unwrap();
        assert!(tools.iter().any(|t| t["name"] == "bt_scan"));
        assert!(tools.iter().any(|t| t["name"] == "wifi_switch"));
        assert!(tools.iter().any(|t| t["name"] == "audio_play"));
    }

    #[test]
    fn notification_returns_no_response() {
        let reg = ToolRegistry::with_defaults();
        let notif: JsonRpcRequest = serde_json::from_value(json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized"
        }))
        .unwrap();
        assert!(handle_request(notif, &reg, &DummyRunner).is_none());
    }
}
