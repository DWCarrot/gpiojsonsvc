# Repository Guidelines

## Project Structure

`src/` contains the Rust service. The application and configuration are in `app.rs` and `config.rs`; protocol handling, session logic, scheduling, transport, and GPIO backends are organized into modules. `src/_archived/` holds older implementations. Integration tests are in `tests/`; Python debug clients and their tests are in `tools/`. Keep `docs/` for published references, usage and development guides, and the service architecture overview. Put module designs, implementation plans, research, and the backlog in `.agent/`. Sample Rock5B configuration and GPIO data are in `assets/rock5b/`; the systemd unit is in `systemd/`.

## Build, Test, and Development

- `cargo build` builds the service.
- `cargo run -- --mock /path/to/config.toml` starts it with the mock backend.
- `cargo fmt` formats Rust code.
- `cargo test` runs Rust unit and integration tests.
- `sudo env PATH="$PATH" CARGO_HOME="$HOME/.cargo" RUSTUP_HOME="$HOME/.rustup" RUSTUP_TOOLCHAIN=stable cargo test` runs unit and integration tests with root permission, for gpio-sim
- `python3 tools/test_debug_client.py` runs the debug client’s Python tests.

Linux builds require libgpiod 2.x development files, pkg-config, and libclang, including for mock usage; see `README.md` for build prerequisites. The real GPIO backend is available on Linux; use `--mock` for local runs without GPIO hardware.

## Style and Naming

Use standard Rust formatting with `cargo fmt`. Follow Rust naming conventions: `snake_case` for modules, functions, and variables; `UpperCamelCase` for types and traits. Keep code in the existing module structure and follow nearby patterns when extending protocol or backend behavior.

Write one imported item per Rust `use` statement, using its full path; do not group imports with braces. Apply the same rule to `pub use` re-exports. For example:

```rust
use std::collections::BTreeMap;
use std::collections::HashSet;
```

Separate type definitions (`struct`, `enum`, `union`, `trait`, and `type`), `impl` blocks, and function/method definitions with one blank line. This includes consecutive methods in traits and `impl` blocks. Blank lines between consecutive associated type declarations within a trait are optional; keep a blank line between the type declarations and the following method. Keep each item's doc comments and attributes directly attached to it, placing the separating blank line before them. Do not add blank lines immediately inside a block's opening or closing brace.

## Testing

Add Rust tests alongside the module under test or in `tests/` for integration behavior. Name tests for the behavior they verify, such as `rejects_unknown_pin`. Run `cargo test` after Rust changes and the Python test command after changing the debug client. Use the mock backend and fixtures for GPIO behavior that does not require hardware.

## Commits and Pull Requests

Recent commits use short, imperative summaries, sometimes with a scope or feature prefix (for example, `implement c-compatible interface...` or `new feature: ...`). Keep subjects concise and action-oriented. Pull requests should explain behavior changes, note configuration or protocol impacts, link related issues when available, and include test commands and results. Add screenshots or examples when they help explain a user-facing change.

## Configuration and Protocol

Document configuration in `docs/configuration.md` and summarize it in `README.md`, shared wire rules in `docs/api/protocol.md`, and module-specific objects in `docs/api/gpio.md` or the corresponding module reference. Keep them and relevant sample files aligned with changes to configuration, requests, or responses. Pin keys are exact strings; do not infer chip or line identifiers from their spelling.
