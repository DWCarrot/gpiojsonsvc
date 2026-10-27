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


## Follow-up: thin sys wrappers and prepared native buffers (2026-10-21)

- Moved GPIO option, metadata, value, and owned-event conversion out of sys.
  Its wrappers now expose libgpiod object methods/native types, RAII, checked
  caller-provided slices, and error conversion. Event records borrow their C
  buffer; the real group copies them straight into the public event batch.
- Get/set builders prepare chip groups, deduplicated offsets, native value/read
  buffers and callback indices during `put`. Real operations select native
  libgpiod integers; the mock selects PinValue through the shared pure planners.
  No temporary grouping or value-conversion vectors are built at execution.
- Single-pin real get/set uses stack arrays. Raw read data is validated for the
  entire chip before success callbacks, with a regression for invalid sentinel
  values, duplicate callbacks, and stopping later chips.
- The new gpio-sim allocation test passed: successful prepared cross-chip get/set
  and single-pin get/set allocate zero additional Rust buffers during execution.
  Counting excludes operation construction and other test threads. User callbacks,
  failure construction, and mock recording are not covered by that guarantee.
- `cargo test --offline --all-features` outside the sandbox: 105 passed,
  4 root-only cases ignored (93 unit, 5 CLI, 1 external mock-support,
  4 real GPIO and 2 executable smoke cases).
- `cargo clippy --offline --all-targets --all-features -- -D warnings` passed.
  Root input/edge execution remains pending, as recorded above.

## Follow-up: backend modules and weak pins (2026-10-25)

Implemented the reviewed [module revision](gpio-module-layout-design.md):

1. Moved traits into gpio/mod.rs, raw wrappers into sys/wrapper.rs, production
   implementation into sys/, and mock implementation into mock/. Concrete GPIO
   types now use SysGPIO*/MockGPIO* names; updated all repository callers.
2. Added per-chip request/buffer ownership, private PinOffsetMap, weak sys pins,
   and minimal name/direction PinInner. Group name lookup scans initialized pins.
3. Replaced shared get/set planners and PlanPin with backend-specific operation
   structs. Shared pure init compilation remains behind distinct init types.
   Mock pins use weak group-owned names; probe state and observation are separate.
4. Added ownership/identity regressions and updated architecture documentation.

## Validation (2026-10-25)

- `cargo test --offline --all-features` outside the sandbox: 109 passed,
  4 root-only input/edge cases ignored. This includes 96 unit tests, 5 CLI tests,
  4 gpio-sim cases, 1 external mock-support case, 2 service smoke cases and
  1 compile-fail doctest.
- Existing gpio-sim allocation checks passed for prepared cross-chip operations
  and direct single-pin operations. Extended release/reacquisition coverage
  rejects stale sys handles and plans while preserving old handle hashes.
- Mock regression tests verify weak name expiry despite retained plans/events/
  records, stable identity after drop, and rejection by replacement groups.
- Formatting, strict all-target/all-feature Clippy and diff whitespace checks
  passed. No simulator topology lifecycle operations were performed.
- Running the gpio-sim executable with `sudo -n` could not proceed because sudo
  requires a password. Root input/edge and trigger smoke validation remains
  pending; the normal-user run does not validate those paths.

## Follow-up: operations without Layout (2026-10-26)

Implemented [the approved revision](gpio-without-layout-design.md), including the
last-put-wins clarification for both get and set:

- Removed all three GPIO Layout types. Initialization consumes owned InitChip /
  InitLine entries, while live sys/mock groups own authoritative metadata.
- Both put methods now take a temporary group reference. Plans retain only their
  group ID and prepared batches; they never retain a group borrow.
- Each unique target has one aligned attachment; later puts replace it and sets
  also replace the value. Removed ConflictingWrite and obsolete fanout tests.
- Updated callers and aggregated repeated protocol read destinations into one
  attachment, preserving ordered protocol response values.

## Validation (2026-10-26)

- `cargo test --offline --all-features` outside the sandbox: 110 passed,
  4 root-only input/edge cases skipped (97 unit, 5 CLI, 4 gpio-sim,
  1 external mock, 2 service smoke, 1 compile-fail doctest passed).
- Sys prepared get/set and direct single-pin allocation checks passed, including
  latest-only read callbacks and replacement of a previously prepared write.
- Mock tests verify immediate destruction of replaced attachments, rejection of
  wrong groups/pins/directions without changing valid plans, and owned plans
  coexisting with mutable event polling. Repeated protocol read positions remain
  covered by the session round-trip test.
- `cargo fmt --all --check`, strict all-target/all-feature Clippy, and diff
  whitespace checks passed. Root-only event/input execution remains unverified
  in this run. No simulator lifecycle changes were performed.
