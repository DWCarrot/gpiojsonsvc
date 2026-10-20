# GPIO refactor implementation plan

Based on gpio-refactor-two-layer-design.md, including the agreed poll_events API,
configuration defaults, exact initialized-name lookup, and omission of event sequence numbers.

1. **Facade and planning** — add GPIODevice/GPIOGroup/GPIOPin, typed errors/options,
   implementation-specific operation builders, private mapping/grouping helpers;
   replace the libgpiod-shaped trait family with private concrete RAII methods.
2. **Real GPIO and simulator checks** — implement cross-chip acquisition, batches,
   metadata, single-owner nonblocking event polling and release; add gpio-sim
   integration coverage using the existing externally managed fixture.
3. **In-memory GPIO** — implement shared fixture state, ownership, snapshots,
   lifecycle/operation records, input injection, failure injection and event wakes.
4. **Caller and service migration** — move chip/batch knowledge out of sessions;
   migrate init/get/set/query/sequences/reactor/runtime; remove XML backend,
   watcher tasks and CLI/file-log support; migrate caller tests to the in-memory GPIO.
5. **Validation and documentation** — run formatting/build/Rust/Python checks,
   simulator and executable smoke checks where prerequisites permit; document
   changed CLI, defaults, test commands and any skipped hardware cases.

Each step is validated before moving on. Service behavior and useful existing
regressions are retained; final output is verified by set-before-drop records,
not by post-release electrical levels. This plan will record progress and results.

## Progress and validation (2026-10-20)

1. Implemented the facade, typed errors/options, private catalog/layout, opaque
   group-bound pins, and shared operation planning/fanout. Replaced the old raw
   trait family with concrete private RAII wrappers. Isolated compile/tests passed.
2. Implemented RealDevice/RealGroup, metadata deduplication, cross-chip batches,
   nonblocking AsyncFd event polling, bounded chip rotation, cancellation-safe
   owned batches, deferred terminal errors and release. Three basic gpio-sim
   cases passed outside the sandbox. Three input/edge cases require root and
   were reported as runtime ignores.
3. Implemented MockDevice/MockGroup/MockProbe, snapshots, operation records and
   observer callbacks, ownership, input polarity/filtering/wakes and failure
   injection. Device-free contract tests passed.
4. Migrated sessions, sequences, reactor, transport fixtures, runtime and CLI.
   Two production executable/UDS cases passed against gpio-sim, including observed
   intermediate stepped-set values, query/exclusivity, disconnect, and SIGINT.
   The input-trigger smoke case is runtime-ignored pending a root run.
5. Updated README, architecture, protocol, mock-support docs and TODO. Formatting,
   build, all-target/all-feature Clippy, Rust tests and both Python suites are
   checked below. The root-only runtime checks remain an explicit acceptance
   item, rather than being counted as passing.

Validation so far:

- `cargo test --offline` outside the sandbox: 92 unit tests + 5 CLI tests +
  3 GPIO integration cases + 2 executable smoke cases passed; 4 root-only
  input/edge cases ignored.
- `cargo clippy --offline --all-targets --all-features -- -D warnings`: passed.
- `python3 tools/test_debug_client.py` outside the sandbox: 51 tests passed.
- `python3 tools/test_gpio_sim_dev.py`: 4 tests passed.
- A direct root-only test attempt with `sudo -n` could not start because sudo
  requires a password. No simulator pull was changed by that attempt.
- The sandbox hides simulator device access and rejects Unix socket writes;
  successful socket/basic-simulator results above came from the external run.

## Test migration accounting

The earlier named inventory in gpio-sim-test-feasibility.md predates the accepted
two-layer design. Caller behavior now runs against the in-memory GPIO instead
of requiring gpio-sim in every test. Replacement coverage is organized as follows:

| Previous area | Current replacement |
| --- | --- |
| Raw GPIO trait/value/config wrappers | Retired raw trait surface and unused APIs. The remaining concrete FFI operations are covered through tests/gpio_sim.rs; errno/name-prevalidation and Send bounds also have device-free checks. |
| XML parsing/serialization, watcher caching, persistence, file logs, mock CLI selection | Retired with the removed implementation; no XML/file-log assertions are retained as service requirements. |
| session compiled/batch identity, grouping, modes, duplicate read/write rules | src/gpio/tests.rs: exact names, aliases, catalog/group identity, empty plans, conflicts, callback fanout, stable chip ordering, partial failures and cleanup. |
| session initialization and execution | src/session/tests.rs: combined initial/final values, consumer rendering, unmapped/overlapping targets, invalid parameters before I/O, modes, exact names, result order and omitted-initial semantics. |
| session sequences/reactor | src/session/tests.rs: all-step prevalidation, ordered consumed plans, query/get while running, set-in-progress, stale wakes, cancellation, response failures, channel closure and event correlation. |
| query tests | Device contract tests cover full-name prevalidation, deduplication and alias metadata. Session and production smoke cases cover IDs, filters, pre-init querying, ownership and re-acquisition. |
| final-specific assertions | Mock operation records verify set-before-drop for disconnect and service shutdown, omitted-final no-op and release after final-write failure. No post-release electrical-level assertions. |
| app and transport | CLI/device validation tests, in-memory transport reader fixtures, real socket framing and runtime shutdown/socket cleanup. |
| executable XML smoke cases | tests/cli.rs retains device-free CLI checks; tests/smoke.rs uses the production executable with gpio-sim and concurrent physical observations. |

No topology lifecycle helper was invoked, and the externally managed simulator
was not started/reset/stopped. Integration tests lock the existing state file;
root input cases save/restore pulls after request release. Kernel overflow/loss
tracking, post-release levels, unused libgpiod API families, and XML-specific
implementation behavior are outside the accepted current contract.

Final checks after the event-reader review:

- `cargo test --offline --all-features`: 103 passed, 4 root-only cases ignored
  (92 unit, 5 CLI, 1 external mock-support, 3 real GPIO, 2 production smoke).
- `cargo build --offline`, `cargo fmt --all --check`, and
  `cargo clippy --offline --all-targets --all-features -- -D warnings`: passed.
- `git diff --check`: passed.
- Root event validation can use the already-built executables printed by
  `cargo test --all-features --test gpio_sim --test smoke --no-run`. Run each
  executable manually with sudo and `GPIOJSONSVC_REQUIRE_GPIO_SIM_INPUT=1`.
  The runner verifies the simulator before acquiring GPIO and restores saved
  pulls; it does not change topology lifecycle. This environment cannot supply
  the sudo password, so these four cases remain pending.

Implementation choices within the design: real and mock operation aliases use
shared pure planner types instantiated with their distinct pin types. No raw
FFI objects live in plans. The small concrete sys implementation is consolidated
in sys/mod.rs and event polling in real.rs instead of splitting helpers into an
additional events.rs. Both implementations retain their own execution/state.
