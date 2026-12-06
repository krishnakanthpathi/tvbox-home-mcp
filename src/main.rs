//! tvbox-home-mcp entrypoint: serves MCP over stdio or runs internal Wi-Fi rollback watchdog.

mod exec;
mod mcp;
mod tools;

use std::env;
use std::process;

use exec::SystemRunner;
use tools::ToolRegistry;

fn main() {
    let args: Vec<String> = env::args().collect();

    if let Some(flag) = args.get(1).map(String::as_str) {
        match flag {
            "--help" | "-h" => {
                println!(
                    "{} {}\n\nUsage:\n  {}                Run MCP server on stdio\n  {} --list-tools   Print registered MCP tools\n  {} --version      Print version",
                    env!("CARGO_PKG_NAME"),
                    env!("CARGO_PKG_VERSION"),
                    args[0],
                    args[0],
                    args[0]
                );
                return;
            }
            "--version" | "-V" => {
                println!("{} {}", env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION"));
                return;
            }
            "--list-tools" => {
                let reg = ToolRegistry::with_defaults();
                println!("{}", serde_json::to_string_pretty(&reg.list_definitions()).unwrap());
                return;
            }
            "--wifi-rollback-watchdog" => {
                if args.len() < 8 {
                    eprintln!("invalid watchdog args");
                    process::exit(2);
                }
                let iface = &args[2];
                let prev_uuid = &args[3];
                let target_ssid = &args[4];
                let wait_secs: u64 = args[5].parse().unwrap_or(30);
                let marker = &args[6];
                let require_confirm = args[7] == "true";
                let runner = SystemRunner;
                tools::wifi::run_rollback_watchdog(
                    &runner,
                    iface,
                    prev_uuid,
                    target_ssid,
                    wait_secs,
                    marker,
                    require_confirm,
                );
                return;
            }
            other => {
                eprintln!("Unknown argument: {other}");
                process::exit(2);
            }
        }
    }

    let registry = ToolRegistry::with_defaults();
    let runner = SystemRunner;
    if let Err(e) = mcp::serve_stdio(&registry, &runner) {
        eprintln!("MCP stdio error: {e}");
        process::exit(1);
    }
}
