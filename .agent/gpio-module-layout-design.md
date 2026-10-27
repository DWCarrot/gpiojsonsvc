# GPIO module and ownership revision

The [2026-10-26 operation revision](gpio-without-layout-design.md) supersedes
Layout storage, builder put signatures, and duplicate-target callback semantics
in this document. It is implemented; the older descriptions below are historical.


Date: 2026-10-24

Status: implemented 2026-10-25 following review.

Source: the `Date: 2026-10-24` / `module` section of
`ideals/gpio-refactor-two-layer.ideals.md`. This proposal supplements the
existing two-layer design and supersedes its concrete module/ownership layout.

## Assessment

The proposed structure is feasible. The important changes are backend-specific
pin representations, per-chip resource ownership, and removing the shared
`PlanPin` abstraction that currently forces both backends into `(group, slot)`.
Moving files alone would not achieve these changes.

Keep the existing public GPIO traits and their method signatures. `GPIOPin`
remains a method-free trait with Clone, Debug, Eq, Hash, Send, Sync, Unpin and
'static bounds. Names and physical locations remain implementation details.

## Module layout

```text
gpio/
  mod.rs                 public traits, module declarations, type re-exports
  types.rs               values, options, errors and owned events
  compiled.rs            private mapping validation and immutable init metadata
  init.rs                pure init compiler used by concrete backend builders
  sys/
    mod.rs               SysGPIODevice, SysGPIOGroup and GPIO trait implementations
    pin.rs               SysGPIOPin and private immutable PinInner
    operation.rs         real init/get/set builders and native value buffers
    wrapper.rs           existing public thin libgpiod RAII wrappers
  mock/
    mod.rs               MockGPIODevice, MockGPIOGroup and GPIO trait implementations
    pin.rs               MockGPIOPin identity
    operation.rs         mock init/get/set builders
    state.rs             fixture, probe, snapshots, recording, failure injection
  tests.rs               shared behavioral contracts
```

Move `interface.rs` contents into `gpio/mod.rs`, including the GPIOPin trait
currently in `types.rs`. Move `real.rs` into `sys/`; move the current raw
`sys/mod.rs` to public `sys/wrapper.rs`. Convert `mock.rs` into a directory.
Preserve the mock's existing test/test-support feature gate.

Use SysGPIODevice, SysGPIOGroup and SysGPIOPin for the production backend,
and MockGPIODevice, MockGPIOGroup and MockGPIOPin for the mock backend.
Operation implementations follow the same naming: SysGPIOInitOperation<A>,
SysGPIOGetOperation<A>, SysGPIOSetOperation<A>, and the corresponding MockGPIO*
types. Public trait names remain GPIODevice, GPIOGroup, GPIOPin, InitOperation,
GetOperation and SetOperation. Raw wrapper names such as LineRequest stay unchanged.
Production construction becomes `gpio::sys::SysGPIODevice`; raw wrappers become
`gpio::sys::wrapper::LineRequest`. Update repository callers directly, without
compatibility aliases unless an external API compatibility requirement is identified.

## Real backend ownership

Illustrative private fields, not a complete implementation:

```rust
pub struct SysGPIOPin {
    slot: usize,
    offset: u32,
    inner: Weak<PinInner>,
}

struct PinInner {
    name: String,
    direction: Direction,
}

struct ChipInner {
    request: Request,
    event_buffer: Option<wrapper::EdgeEventBuffer>,
    pins: PinOffsetMap,
}

struct PinOffsetMap {
    inner: HashMap<u32, Arc<PinInner>>,
}

pub struct SysGPIOGroup {
    id: u64,
    chips: Vec<ChipInner>,
    // Event cursor, deferred error and disabled state remain group-wide.
}
```

`slot` indexes chips, not individual pins. `offset` remains the native u32 line
offset. Each successful creation constructs fresh PinInner allocations owned
only by its group. PinInner contains no FFI resource, mutex or mutable state.
Returned pins and events hold Weak references, so they cannot retain requests.

PinOffsetMap is a private sys implementation detail that owns the offset-to-pin
mapping. Initially it wraps HashMap without changing lookup behavior. Provide
only the operations needed by the backend: construction, insertion during group
creation, lookup by u32 offset, and iteration over offset/pin pairs for name
lookup and plan metadata construction. Lookups return borrowed Arc<PinInner>
values; iteration exposes neither the backing map nor its concrete iterator type.
Do not expose the inner field outside the wrapper implementation or implement
Deref to HashMap. This keeps future storage optimizations local to PinOffsetMap.
Iteration order is unspecified; chip execution order and callback semantics must
not depend on it. Replacing the storage must preserve each PinInner allocation's
identity and the group's ownership of its strong references.

Keep the existing Request enum: plain LineRequest for non-event chips,
AsyncFd<LineRequest> for event chips. Allocate an event buffer only for chips
with edge detection. This adds one buffer per event-enabled chip compared with
the current single shared buffer; it is an ownership simplification, not an
assumed performance improvement.

Do not retain wrapper::Chip after successfully requesting lines. This lifetime
is supported by libgpiod 2.x and the kernel GPIO v2 API:

- The [libgpiod chip API](https://libgpiod.readthedocs.io/en/master/core_chips.html)
  gives the returned request its own release operation.
- The [request API](https://libgpiod.readthedocs.io/en/master/core_line_request.html)
  documents a request-owned descriptor, closed by gpiod_line_request_release.
- The [kernel GPIO v2 documentation](https://docs.kernel.org/6.14/userspace-api/gpio/gpio-v2-get-line-ioctl.html)
  explicitly states that closing chip_fd has no effect on existing line requests.
- The [libgpiod request implementation](https://raw.githubusercontent.com/brgl/libgpiod/master/lib/line-request.c)
  stores its own descriptor and copied chip name, without a chip object pointer;
  [chip close](https://raw.githubusercontent.com/brgl/libgpiod/master/lib/chip.c)
  closes only the chip descriptor and frees the chip object.

Consequently reads, writes and edge reads remain valid through LineRequest after
Chip is dropped. Chip-level operations such as line-info watching would require
an open Chip, but they are outside this group's current responsibilities.

### Name lookup without a names map

Remove SysGPIOGroup.names. Preserve GPIOGroup::pin(name) by scanning each chip's
pin entries and comparing PinInner.name with the exact initialized name. Return
a weak handle using the matching chip index and offset, or UnknownPin.
This costs O(number of initialized pins) per name lookup and avoids the separate
index and duplicated name storage. Direct get/set, batch execution and event
routing still use slot/offset and do not perform name searches.

Only initialized names participate; an uninitialized alias remains UnknownPin.
The current service receives handles through init callbacks, while tests also
use pin(name), so retaining the method avoids an unrelated interface change.
Removing names from PinInner as well would require removing this method or
keeping an alternative name index; that is not proposed here.

### Minimal PinInner metadata

Store name and direction, not the full Options value. Direction supports the
existing facade policy of rejecting reads of output pins and writes of input
pins before I/O. This is facade validation, not a claim that libgpiod cannot read
outputs. Builders capture this direction in their independent validation metadata.

Bias, drive, active-low and initial value are needed when constructing line
settings; libgpiod/kernel configuration handles subsequent operations. Edge
configuration determines request registration and buffer allocation during
creation; delivered events do not need the original options for conversion.
Retain full options in init planning only, then discard them after acquisition.
The mock may retain more configuration to simulate behavior and report snapshots.

## Pin identity and membership

Retain group membership validation. A chip slot and offset alone cannot identify
a group; accepting a foreign or stale pin could operate on another request.

For real direct operations:

1. Look up `chips[pin.slot]` with checked indexing.
2. Find the strong PinInner at `pin.offset`.
3. Compare its allocation identity with `pin.inner` using Weak::ptr_eq and
   Arc::downgrade. Reject mismatch with WrongGroup before I/O.
4. Check the stored direction before reading or writing.

Implement SysGPIOPin equality and hashing using allocation identity, with slot and
offset optionally included consistently in both. Do not upgrade Weak in Eq or
Hash. Equality and hash must remain stable after group drop because callers use
pins as map keys and mock records can outlive groups. Hash the data pointer,
never the pointed-to contents. Outstanding Weak references retain the allocation
control block, preventing its identity from being recycled while the pin exists.

Numeric group IDs remain useful for operation ownership and mock event queues.
Removing the pin macro does not require removing those IDs in this revision.

## Operation plans

Replace the shared GetPlan/SetPlan and PlanPin coupling with backend-specific
operation structs implementing the existing operation traits. Share only pure
helpers that remain useful without imposing real-chip storage on the mock.

Each get/set builder captures the originating group ID and immutable validation
metadata: pin identities as Weak references, permissions, and backend routing.
It owns no strong PinInner references and no requests. This metadata can be
shared between builders with Arc; it must not own the group's strong pin entries.

Builders validate identity and direction during put. For real operations, put
prepares per-chip offset arrays, native libgpiod values/read buffers, deduplication
indices and attachments. Execution verifies the operation's group ID before I/O
and uses those prepared arrays directly. Preserve zero extra Rust allocations
for successful prepared get/set and stack arrays for single-pin operations.

Recommendation: preserve existing behavior for builders surviving group drop:
they can still validate and append using captured metadata, but cannot be
executed on a different group. Weak::upgrade success is therefore not the builder
validation rule. There is no new public liveness method or Closed error contract.

Keep duplicate-read fanout, same-value write deduplication, conflicting-write
rejection, unchanged builder contents after rejected put, per-chip callback
behavior, and fail-fast writes without rollback. Init still delays all callbacks
until complete acquisition succeeds. Init plans retain device/catalog identity.

## Mock identity and state

The proposed name-based storage works with allocation identity:

```rust
pub struct MockGPIOPin {
    name: Weak<str>,
}

pub struct MockGPIOGroup {
    id: u64,
    inner: HashMap<Arc<str>, usize>, // name ownership and metadata index
    // Existing shared probe state and event lifecycle fields.
}
```

Allocate one fresh Arc<str> for each initialized name on each group creation.
Do not reuse the catalog's string allocation across groups. Map keys compare
string contents for name lookup; MockGPIOPin compares allocation identity for Eq and
Hash. Hash only the string's data address, not the fat pointer's metadata. These
are deliberately different equality rules.

Direct operations upgrade the Weak, look up the name, and compare allocation
identity with the stored key. Expired or foreign handles return WrongGroup.
Matching text alone must never accept a pin from another group. Group entries
and builder metadata record options and mock state routing privately.

Keep the existing shared mock state/probe mutex: it supports input injection,
snapshots and recording from outside the reactor. The no-mutex FFI requirement
does not prohibit this mock synchronization. Retain physical-location metadata
privately for alias validation, busy-line behavior, and existing chip failure
injection; the group-facing pin map can still be keyed by names.

Plans, event queues, operation records and probes must not retain the group's
strong string keys. After drop, recorded MockGPIOPin values still support equality
and hashing but cannot recover their names. For readable historical logs, store
an owned name alongside an operation's pin if needed; do not add a name accessor
to GPIOPin. Snapshots already use names independently of pin handles.

## Event polling and lifetimes

Keep `poll_events(&mut self, cx, limit)` returning owned facade events. Poll each
ChipInner's request and read into that chip's buffer. Resolve event offsets using
its pin map, then construct SysGPIOPin with Arc::downgrade. This replaces the current
linear scan through all layout entries for each event.

Split borrows of request, event_buffer and pins within ChipInner. Wrapper events
borrow the buffer only during conversion; no buffer reference or readiness guard
escapes the poll call. The returned event contains a weak pin handle and copied
kind/timestamp. The existing reactor select pattern remains valid: the polling
borrow ends before a selected command performs get/set.

Preserve bounded batches, chip fairness, stale-readiness handling, cancellation
safety and deferred terminal errors. SysGPIOGroup remains Send and !Sync with
exclusive FFI ownership; this structure requires no Arc<Mutex<FFI>>.

## Implementation stages (completed)

1. Move modules and update imports with existing behavior intact.
2. Introduce real per-chip ownership and weak pins; migrate real plans and events.
3. Introduce mock weak-name pins and independent plans; preserve probe behavior.
4. Remove obsolete shared pin/layout/batch machinery and update architecture docs.

Validate wrong-group pins/plans, stale handles after drop and recreation, stable
Eq/Hash after drop, request release despite surviving pins/plans/events, alias
behavior, callback fanout, allocation guarantees and final-set-before-drop
recording. Exercise event buffer routing and fairness with gpio-sim. Run the
Rust suite and formatting/Clippy checks; report any root-only cases not executed.

## Reviewed decisions

- Keep foreign/stale pin rejection and stable allocation-based pin identity.
- Retain numeric group IDs for plans; Weak handles identify individual pins.
- Use SysGPIO* and MockGPIO* names for concrete GPIO implementations.
- Remove the sys name index; retain exact-name lookup by scanning PinInner names.
- Retain only name and direction in sys PinInner, not full initialization options.
- Omit the retained Chip handle and allocate buffers only for edge-enabled chips.
- Preserve builders' behavior after group drop through independent metadata.
- Preserve existing mock physical semantics and observability while changing its
  group storage, rather than replacing the entire fixture/probe API this round.

## Implementation notes (2026-10-25)

Backend operation modules each own an immutable Layout with weak pin identities
and validation/routing metadata, shared by builders through Arc. Sys metadata
retains direction instead of full options; mock metadata retains its simulation
options. Numeric group IDs live in these layouts. Mock map values are indices
into metadata entries rather than another wrapper struct.

The old shared PlanPin macro and shared get/set planners were removed. Init
compilation remains a private pure helper behind distinct SysGPIOInitOperation
and MockGPIOInitOperation structs. Sys requests have independent per-chip
buffers, and mock observation/state lives in mock/state.rs.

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
