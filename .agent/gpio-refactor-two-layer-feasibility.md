# GPIO refactor: feasibility of two testing layers

Date: 2026-10-11. Updated: 2026-10-12 with the user's constraint decisions.
Assessment only; no service, test, dependency, or topology changes.

## Decision

**The proposed refactor is feasible.** A GPIO interface can own cross-chip pin
resolution, compilation, batches, requests, and event handling, while exposing
operations suitable for direct use by the reactor. Production uses libgpiod;
GPIO integration tests exercise that same implementation against gpio-sim.
Tests of callers use a small in-memory implementation of the new interface.

This changes the earlier [architecture proposal](gpio-sim-architecture.md):
remove the eleven libgpiod-shaped traits and the XML mock, but retain a small
substitution boundary at the new GPIO interface. Removing every GPIO abstraction
would conflict with the requested caller-test layer. Exact method signatures and
the choice of generics or trait objects belong to the next design discussion.

## Why the code supports this boundary

- `src/session/compiled.rs` contains pin modes, resolved locations, name lookup,
  trigger lookup, and grouping by configured device path. These are GPIO planning
  concerns and do not depend on reactor scheduling.
- `src/session/batch.rs` groups offsets and attachments by chip, preserves
  per-chip order, and rejects conflicting duplicate writes. It already contains
  device-free algorithms that can move into GPIO.
- `src/session/initialized.rs` constructs line settings, requests one group per
  chip, and retains requests and final batches. GPIO resource ownership can move
  with those responsibilities; the reactor retains connection state and request
  correlation.
- `src/session/execute.rs` mixes GPIO batch compilation/application with protocol
  validation and response construction. Moving it requires separating GPIO
  plans/results/errors from `TargetSelector`, `PinValuePayload`, and
  `SessionError`; relocating files alone would retain the coupling.
- `src/session/reactor.rs` currently reads request fds and borrowed edge buffers
  directly. Event delivery needs to be part of the new substitution boundary so
  caller tests can inject events without implementing libgpiod objects or real
  GPIO request fds.
- `src/session/query.rs` inspects lines without requesting them. The new boundary
  must also support metadata inspection before init and across other owners.
  Query selection and JSON response formatting can remain above GPIO.

Pin-map keys remain exact strings. A GPIO location comes from the configured
device and offset, never from interpreting a key such as `GPIO1_B5`.

## Testing split

| Test subject | Implementation used | Evidence |
| --- | --- | --- |
| GPIO planning and validation | Shared pure GPIO code | Exact mapping, grouping, duplicate detection, get order, complete validation before I/O |
| Production GPIO behavior | New GPIO module -> libgpiod -> gpio-sim | Requests, initial values, reads/writes, cross-chip routing, busy lines, metadata, release, input edges and event draining |
| Reactor and other callers | In-memory implementation of the new GPIO interface | Responses, correlation, sequences, cancellation, injected events/errors, shutdown, calls and state after each operation |

The first row is part of the GPIO testing layer and needs no devices. Only its
integration cases require gpio-sim. Keep a small end-to-end production smoke
suite against gpio-sim to check wiring between the layers.

The in-memory implementation needs values, configuration/ownership sufficient
for the tested contract, an event queue, deterministic error injection, and a
simple way to observe operations. Snapshots show resulting state; operation
observations also distinguish repeated identical writes and record ordering
through release. A retained test inspection handle should survive the caller's
resource teardown. XML persistence, polling watchers, and libgpiod
settings/buffer objects are unnecessary.

**User preference:** keep operation observation simple; no file log is required.
An in-memory `Vec<Operation>` is sufficient. A synchronous callback receiving
owned operation records is another suitable choice: the test can collect them
into its own vector or check them as they occur. Include set and request-drop
notifications so the test can verify ordering after teardown. The callback's
thread bounds and invocation location will follow the chosen ownership design;
do not require `Send + Sync` merely for logging. Exact callback/record types are
deferred to interface design.

Prefer shared pure planning types and logic where practical, with the mock
substituting resource/I/O behavior. Independently reimplementing compilation in
the mock risks testing a different set of validation and ordering rules. Small
contract cases exercised against both implementations can check their agreement;
the mock is not evidence of kernel behavior.

## Constraint decisions and remaining design work

1. **Cross-chip operations are sequential.** Linux requests are tied to a chip.
   The new module can hide grouping but cannot provide an atomic operation or
   snapshot across chips. Validate all names, modes, and values before applying
   a batch; a runtime failure on a later chip can still leave earlier writes
   applied. **User decision:** accept those writes as applied and perform no
   rollback, compensating writes, or other recovery for that partial batch.
   This is not a feasibility blocker. Ordinary RAII release of acquired requests
   on failed initialization still applies. Plan ownership/lifetime remains a
   topic for interface design. [Kernel GPIO
   character-device API](https://docs.kernel.org/userspace-api/gpio/chardev.html),
   [line requests](https://www.kernel.org/doc/html/latest/userspace-api/gpio/gpio-v2-get-line-ioctl.html).
2. **Event redesign is deferred to interface design.** The user identifies FFI
   `Send`/`Sync` constraints and gathering event content from GPIO resources as
   the key issue. Current code has `unsafe impl Send` for `SysChip`,
   `SysLineRequest`, and `SysEdgeEventBuffer`, with no `Sync` implementation:
   these owning wrappers are currently `Send + !Sync`, rather than
   `Sync + !Send`. `SysEdgeEvent` borrows its buffer and is neither `Send` nor
   `Sync`. libgpiod requires serialized access to each object and also prohibits
   concurrent use of a buffer and its associated events. [libgpiod thread
   rules](https://libgpiod.readthedocs.io/en/master/core_api.html),
   [buffer/event lifetime rules](https://libgpiod.readthedocs.io/en/master/core_edge_event.html).

   A candidate direction is one owner reading the request and buffer, copying
   needed event fields into owned Rust records, and passing those records to
   callers. Borrowed FFI events need not cross tasks or threads. If a future
   wrapper is genuinely `!Send`, create, use, and drop it within a local task or
   dedicated owner thread, passing commands and owned results across the
   boundary. No ownership/execution model is selected here.

   The redesign should address the current stale-readiness/blocking-read risk
   and borrowed-fd teardown lifetime as part of that ownership model; no patch
   to the current event mechanism is requested at this stage. [Kernel
   edge-event read semantics](https://docs.kernel.org/userspace-api/gpio/gpio-v2-line-event-read.html).
3. **Preserve useful error context.** The existing system wrapper converts many
   errno failures into strings. Typed causes and device/line context would let
   both implementations express the new contract without substring matching.
   Missing offsets need explicit validation; `EINVAL` alone does not identify a
   missing line.
4. **Omitted initial remains unspecified.** The existing feasibility notes record
   this decision. Tests must supply `initial` or explicitly set a pin before
   asserting its output value. README/protocol preservation claims still need
   correction during implementation.
5. **Final-value coverage is split by layer.** **User decision:** the GPIO module
   provides no guarantee about output values after `LineRequest` is dropped. Tests asserting a
   post-drop final level can be ignored; ownership release/re-acquisition tests
   remain useful. The saved [release experiment](gpio-sim-release-experiment.md)
   found that simulator values follow the current pull on request release.
   [Kernel request lifetime](https://www.kernel.org/doc/html/latest/userspace-api/gpio/gpio-v2-get-line-ioctl.html).

   At the caller layer, record and verify that the final `set` operation, with
   the intended target/value, occurs before the request-drop notification.
   Keep the recorder accessible after teardown. This verifies the caller's
   final-application ordering without asserting a retained electrical level or
   requiring a file log, a physical pre-release observer, or a teardown delay.

## Simulator prerequisites and changes since the old notes

The existing manually prepared two-chip, eight-lines-per-chip topology is enough
for the current cases. gpio-sim exposes the same character-device interface as
hardware and separate sysfs pull/value controls, allowing physical observations
while the service owns a line. It validates the software/kernel path, without
establishing board-specific electrical or timing guarantees. [Kernel simulator
documentation](https://docs.kernel.org/admin-guide/gpio/gpio-sim.html).

The old feasibility/architecture documents describe root-only input injection.
The **current** `tools/gpio_sim_dev.py` and development documentation grant device
access as `0660` and sysfs pull access as `0664` to the selected group; `set_level`
has no root check. Input tests should check actual write access. An already
created topology may retain older permissions, so helper source does not prove
that every live control is writable. Topology start/reset/stop remains manual
and privileged.

GPIO integration tests need verified simulator discovery, a shared cross-process
topology lock, deterministic setup, restoration of changed pulls, bounded waits,
and complete request/child cleanup. Report missing prerequisites as runtime
ignores in ordinary development and failures in a required integration run.
Caller tests remain runnable without simulator devices. Current unconditional
libgpiod build/link prerequisites still apply unless separately changed; device
independence does not itself provide portable builds.

## Scope of this assessment

Reviewed the three gpio-sim reports, current helper/development documentation,
and active GPIO/session/application code; checked kernel documentation for the
simulator, request lifetime, and event reads. The earlier eight-case release
probe is historical evidence, not a new run. No live GPIO operations or tests
were performed for this assessment. The rewritten implementation and test suite
still need validation after their design is agreed.

Next discussion: choose GPIO resource ownership and FFI thread boundaries, the
scope of compilation and batch types, metadata/event delivery, and the simplest
mock inspection/callback mechanism. Cross-chip recovery and post-drop level
guarantees are not required. Caller final-set-before-drop ordering is the chosen
test criterion. No API signatures are selected here.
