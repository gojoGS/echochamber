#!/usr/bin/env bash
# Build EchoChamber Desktop from this checkout in release mode and install it
# the same way install.sh does.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
exec "$SCRIPT_DIR/install.sh" --build "$@"
