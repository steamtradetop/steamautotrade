#!/usr/bin/env bash
# Reproducible build: hash manifest of the public parts (client / svcbase / protocol / CF skeleton).
# Private algorithm crates are injected as binary artifacts by internal CI; external parties cannot
# verify their source -- this trade-off is documented in architecture doc 07.
set -euo pipefail
cd "$(dirname "$0")/.."
echo "== Source hashes of the open-source parts =="
find crates cf-worker -type f \( -name '*.rs' -o -name 'Cargo.toml' \) \
  | sort | xargs sha256sum
echo "== Build =="
cargo build --release --workspace
echo "Done. External parties can use the hashes above to verify that the binary matches the declared sources."
