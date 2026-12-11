# Intersect

Two Cargo workspaces live in this repository:
- Root (`Cargo.toml`): 8 crates (`intersect-domain`, `intersect-engine`, `intersect-memory`, `intersect-agents`, `intersect-exec`, `intersect-protocol`, `intersect-daemon`, `intersect-cli`).
- Desktop app (`apps/intersect-ui-rune/Cargo.toml`): standalone Rune UI client depending only on `intersect-domain` and `intersect-protocol`.

## Verification
Run `./scripts/check-all.sh` before finishing. It checks formatting, clippy (`-D warnings`), workspace tests, architecture and design-system guard tests, and live daemon end-to-end tests.

## Protocol Freeze
Protocol v1 (`crates/intersect-protocol`) is frozen. Every wire change must be strictly additive (`#[serde(default, skip_serializing_if = "...")]`) so legacy v1 JSON keeps round-tripping byte-for-byte.
