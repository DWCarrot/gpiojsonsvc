# GPIO operations without persistent Layout

Date: 2026-10-25

Status: implemented 2026-10-26 following approval.

This proposal revises the implemented [module design](gpio-module-layout-design.md).
It supersedes that design's Layout storage, operation API and append-after-group-drop
behavior. The 2026-10-26 clarification applies last-put-wins to get and set.

## Feasibility and constraint

Both backend Layout structs can be removed. Their fields duplicate information
already owned by the live group: sys PinInner supplies names/directions, pins
supply chip slots/offsets, and group construction determines chip order.
The group ID can be a direct field of GPIOGroup's concrete implementation.
Direction belongs to PinInner, not a single ChipInner field: one request can
contain both input and output pins.

The current builder interface is the constraint:

```rust
fn put(&mut self, pin: &Self::Pin, attach: A) -> GPIOResult<()>;
```

It receives neither the group nor ChipInner. It therefore needs either retained
validation metadata, metadata reachable through the pin, or a changed method
signature. Removing Layout without addressing this would move the same storage
elsewhere or defer validation until execution. Deferred validation would weaken
the guarantee that a sequence is fully validated before its first write.

## Recommendation: borrow the group only during put

Pass the group explicitly to each append. No group reference is stored in the
operation. Keep new_get_op/new_set_op to bind empty plans to a particular group
and allocate their chip batch vectors in initialization order.

Relevant trait changes (existing methods not shown stay unchanged):

```rust
pub trait GetOperation<A>: Sized {
    type Pin: GPIOPin;
    type Group: GPIOGroup<Pin = Self::Pin>;

    fn put(&mut self, group: &Self::Group, pin: &Self::Pin, attach: A)
        -> GPIOResult<()>;

    fn is_empty(&self) -> bool;
}

pub trait SetOperation<A>: Sized {
    type Pin: GPIOPin;
    type Group: GPIOGroup<Pin = Self::Pin>;

    fn put(&mut self, group: &Self::Group, pin: &Self::Pin,
        value: PinValue, attach: A) -> GPIOResult<()>;

    fn is_empty(&self) -> bool;
}

pub trait GPIOGroup: Send + Sized + 'static {
    type Pin: GPIOPin;
    type Get<A>: GetOperation<A, Pin = Self::Pin, Group = Self>;
    type Set<A>: SetOperation<A, Pin = Self::Pin, Group = Self>;

    // Existing group methods, including new_*_op, get/set and poll_events.
}
```

The explicit Sized bound supports the associated concrete group type. Current
callers use concrete generic groups; the existing API is already unsuitable for
trait objects because it has generic operation methods and associated families.
Neither operation attachments nor the temporary group borrow gain a 'static,
Send or Sync requirement.

Example:

```rust
let mut op = group.new_set_op();
op.put(&group, &pin, PinValue::Active, attachment)?;
// No group borrow survives put. The plan can wait in the sequence queue.
group.set_batch(op, callback)?;
```

For helpers already receiving `group: &G`, pass `group` rather than `&group`.
Update session/execute.rs and session/initialized.rs, along with tests. Sequence
and final-write plans remain owned values; their scheduling model does not change.

## Sys storage

```rust
pub struct SysGPIOGroup {
    id: u64,
    chips: Vec<ChipInner>,
    // Existing event cursor, deferred error and disabled state.
}

struct ChipInner {
    request: Request,
    event_buffer: Option<wrapper::EdgeEventBuffer>,
    pins: PinOffsetMap,
}

struct PinInner {
    name: String,
    direction: Direction,
}

pub struct SysGPIOSetOperation<A> {
    group_id: u64,
    chips: Vec<SetChipBatch<A>>,
}

struct SetChipBatch<A> {
    offsets: Vec<u32>,
    values: Vec<ffi::gpiod_line_value>,
    attachments: Vec<A>,
}

struct GetChipBatch<A> {
    offsets: Vec<u32>,
    values: Vec<ffi::gpiod_line_value>,
    attachments: Vec<A>,
}
```

Both batch types have one aligned offset, value and attachment per unique
target. Get uses its values array as the prepared native read buffer. Neither
batch type needs attachment indices or duplicate-target callback fanout.
SysGPIOPin remains slot/offset/Weak<PinInner>. PinOffsetMap remains the private
HashMap wrapper. There is no second per-pin table and no names map. Remove sys
Layout, its Entry type, the layout-wide weak-pin vector, and ChipBatch.slots;
offsets are sufficient to deduplicate within a chip.

Use a single private group validation helper for direct get/set and builder put.
It checks the slot and offset, compares pin allocation identity against the
PinOffsetMap entry, checks direction, and returns a borrowed PinInner for errors.
Put performs the following steps before changing its batch:

1. Compare operation.group_id with group.id; reject WrongGroup on mismatch.
2. Validate the supplied pin against that group and the requested direction.
3. Select the batch by pin.slot and find pin.offset in its offsets array.
4. For set, append a new target or replace the existing target's native value and
   attachment. For get, append a new read target or replace the existing
   target's attachment while retaining its read-buffer slot.

### Repeated reads and writes: last put wins

Clarified 2026-10-26: this replacement rule applies to get as well as set.

Within one set operation, a later successful put to the same pin replaces both
the prepared value and its attachment, even if the value is unchanged. Drop the
previous attachment during replacement; do not invoke its callback. Execution
performs one write for that target and reports its result only to the retained
attachment, subject to the existing fail-fast behavior for later chips.

Keep the target's original array position when replacing it. Replacement does
not change chip execution order or introduce a callback ordering guarantee.
Validate group ownership, pin membership and direction before changing anything;
a rejected put must preserve the previous valid value and attachment.

There is no ConflictingWrite error for repeated sets under this contract. Remove
that error variant if no other use remains. This explicitly supersedes the
previous same-value fanout/conflicting-value rejection rule in earlier designs.
It applies within one operation only; separate scheduled operations still execute
separately. Duplicate init locations remain invalid.

Within one get operation, a later successful put to the same pin replaces its
attachment. Drop the previous attachment immediately without a callback. Read
the target once and report its result only to the latest attachment, subject to
the same fail-fast chip behavior. Preserve the original target position, and
validate before replacement so rejected appends leave the old attachment intact.
This supersedes the earlier repeated-read callback fanout contract.

Caller adapters that require several protocol results from one physical read
must aggregate those result destinations into the single retained attachment
before building the GPIO operation. Audit overlapping read selectors during
implementation so this GPIO contract change does not silently omit protocol
results. Such caller-side aggregation is distinct from GPIO retaining every put.

Set/get execution checks the group ID, then uses the prepared slices against the
group's chip vector. No group metadata is cloned and no extra Rust buffer is
allocated during successful execution. Group membership/direction cannot change
within an instance under the current API, so validated plans stay valid until
consumed. Any future reconfiguration API would need invalidation semantics.

Keep the group ID once on SysGPIOGroup, not duplicated on every ChipInner.
A group-level plan can span chips and can also be empty; neither case benefits
from a per-chip group ID. Constructors remain private and IDs remain unique.

## Mock storage

Keep MockGPIOPin as Weak<str>; no extra owner or permission fields are needed in
its handle. Replace the current name-to-layout-index map with actual entries:

```rust
pub struct MockGPIOGroup {
    id: u64,
    chips: Vec<String>, // stable mock device paths in acquisition order
    inner: HashMap<Arc<str>, MockGroupEntry>,
    // Existing shared state, created flag and event state.
}

struct MockGroupEntry {
    chip: usize,
    offset: u32,
    direction: Direction,
}
```

The map owns only successfully acquired entries; insert ownership immediately
when a line is acquired, with no fallible gap between acquiring and tracking it.
This allows Drop to release partially created groups by iterating their entries.
The shared fixture's Line.info remains the source for active-low, bias, drive
and edge configuration used in simulation/snapshots. Full init Options need not
also live in each group entry.

During put, compare group IDs, upgrade the pin's weak name, look up the entry,
compare the stored key's allocation identity, and check direction. Borrowing the
name for lookup does not retain it in the completed operation.

Mock chip batches hold deduplicated offsets, weak pins for records and logical
values. Both get and set batches store one replaceable attachment per target.
Execution finds the corresponding fixture line
using the group's chip path and each offset. Adapt private state lookup helpers
to this routing; mock execution may allocate for records as before. The mock has
no sys-style zero-allocation requirement.

Keep the existing per-chip execution order, injected chip failures, alias/busy
semantics, event queues keyed by group ID, snapshots and observers. Group drop
removes state ownership before publishing its Dropped record. No record or plan
owns strong group name keys. This removes the mock Layout and its parallel
entries/pins arrays instead of hiding them under another shared struct.

## Lifetimes and behavioral change

The short borrow during put ends before the caller stores the plan or polls
for events. SysGPIOGroup remains Send + !Sync. Plans with Send attachments remain
Send because they contain owned batch data, not references to the group.
No Arc<Mutex<FFI>> is required; no request ownership leaks into plans.

A plan and its pins may still outlive their group, and pin Eq/Hash remains stable.
However, appending requires the originating live group. After its drop there is
no valid group argument to supply; supplying a replacement returns WrongGroup.
This intentionally replaces the current append-after-drop guarantee. Existing
fully prepared plans are still safely droppable after group drop and cannot
execute on replacement groups. The service does not append after release, so its
normal sequence and final-set behavior is unaffected.

Do not retain `&SysGPIOGroup` in the builder: that would hold a borrow across
scheduled execution, prevent mutable event polling while plans survive, and
make a plan containing that shared reference require SysGPIOGroup: Sync to be
Send. Moving a group and a plan borrowing it into the reactor would also require
a different ownership structure. A raw pointer or Weak<ChipInner> with FFI
ownership does not solve these lifetime/threading requirements.

## Alternatives if put's signature must remain unchanged

- Enrich sys PinInner with group_id and upgrade the weak pin inside put. Store
  only group_id/chip count in the operation. This removes sys Layout, but append
  after group drop fails. It also cannot provide direction/group identity through
  the current mock Weak<str> handle. Mock would need a richer weak pin target or
  separately shared lookup metadata.
- Copy group ID/direction into each handle. This can retain validation after
  drop, but changes both minimal handle designs and loses name diagnostics after
  weak metadata expires unless names are also retained.
- Pass the operation to a group append method instead of passing the group into
  put. This provides the same short-borrow ownership model, with a larger change
  to where builder behavior appears in the common interface.

The explicit group parameter is recommended because it preserves current pin
representations and puts validation at the group that owns the authoritative
metadata. Whether its API/behavior tradeoff is desirable is a review decision.

## Temporary initialization data

The compiled.rs Layout serves a different purpose: grouping init entries before
any request exists. ChipInner cannot replace it at that point. Temporary grouping
data is still necessary, but it need not be an Arc or survive acquisition.

Replace InitPlan::finish's `(Arc<Layout>, Vec<A>)` with owned grouped entries:
`Vec<InitChip<A>>`, each holding a device path and `Vec<InitLine<A>>` containing
name, offset, options and attachment. Preserve first-appearance chip order and
validate all names/duplicate locations before acquiring requests. Allocate the
group ID in create after checking catalog ownership and empty-init validity.

During acquisition, build live group entries and collect pending (pin, attachment)
pairs. Invoke callbacks only after all acquisitions and event registrations
succeed; RAII cleans up on failure without callbacks. Callback ordering remains
unspecified, as in the facade contract. This removes the third Layout type and
parallel attachments array without pretending initialization needs no data.
Catalog and its device identity remain immutable device-owned configuration.

## Implemented migration and validation

1. Change the builder signatures and associated-group bounds; adapt callers.
2. Replace sys metadata lookup with group validation; simplify prepared batches.
3. Move mock entry data into the group map; adapt state lookup/drop/recording.
4. Replace initialization Layout with owned grouped init entries.
5. Remove obsolete Layout types and tests for appending after group drop.
6. Implement last-put-wins get/set attachments in both backends; replace
   conflict/fanout tests and update the shared contract documentation. Adapt
   callers that need multiple result destinations for a single pin.

Add coverage for wrong-group arguments at put, foreign pins, unchanged plans
after rejected appends, scheduled plans coexisting with event polling, strong
owner expiry, stable hashes and rejection after recreation. Retain sequence
prevalidation, final-write-before-drop, caller result completeness, init-failure cleanup,
native read validation and allocation regression tests. Add same-value and
different-value set replacement tests and repeated-get replacement tests. Verify
that replaced attachments are dropped without callbacks, that each executed
target reports only to its retained attachment, and that invalid appends preserve
the previous attachment/value.
Run formatting, Clippy,
the Rust suite and gpio-sim tests, reporting any unavailable root-only validation.

## Implementation notes

Both backend operation modules use a private ChipBatch with aligned offsets,
values and attachments for get and set; mock batches additionally retain weak
pins for recording. The two batch shapes are identical after the repeated-get
clarification, so separate GetChipBatch/SetChipBatch structs are unnecessary.
No GPIO Layout structs remain. InitChip/InitLine values own attachments during
acquisition and are consumed before create returns. Mock name-map values are
actual entries rather than indices into a parallel metadata table.

Session read compilation aggregates response positions into Vec<usize>
attachments, so a protocol request such as [IN2, IN, IN2] still returns all three
results from two GPIO reads. Tests cover replacement, immediate attachment drop,
rejected appends, retained plans during polling, and resource release.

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

## Offset lookup in batches (2026-10-26)

Each sys/mock ChipBatch now owns a private PinOffsetIndex mapping u32 offsets to
usize positions in its aligned vectors. Like PinOffsetMap, it hides its initial
HashMap representation behind get/insert methods so storage can be optimized
later. It stores only batch positions, not PinInner owners. The two backends
share this small storage wrapper while retaining their own operation types.

Duplicate detection uses the index during put. A new offset records the next
vector position; an existing offset replaces the value/attachment at its original
position. Hash iteration never determines execution or callback order. The
additional index allocates only during construction, preserving the successful
execution allocation guarantee. Last-put-wins semantics remain unchanged.

### Shared generic offset map

PinOffsetMap<T> in gpio/offset_map.rs now provides both roles: Arc<PinInner>
values for sys chip ownership and usize values for sys/mock batch indices.
PinOffsetIndex and the pin-module-specific map were removed. Lookup returns a
borrowed value; batch builders copy the usize. Default does not require T: Default.
Insertion retains the existing unique-offset invariant, and iteration order is
unspecified. Batch vector order and last-put-wins behavior remain unchanged.
