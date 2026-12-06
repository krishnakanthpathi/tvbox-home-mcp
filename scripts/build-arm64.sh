#!/usr/bin/env bash
set -euo pipefail

TARGET="aarch64-unknown-linux-musl"
LLD="$(find "$(rustc --print sysroot)" -name rust-lld | head -n 1)"

if [ -z "$LLD" ]; then
  echo "rust-lld not found inside rustc sysroot" >&2
  exit 1
fi

RUSTFLAGS="-C linker=${LLD} -C linker-flavor=ld.lld" \
  cargo build --release --target "$TARGET"

ls -lh "target/${TARGET}/release/tvbox-home-mcp"
