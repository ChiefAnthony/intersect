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

echo "==> apps/intersect-ui-rune: cargo fmt --check"
(cd "$UI" && cargo fmt --check)

echo "==> apps/intersect-ui-rune: cargo clippy --all-targets -- -D warnings"
(cd "$UI" && cargo clippy --all-targets -- -D warnings)

echo "==> apps/intersect-ui-rune: cargo test"
(cd "$UI" && cargo test)

echo "ALL CHECKS PASSED"
