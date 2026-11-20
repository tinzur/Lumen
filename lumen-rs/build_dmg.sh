#!/usr/bin/env bash
# Compatibility shim. The canonical build now lives at the repository root so
# the app, DMG and icon all land in one place.
#
#   ./build_dmg.sh              from the repo root
#   lumen-rs/build_dmg.sh       same thing, kept for existing muscle memory
#
# Output: ../dist/Lumen.app and ../dist/Lumen.dmg
set -euo pipefail
exec "$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)/build_dmg.sh" "$@"
