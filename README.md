# tvbox-home-mcp

Modular pure-Rust **Model Context Protocol (MCP)** server (`stdio` JSON-RPC 2.0) for headless Linux home boxes (built for an Amlogic S905W2 TV box running Ubuntu + PipeWire + NetworkManager + `yt-dlp`/`mpv`).

## Features & Tools

### Bluetooth & PipeWire Audio (`src/tools/bluetooth.rs`)
Includes reliability workarounds for Amlogic W1 (`hci0`) adapters:
* `bt_status` — Show Bluetooth controller info, `pageto`/`lp` settings, paired devices, and PipeWire sinks.
* `bt_scan` — Scan Classic Bluetooth devices for `duration_secs` (default `8s`, `2..=30`) and list discovered devices sorted with audio sinks first so you can choose a MAC to pair.
* `bt_pair` — Disable `PSCAN` (`noscan`), set `pageto 16384` and `lp none`, pair via `btmgmt`, trust, connect, and set the PipeWire default sink.
* `bt_unpair` — Remove a paired Bluetooth device (`bluetoothctl remove`).
* `bt_connect` — Apply W1 fixes, connect a saved device, and switch PipeWire default output.
* `bt_disconnect` — Disconnect a device without removing its pairing.

### Safe Wi-Fi Management (`src/tools/wifi.rs`)
* `wifi_status` — Show interface state, active SSID, IP/gateway, and saved Wi-Fi profiles.
* `wifi_scan` — Scan nearby Wi-Fi SSIDs with signal strength and security (`nmcli`).
* `wifi_switch` — Switch Wi-Fi with **automatic fallback/rollback**: snapshots the active profile, spawns a detached watchdog (`--wifi-rollback-watchdog`), checks gateway reachability, and automatically restores the previous Wi-Fi if switching fails (or if `require_confirm: true` is set and `wifi_confirm` is not called before `rollback_secs`).
* `wifi_confirm` — Confirm a `require_confirm: true` switch to cancel pending rollback.
* `wifi_disconnect` — Explicitly guarded by `force: true` to prevent accidental headless SSH lockout.

### Media / Audio (`src/tools/audio.rs`)
* `audio_play` — Search YouTube (`yt-dlp`) or open a URL and stream audio-only via background `mpv` (PipeWire) with Unix IPC control (`/tmp/tvbox-mpv.sock`).
* `audio_stop` — Stop active `mpv` playback.
* `audio_pause` — Pause, resume, or toggle playback via `mpv` IPC.
* `audio_volume` — Get or set default PipeWire output volume (`0..=100%`).
* `audio_status` — Query current track title, position, duration, pause state, and active sink.

---

## Adding New Tools Later (Home MCP Design)
Each domain lives in `src/tools/<domain>.rs` (for example, `video.rs` for HDMI playback or `system.rs` for power/status):
1. Create `src/tools/<domain>.rs` implementing `ToolHandler` for each tool and exporting `pub fn tools() -> Vec<Box<dyn ToolHandler>>`.
2. Add `pub mod <domain>;` in `src/tools/mod.rs`.
3. Add `handlers.extend(<domain>::tools());` inside `ToolRegistry::with_defaults()`.

---

## Build & Cross-Compile (macOS -> ARM64 Linux)

```bash
# Run unit tests locally
cargo test

# Build static ARM64 binary for tvbox (one-time target: rustup target add aarch64-unknown-linux-musl)
./scripts/build-arm64.sh

# Deploy binary to tvbox
scp target/aarch64-unknown-linux-musl/release/tvbox-home-mcp tvbox:/tmp/tvbox-home-mcp
ssh tvbox 'sudo install -m 755 /tmp/tvbox-home-mcp /usr/local/bin/tvbox-home-mcp && rm -f /tmp/tvbox-home-mcp'
```

## Using with Any MCP Client (SSH Stdio)

Configure your MCP client (Antigravity, Claude Desktop, Cursor, etc.) to launch over SSH with zero open ports:

```json
{
  "mcpServers": {
    "tvbox-home": {
      "command": "ssh",
      "args": ["-T", "tvbox", "/usr/local/bin/tvbox-home-mcp"]
    }
  }
}
```
