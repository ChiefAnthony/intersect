#!/usr/bin/env bash
# Check both Cargo workspaces: the root crates and the standalone Rune desktop app.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
UI="$ROOT/apps/intersect-ui-rune"

echo "==> root workspace: cargo fmt --all --check"
(cd "$ROOT" && cargo fmt --all --check)

echo "==> root workspace: cargo clippy --workspace --all-targets -- -D warnings"
(cd "$ROOT" && cargo clippy --workspace --all-targets -- -D warnings)

echo "==> root workspace: cargo test --workspace"
(cd "$ROOT" && cargo test --workspace)

echo "==> root workspace: cargo build --bin intersect"
(cd "$ROOT" && cargo build -p intersect-cli --bin intersect)
TARGET_DIR="${CARGO_TARGET_DIR:-target}"
case "$TARGET_DIR" in
    /*) ;;
    *) TARGET_DIR="$ROOT/$TARGET_DIR" ;;
esac
export INTERSECT_BIN="$TARGET_DIR/debug/intersect"

echo "==> apps/intersect-ui-rune: cargo fmt --check"
(cd "$UI" && cargo fmt --check)

echo "==> apps/intersect-ui-rune: cargo clippy --all-targets -- -D warnings"
(cd "$UI" && cargo clippy --all-targets -- -D warnings)

echo "==> apps/intersect-ui-rune: cargo test"
(cd "$UI" && cargo test)

echo "==> apps/intersect-ui-rune: live daemon end-to-end"
(cd "$UI" && cargo test -- --ignored)

echo "ALL CHECKS PASSED"
