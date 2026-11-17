#!/usr/bin/env bash
# Clean build and run Lumen menu bar app.
#
#   ./run_lumen.sh          normal: controls lock when the light is unreachable
#   ./run_lumen.sh --dev    developer: controls stay live while offline
#   ./run_lumen.sh --trace  print command latency to this terminal (stderr)
#
# --trace and --dev combine: ./run_lumen.sh --dev --trace
#
# The dev flag is what lets you exercise every control with no light on the
# network. It is read by the Rust side and handed to the page, so the footer
# says "Offline — controls unlocked (UI dev)" rather than silently pretending
# the light is there.

set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
CARGO_MANIFEST="${ROOT_DIR}/lumen-rs/Cargo.toml"
BINARY="${ROOT_DIR}/lumen-rs/target/release/lumen"

DEV=0
TRACE=0
for arg in "$@"; do
  case "$arg" in
    --dev|-d) DEV=1 ;;
    --trace|-t) TRACE=1 ;;
    --help|-h)
      sed -n '2,13p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'
      exit 0
      ;;
    *)
      echo "unknown option: $arg (try --help)" >&2
      exit 2
      ;;
  esac
done

# Kill any existing Lumen, matched on the binary path.
#
# `pkill -f "lumen"` matched the whole command line, so it also killed editors
# holding a file called lumen.rs, a `grep lumen`, or another checkout. The path
# is specific to this build.
pkill -f "${BINARY}" 2>/dev/null || true
sleep 0.5

echo "== Building Lumen (release) =="
cargo build --manifest-path "${CARGO_MANIFEST}" --release --quiet

if [ "$DEV" -eq 1 ]; then
  echo "== Running Lumen (developer mode: controls unlocked while offline) =="
  export LUMEN_UI_DEV=1
else
  echo "== Running Lumen (normal: controls lock while offline) =="
  unset LUMEN_UI_DEV || true
fi

if [ "$TRACE" -eq 1 ]; then
  echo "== Latency tracing on: per-command timings below, Ctrl-C to stop =="
  export LUMEN_TRACE=1
else
  unset LUMEN_TRACE || true
fi

exec "${BINARY}"
