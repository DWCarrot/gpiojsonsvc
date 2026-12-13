# GPIO interface and two-layer testing design

The [2026-10-26 operation revision](gpio-without-layout-design.md) supersedes
Layout storage, builder put signatures, and duplicate-target callback semantics
in this document. It is implemented; the older descriptions below are historical.


Concrete implementation layout was revised on 2026-10-25; see
[gpio-module-layout-design.md](gpio-module-layout-design.md) for the implemented
SysGPIO*/MockGPIO* names, backend operation types, weak pin identities,
PinOffsetMap and per-chip event buffers. That document supersedes concrete
storage/module examples below; the public behavioral contracts still apply.

Date: 2026-10-13. Revised: 2026-10-21. Status: implemented; root-only event/input runtime validation pending.
See [implementation progress and test accounting](gpio-refactor-implementation-plan.md).

This document develops the [interface prototype](ideals/gpio-refactor-two-layer.ideals.md)
and the decisions in the [feasibility report](gpio-refactor-two-layer-feasibility.md).
It supersedes the earlier proposal to remove every GPIO abstraction and migrate
most caller tests to gpio-sim.

The 2026-10-17 revision keeps `GPIO` uppercase in Rust identifiers, makes
`GPIOPin` a trait, and confines `PinLocation` to implementation internals.
The 2026-10-18 revision makes all three operation builders traits with
implementation-specific associated types, and keeps `GPIOPin` free of a name
accessor. Callers retain name associations through init attachments.
The 2026-10-19 revision combines event readiness and reads in `GPIOGroup::poll_events`,
returning owned batches while the group directly owns its FFI resources.

## Assessment and selected changes

The prototype meets the intended boundary: the reactor works with configured
pins, operations, and groups; the GPIO implementation handles chip grouping and
libgpiod resources. Attachments give callers a way to correlate callbacks without
depending on chip execution order. Group-owned event readiness and reads allow
the reactor to serialize access through ownership without a shared FFI mutex.

The concrete proposal makes these changes to the sketch:

| Prototype | Concrete design and reason |
| --- | --- |
| `GPIOPin: Clone` and associated pin types everywhere | Keep a `GPIOPin` trait with implementation-specific handles; device, group, operations, and events carry the same associated pin type. |
| Operation traits | Keep InitOperation, GetOperation, and SetOperation as traits. Device/group generic associated types select implementation-specific builders; internal validation and planning helpers remain reusable. |
| All operation factories on device | Device builds init operations; the live group builds get/set operations, binding their plans to its pin layout. |
| `input` / `output` | Add explicit input edge detection, active-low configuration, and optional output initial value through typed option structs. |
| Callback as each pin is created | Publish init callbacks after all chip requests and event registrations succeed, avoiding callbacks containing handles to an ultimately failed group. |
| Attachments passed by value | Keep this: operations are consumed, callbacks receive owned attachments, and `A` need not implement `Clone`. |
| `set(..., value: GPIOPin)` | Correct the value argument to `PinValue`. |
| Unspecified event and metadata interfaces | Add group-owned polling that returns owned event batches, plus non-reserving metadata inspection, including before initialization. |

This uses static dispatch (`D: GPIODevice`), matching the existing generic reactor
and runtime. Generic attachment/callback methods intentionally make these traits
unsuitable for `dyn GPIODevice` / `dyn GPIOGroup`. Runtime backend selection is not
needed: production constructs `RealDevice`; tests construct `MockDevice`.

## Public types and Rust interface

The following blocks specify the Rust API. Private representation types are
omitted, and `todo!()` marks method bodies to implement later. The signatures are
intended to be checked together with private representation stubs; these blocks
are a design specification, not a working GPIO implementation.

```rust
use std::collections::BTreeMap;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::task::{Context, Poll};

pub type GPIOResult<T> = Result<T, GPIOError>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PinValue { Inactive, Active }

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Bias { AsIs, Disabled, PullUp, PullDown }

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Drive { PushPull, OpenDrain, OpenSource }

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EdgeDetection { Rising, Falling, Both }

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EdgeKind { Rising, Falling }

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction { Input, Output }

#[derive(Debug, Clone, Copy, Default)]
pub struct InputOptions {
    pub bias: Option<Bias>,
    pub active_low: bool,
    pub edge: Option<EdgeDetection>,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct OutputOptions {
    pub drive: Option<Drive>,
    pub active_low: bool,
    pub initial: Option<PinValue>,
}

/// An owned identifier; cloning it never extends GPIO request lifetime.
pub trait GPIOPin:
    Clone + std::fmt::Debug + Eq + std::hash::Hash + Send + Sync + Unpin + 'static
{}

#[derive(Debug, Clone)]
pub struct PinInfo {
    pub name: String,
    pub direction: Direction,
    pub used: bool,
    pub consumer: Option<String>,
    pub active_low: bool,
    pub bias: Option<Bias>,
    pub drive: Option<Drive>,
    pub edge: Option<EdgeDetection>,
}

#[derive(Debug, Clone)]
pub struct EdgeEvent<P: GPIOPin> {
    pub pin: P,
    pub kind: EdgeKind,
    pub timestamp_ns: u64,
}

#[derive(Debug, Clone)]
pub struct GPIOError {
    pub kind: GPIOErrorKind,
    pub operation: &'static str,
    pub pin: Option<String>,
    pub source: Option<Arc<std::io::Error>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GPIOErrorKind {
    InvalidArgument,
    UnmappedPin,
    UnknownPin,
    DuplicateLocation,
    ConflictingWrite,
    WrongDevice,
    WrongGroup,
    NotReadable,
    NotWritable,
    UnavailableDevice,
    MissingLine,
    Busy,
    Unsupported,
    RuntimeUnavailable,
    Closed,
    Io,
    Internal,
}
```

Implement `Display` and `std::error::Error` for `GPIOError`, retaining the original
I/O source/errno. Cloning an error shares its cause so one failed chip operation
can notify several attachments. The raw FFI error sentinel stays private;
protocol `u8` values must be checked and converted to `PinValue` before execution.
`PinInfo` describes requested kernel configuration, not guaranteed electrical
capabilities of a particular board. `Option` metadata allows unavailable fields.
Neither metadata nor errors expose a physical-location type. Implementations
retain device/offset context internally and can include it in diagnostic text;
callers use the pin name, error kind, and I/O cause.

`GPIOPin` describes an inert identifier, not a chip/request handle. Its equality
and hash include group identity, so the same name in different groups denotes
different pins. `Send + Sync + Unpin` applies to these owned identifiers and
allows shared immutable plans and movable event records; it does not apply to
FFI objects. `Debug` supports diagnostics. The trait has no methods and requires
neither name storage nor a name accessor. Callers associate handles with names
through init attachments; named lookup and metadata are separate operations.

```rust
pub trait InitOperation<A>: Sized {
    fn input(
        &mut self, name: &str, options: InputOptions, attach: A,
    ) -> GPIOResult<()>;

    fn output(
        &mut self, name: &str, options: OutputOptions, attach: A,
    ) -> GPIOResult<()>;
}

pub trait GetOperation<A>: Sized {
    type Pin: GPIOPin;

    fn put(&mut self, pin: &Self::Pin, attach: A) -> GPIOResult<()>;
    fn is_empty(&self) -> bool;
}

pub trait SetOperation<A>: Sized {
    type Pin: GPIOPin;

    fn put(
        &mut self, pin: &Self::Pin, value: PinValue, attach: A,
    ) -> GPIOResult<()>;
    fn is_empty(&self) -> bool;
}

pub trait GPIODevice: Send + Sync + 'static {
    type Pin: GPIOPin;
    type Group: GPIOGroup<Pin = Self::Pin>;
    type Init<A>: InitOperation<A>;

    fn new_init_op<A>(&self) -> Self::Init<A>;

    fn create<A, F>(
        &self,
        op: Self::Init<A>,
        consumer: &str,
        on_pin: F,
    ) -> GPIOResult<Self::Group>
    where
        F: FnMut(Self::Pin, A);

    fn validate_mappings(&self) -> GPIOResult<()>;

    fn inspect(&self, names: &[&str]) -> GPIOResult<Vec<PinInfo>>;
}

pub trait GPIOGroup: Send + 'static {
    type Pin: GPIOPin;
    type Get<A>: GetOperation<A, Pin = Self::Pin>;
    type Set<A>: SetOperation<A, Pin = Self::Pin>;

    fn pin(&self, name: &str) -> GPIOResult<Self::Pin>;

    fn new_get_op<A>(&self) -> Self::Get<A>;
    fn new_set_op<A>(&self) -> Self::Set<A>;

    fn get(&self, pin: &Self::Pin) -> GPIOResult<PinValue>;
    fn set(&self, pin: &Self::Pin, value: PinValue) -> GPIOResult<()>;

    fn get_batch<A, F>(&self, op: Self::Get<A>, on_pin: F) -> GPIOResult<()>
    where
        F: FnMut(GPIOResult<PinValue>, A);

    fn set_batch<A, F>(&self, op: Self::Set<A>, on_pin: F) -> GPIOResult<()>
    where
        F: FnMut(GPIOResult<()>, A);

    /// Nonblocking; Pending when no events are available.
    /// Success contains 1..=limit owned events; limit must be positive.
    fn poll_events(
        &mut self, cx: &mut Context<'_>, limit: usize,
    ) -> Poll<GPIOResult<Vec<EdgeEvent<Self::Pin>>>>;
}
```

Construction belongs to implementation-specific bootstrap adapters. The real
adapter reads the existing service pin configuration and builds an internal
`PinMap`; the mock adapter combines test mappings with `MockFixture` and returns
`(MockDevice, MockProbe)`. Neither `PinMap` nor `PinLocation` is exported through
the common GPIO interface. The production factory holds immutable
configuration, not shared live requests. `validate_mappings` opens each configured
device once and checks offsets before socket binding, without requesting lines.
`create` repeats necessary checks because availability can change after startup.

The associated-type equality `Group: GPIOGroup<Pin = Self::Pin>` ensures that
creation callbacks, group methods, and returned events use the same pin type.
`RealDevice` selects `RealPin`; `MockDevice` selects `MockPin`. Caller code remains
generic and never downcasts either type. `Init<A>`, `Get<A>`, and `Set<A>` are
generic associated types: their representation is chosen by the implementation,
while `A` remains caller-selected attachment data. The get/set associated pin
constraints ensure that their builders accept the group's pin type.

For example, `RealDevice::Init<A>` can be `RealInitOperation<A>` and the real
group can select `RealGetOperation<A>` / `RealSetOperation<A>`. The mock selects
its own `MockInitOperation<A>`, `MockGetOperation<A>`, and `MockSetOperation<A>`.
Real plans can hold prepared chip offsets/settings; mock plans can hold map
entries. Neither exposes its representation to callers. Both may delegate to
shared internal validation, grouping, and attachment-fanout helpers. These
helpers resolve handles internally without methods on `GPIOPin`.

Only the owning device/group constructs operation values. Plans carry catalog
or group identity and are checked at execution even when their Rust types match;
associated types alone do not distinguish two instances of the same group type.
Builder traits expose construction methods, not execution or raw FFI resources.
Operations own their preparation data and attachments, never a live request or
resource lease that would delay group drop.

The sys layer stays close to the C API: object methods, native libgpiod types,
RAII, safe slice-length checks, and error conversion. High-level option/metadata
conversion belongs to the real implementation. Sys value reads fill a supplied
native slice; writes take a supplied native slice. Sys edge reads fill their C
buffer and expose borrowed records instead of allocating intermediate event vectors.

During get/set `put`, prepare per-chip deduplicated offsets, value slots, read
buffers, and attachment indices. Real plans store native `gpiod_line_value`
integers and encode set values at construction; mock plans store `PinValue`.
Both instantiate shared pure planners with their implementation's representation.
Execution passes those buffers directly to the request methods, without grouping,
conversion vectors, or other additional Rust allocations on the successful real
get/set path. Single-pin real get/set uses stack buffers. Error construction,
caller callbacks, and mock observation may allocate. Validate every native read
value in a chip batch before publishing success callbacks; invalid native values
fail that chip and stop later chips under the existing callback contract.


## Pin and operation contracts

`PinMap` is an internal implementation type containing exact application keys.
`GPIODPinSpec.id` remains in service
configuration for query responses; it is not a line offset or ownership key.
Map construction checks empty keys/device paths and embedded NULs before FFI use.
It permits aliases. Init rejects two entries targeting the same configured
`(device path, offset)`, including aliases; query supports aliases.
`GPIOGroup::pin` accepts only exact names explicitly included in that group's
initialization. If A and B alias the same location and only A was initialized,
lookup of B returns `UnknownPin`; it does not resolve to A's handle. Device-level
inspection can still resolve both names.

Configuration defaults are part of the common contract: `InputOptions.bias = None`
means leave bias unchanged, equivalent to `Some(Bias::AsIs)`;
`OutputOptions.drive = None` means push-pull, equivalent to
`Some(Drive::PushPull)`. Both implementations follow these rules. The mock uses
explicitly injected physical input levels and applies logical polarity and edge
filtering; it does not simulate electrical effects of bias or drive.


Grouping uses exact configured paths, as today. Distinct filesystem paths that
refer to the same kernel chip are not canonicalized into one group by this
refactor; kernel exclusivity still applies. No address is inferred from a name.

Every successful creation allocates a process-unique group identity; identities
must not be reused (handle counter exhaustion as an error). Each implementation
supplies its own opaque handle, for example `RealPin` and `MockPin`, implementing
`GPIOPin`. Their fields and constructors are private. Cloning a pin copies an
identifier only: it does not keep requests alive. A pin or operation
from another group is rejected
before any I/O. Init plans carry the identity of their immutable catalog, so a
different device instance cannot execute them accidentally; clones of the same
device may share that identity.

Builder calls validate and prepare implementation-specific plans. Shared helpers
can compile offsets/attachments into chip groups; real builders may also prepare
in-memory libgpiod settings. Building an operation never acquires lines or
performs GPIO value I/O. A failed append leaves the previous valid plan intact; callers must
propagate the error and discard the request's plan. Empty init is rejected;
empty get/set batches succeed without I/O or callbacks. Operations are single-use,
not `Clone`; attachments move to callbacks or are dropped with unexecuted plans.
Operation traits impose no blanket `Send`, `Sync`, or `'static` bound on `A`.
Synchronous calls can use borrowed or non-`Send` local attachments. For plans
retained across awaits, the spawned reactor/runtime explicitly requires
`<D::Group as GPIOGroup>::Set<()>: Send + 'static`; both supported implementations
must satisfy it. `A: Send` by itself would not prove an associated plan is `Send`.
No `Sync` bound is needed on operation plans.

- Inputs, including edge-enabled inputs, support get. Outputs support set.
  Keep the service's existing restriction against protocol reads of outputs.
- Repeated get targets are allowed: issue one read for each unique offset and
  deliver its result to every associated attachment.
- Identical repeated writes may share one physical write, but every attachment
  receives a callback. Contradictory values for the same pin fail during `put`.
- A get attachment is normally the result-array index; callback execution order
  cannot change protocol result ordering.
- Callbacks are synchronous and finish before the method returns. They are not
  retained and need no `Send`, `Sync`, or `'static` bound. Never invoke callbacks
  while holding a mock-state mutex or while an FFI event borrow is live.
  Callbacks should only collect results; reentering GPIO can interleave separate
  operations and is outside the batch-order guarantee.

| Situation | Callback behavior | Method result |
| --- | --- | --- |
| Init succeeds | Once per pin, after every request and event registration succeeds | Group |
| Init fails | No callbacks; drop all acquired requests and attachments | Error; no electrical rollback |
| Wrong owner or invalid batch detected before I/O | No callbacks | Error |
| Batch succeeds | Once per appended attachment, including duplicate targets | `Ok(())` |
| A chip's get/set fails | Prior chips retain success callbacks; all attachments for the failed chip receive the same cloned error; later chips get no callbacks | First chip error |

Chips execute in their stable group order (first appearance during init); callback
order is otherwise unspecified. Fail fast after the failed chip. Earlier writes
remain applied, with no rollback, retry, or compensation. A failed chip operation
does not establish which electrical changes, if any, occurred on that chip.
Callers discard partial get results when the outer result is an error.

If a callback panics, normal Rust unwinding applies: remaining callbacks are not
guaranteed. Init's locally owned group must release requests during unwinding;
the implementation does not catch panics and present them as GPIO failures.

## Events, FFI access, and resource ownership

Use one non-cloneable `RealGroup` as the sole owner of requests, readiness
registrations, and the event buffer. There is no independent `EventStream`,
shared `Arc<Core>`, FFI mutex, per-chip watcher task, or GPIO worker thread.
`GPIODevice::create` returns only the group.

```text
RealGroup
  ├─ immutable compiled layout
  ├─ plain requests for chips without edges
  ├─ AsyncFd<SysLineRequest> for chips with edges
  ├─ SysEdgeEventBuffer
  └─ readiness cursor and pending terminal error / disabled state

RealPin / operation ──> immutable identity/layout only; no request ownership
```

The inspected resource wrappers are `Send + !Sync`, not `Sync + !Send`.
Retain justified `Send` implementations for independently owned libgpiod
resources; do not add `Sync`. `RealGroup` can therefore be `Send + !Sync`.
One reactor owns it, and mutable event methods serialize polling and reading
with all other operations through Rust borrowing. Synchronous value methods
may retain `&self`: the real group cannot be shared across threads, and no event
borrow overlaps them. Libgpiod requires serialized access to each object.
[Libgpiod threading requirements](https://libgpiod.readthedocs.io/en/master/core_api.html).

This removes the lock because it removes shared ownership of live FFI state,
not merely because notifications contain less data. A separate readiness
stream would still need a safe registration/lifetime arrangement. A genuinely
`!Send` owning resource would require a local executor or dedicated owner thread;
this interface's `Send` bound would not solve that case.

The event contract is:

1. Creation sets `O_NONBLOCK` on edge-request fds, preserving other flags, and
   wraps each owning request in `AsyncFd` with readable interest. Edge-enabled
   groups require an entered Tokio runtime with I/O enabled. Report missing
   runtime where detectable; I/O-enabled runtime remains a precondition.
2. `poll_events(cx, limit)` polls registrations and reads nonblocking events in
   rotating chip order. Success is `Ready(Ok(events))` with 1..=limit owned
   events; zero is `Ready(Err(InvalidArgument))` before reading and does not
   disable delivery. There is no public readiness-only or separate read method.
   Copy each borrowed FFI record into an owned `EdgeEvent` before returning or
   reusing the buffer. Read only as many records as fit the remaining budget.
3. When no events are available, register the current task's waker on all
   eligible registrations and return `Pending`. Handle stale readiness internally;
   never return a successful empty batch. With no edge-enabled pins, return
   `Pending` without self-waking. Only one waiter is supported, enforced by the
   exclusive group borrow.
4. Use AsyncFd readiness guards and `try_io` for reads. Clear cached readiness
   only after an actual `WouldBlock`; keep it when stopping at the batch limit.
   After clearing stale readiness, re-poll to register a wake before returning
   `Pending`. Bound per-chip work and rotate the starting chip to avoid starvation.
   Bound retries for interrupted reads and stale-readiness races as well. If the
   effort budget is exhausted, return already collected events; otherwise arrange
   a wake before returning `Pending` so retained readiness cannot stall progress.
   Never block awaiting an edge or wait to fill a batch once events are available.
5. A nonrecoverable poll/read failure is terminal for event delivery, but leaves
   value operations available. Return `Ready(Err(error))` once, then return
   `Pending` without self-waking. If events have already been collected before
   a later chip fails, return them first and retain the error for the next poll;
   report it before reading further events. The reactor logs the error and
   disables its event branch.

Kernel reads on an empty queue can block without `O_NONBLOCK`; readiness is only
an indication that a read may succeed. The implementation must verify this path
against the real wrapper, including errno handling.
[Kernel edge-read contract](https://docs.kernel.org/userspace-api/gpio/gpio-v2-line-event-read.html).

The temporary `poll_fn` future is cancellation-safe: before returning `Pending`,
no consumed event may exist only in that future or a temporary local buffer.
Return consumed events immediately as `Ready`, or retain them in group-owned
storage for a subsequent poll. Prefer returning the collected batch immediately
so no additional queue is needed. Dropping a pending future neither loses events
nor deregisters requests; the next wait replaces its waker. The reactor binds
all poll results, including errors, rather than using a refutable select pattern
that could discard a completed result.
No FFI event borrow or readiness guard survives an await. Group drop releases
its owning `AsyncFd` registrations before their inner requests close, and releases
plain requests directly. There is no other live owner to coordinate with and
no stream-close waker or poisoned FFI mutex to recover.
[Tokio AsyncFd ownership and readiness](https://docs.rs/tokio/1.53.1/tokio/io/unix/struct.AsyncFd.html).

`timestamp_ns` uses the monotonic clock selected during init. Preserve event
ordering within each request, with no ordering guarantee across chips. The public
event contains only the pin, edge kind, and timestamp. Request-level and per-line
sequence numbers are omitted for this round because callers do not use them;
no sequence tracking or sequence-based loss detection is required in either
implementation. Kernel event loss under backpressure remains possible; do not
claim lossless delivery or synthesize missing transitions. Pins and plans
do not keep requests alive. Already returned owned events may outlive the group;
the caller discards pending delivery on shutdown.

The immediate benefit is simpler ownership and removal of a real FFI mutex.
A throughput/latency improvement is not established without measurement.
Synchronous request, metadata, and value ioctls still occupy a reactor turn.

## Caller integration

`ServiceRuntime<D>` shares `Arc<D>` with its reactors. Each initialized session
owns a `D::Group`, the init request ID, and a final
`<D::Group as GPIOGroup>::Set<()>`, plus a handle-to-name map populated by init
callbacks. The session no longer exposes chip indices, FFI requests,
buffers, or per-chip batches.

```rust
pub struct InitializedSession<D: GPIODevice> {
    pub init_request_id: String,
    pub group: D::Group,
    pub final_set: <D::Group as GPIOGroup>::Set<()>,
    pub pin_names: HashMap<D::Pin, String>,
}

pub fn initialize_example<D: GPIODevice>(
    device: &D,
    consumer: &str,
    request_id: String,
) -> GPIOResult<InitializedSession<D>> {
    // The real adapter expands protocol selectors and converts their options.
    let mut init = device.new_init_op::<(String, Option<PinValue>)>();
    init.output("OUT", OutputOptions {
        initial: Some(PinValue::Inactive),
        ..Default::default()
    }, ("OUT".to_owned(), Some(PinValue::Inactive)))?;
    init.input("IN", InputOptions::default(), ("IN".to_owned(), None))?;

    let mut finals = Vec::new();
    let mut pin_names = HashMap::new();
    let group = device.create(init, consumer, |pin, (name, final_value)| {
        pin_names.insert(pin.clone(), name);
        if let Some(value) = final_value { finals.push((pin, value)); }
    })?;
    let mut final_set = group.new_set_op();
    for (pin, value) in finals { final_set.put(&pin, value, ())?; }
    Ok(InitializedSession {
        init_request_id: request_id, group, final_set, pin_names,
    })
}

pub fn read_example<G: GPIOGroup>(group: &G, names: &[&str]) -> GPIOResult<Vec<PinValue>> {
    let mut op = group.new_get_op();
    for (slot, name) in names.iter().enumerate() {
        op.put(&group.pin(name)?, slot)?;
    }
    let mut values = vec![PinValue::Inactive; names.len()];
    group.get_batch(op, |result, slot| {
        if let Ok(value) = result { values[slot] = value; }
    })?;
    Ok(values)
}

pub fn close_example<D: GPIODevice>(session: InitializedSession<D>) -> GPIOResult<()> {
    let InitializedSession { group, final_set, .. } = session;
    let result = if final_set.is_empty() {
        Ok(())
    } else {
        group.set_batch(final_set, |_, ()| {})
    };
    drop(group); // Always release, including after a failed final write.
    result
}
```

The reactor keeps JSON validation, init selector expansion/broadcast, response
shape, state transitions, request correlation, and timing. `InputOptions.edge`
represents protocol trigger mode; ordinary inputs leave it unset. Final values
are caller policy, carried as init attachments and compiled after creation.
They are not an option on GPIO output configuration or a side effect of group
drop. Omitted initial values remain unspecified until an explicit set.

The event loop selects over command reception, shutdown, sequence deadlines,
and `std::future::poll_fn(|cx| group.poll_events(cx, 16))`. Finish the select
and release its mutable group borrow before dispatching commands that access
GPIO. The event branch returns owned data, so event handling does not retain a
group borrow. A helper returns `Pending` before initialization; a reactor flag
disables the event branch after a terminal error.

This minimal example demonstrates command get/set access after selection. The
real reactor also handles timer/shutdown branches, sends command replies, and
closes the session when the command receiver ends.

```rust
pub enum ExampleCommand<P: GPIOPin> {
    Get(P),
    Set(P, PinValue),
}

pub async fn event_turn_example<G: GPIOGroup>(
    group: &mut G,
    commands: &mut tokio::sync::mpsc::Receiver<ExampleCommand<G::Pin>>,
) -> GPIOResult<Option<Vec<EdgeEvent<G::Pin>>>> {
    enum Action<P: GPIOPin> {
        Command(Option<ExampleCommand<P>>),
        Events(GPIOResult<Vec<EdgeEvent<P>>>),
    }
    let action = tokio::select! {
        result = std::future::poll_fn(|cx| group.poll_events(cx, 16))
            => Action::Events(result),
        command = commands.recv() => Action::Command(command),
    };
    // All select futures and their group borrows have now been dropped.
    match action {
        Action::Command(Some(ExampleCommand::Get(pin))) => {
            let value = group.get(&pin)?;
            // The real reactor sends value in the command response.
            Ok(None)
        }
        Action::Command(Some(ExampleCommand::Set(pin, value))) => {
            group.set(&pin, value)?;
            Ok(None)
        }
        Action::Command(None) => Ok(None), // Real reactor initiates close.
        Action::Events(result) => result.map(Some),
    }
}
```

Return to command/timer selection between event batches; do not drain an
unbounded busy chip in one turn. Only command reception belongs in a competing
future: command execution occurs after selection, when the mutable group borrow
has ended. Synchronous get/set operations occupy that reactor turn and cannot
run concurrently with event reads. For each event, use
`pin_names.get(&event.pin)` and the retained init ID for the existing response.
Log and discard unknown handles. Remove `GpioReady`, `UnownedFd`, and the reactor's
GPIO watcher vector. Transport command channels and sequence wake tokens remain.

`PendingSetSequence<S: SetOperation<()>>` holds owned, precompiled `S` values with
deadlines. The reactor selects `S = <D::Group as GPIOGroup>::Set<()>`.
Compile **every** step before applying step zero. Use a queue or
`Option::take` to move each plan into `set_batch`, since plans are consumed.
Capture the start time immediately before the first application, retain the
current accumulated-lag behavior, and reply `ok` only after the final successful
step. Cancellation drops unexecuted plans; it never invokes their callbacks.

On every graceful close path: clear the pending sequence, stop polling events,
apply the final batch while the group is live, release the group, and close the
response writer. Log a final-write error and still release. No guarantee of a
configured final write is made for forced task abortion or process termination.
Group drop guarantees resource release, not a final electrical level.

## Metadata and errors

`inspect` resolves all selected exact keys before I/O, deduplicates repeated
names, opens each selected device once, and gets fresh metadata once per distinct
configured location. Return entries in first-selected-name order; aliases get
separate named entries sharing the observed metadata. Empty selection returns
an empty vector. No requests, reconfiguration, event-buffer reads, or active
group mutations occur. Queries work before init, during a sequence, and while
another process owns the selected lines.

The session query adapter combines each returned name with its configuration ID
and constructs the protocol's ordered map. This deliberately implements the
resolve-before-I/O behavior already tracked in `.agent/TODO`: an unknown selected
key takes precedence over an earlier selected device's I/O failure. Update the
misleading current regression test and the TODO during implementation.

`SessionError` keeps protocol/state errors. Map the new typed GPIO errors into
contextual session messages without importing session/protocol types into GPIO.
Capture errno immediately after FFI failure. Handle `EAGAIN`/`WouldBlock`
internally in the event reader; never classify it via a string. Validate line bounds
explicitly; an arbitrary `EINVAL` is not evidence of a missing offset.

## In-memory implementation and observation

`MockDevice` uses shared internal mapping/planning helpers where useful, and its
own operation types implementing the same builder traits. Group identity checks, access checks,
duplicate rules, and callback behavior follow the same contract as production. Its storage is an
in-memory table keyed by configured location. Device clones and groups share
that table for cross-session ownership tests; separate fixtures stay isolated.
The table models only the supported interface, not libgpiod allocation objects.
`MockPin` is the mock implementation's opaque `GPIOPin` handle; `MockOperation`
uses it directly because these records are mock-specific test support. Concrete
mock fixture paths and chip failure selectors stay in the mock-support module;
they are not requirements on `GPIODevice` or `GPIOPin`. Input injection selects
an exact configured name and resolves its private location inside the mock.

`MockProbe` is a retained inspection/injection handle. Its Rust surface is:

```rust
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct MockPin { identity: MockPinIdentity }

impl GPIOPin for MockPin {}

pub struct MockFixture {
    // Dense offsets; each entry supplies an initial external input level.
    pub chips: BTreeMap<PathBuf, Vec<PinValue>>,
}

#[derive(Debug, Clone)]
pub struct MockLineState {
    pub info: PinInfo,
    pub logical_value: Option<PinValue>,
    pub physical_value: Option<PinValue>,
}

#[derive(Debug, Clone)]
pub struct MockSnapshot {
    // One entry per configured name; aliases observe shared location state.
    pub lines: BTreeMap<String, MockLineState>,
}

#[derive(Debug, Clone)]
pub struct MockOperation {
    pub sequence: u64,
    pub kind: MockOperationKind,
}

#[derive(Debug, Clone)]
pub enum MockOperationKind {
    Created { pins: Vec<MockPin> },
    SetAttempt { writes: Vec<(MockPin, PinValue)> },
    SetComplete { writes: Vec<(MockPin, PinValue)>, result: GPIOResult<()> },
    Get { pins: Vec<MockPin>, result: GPIOResult<Vec<PinValue>> },
    Inspect { names: Vec<String>, result: GPIOResult<Vec<PinInfo>> },
    Dropped { pins: Vec<MockPin> },
}

#[derive(Debug, Clone)]
pub enum FailurePoint {
    CreateChip(PathBuf),
    GetChip(PathBuf),
    SetChip(PathBuf),
    InspectChip(PathBuf),
    EventRead(MockPin),
}

pub type MockObserver = Box<dyn FnMut(MockOperation) + Send + 'static>;

#[derive(Clone)]
pub struct MockProbe { inner: Arc<MockProbeState> }

impl MockProbe {
    pub fn snapshot(&self) -> MockSnapshot { todo!() }
    pub fn take_operations(&self) -> Vec<MockOperation> { todo!() }
    pub fn set_input(&self, name: &str, physical: PinValue) -> GPIOResult<()> {
        todo!()
    }
    pub fn fail_next(&self, point: FailurePoint, error: GPIOError) -> GPIOResult<()> {
        todo!()
    }
    pub fn set_observer(&self, observer: Option<MockObserver>) { todo!() }
}
```

Snapshots are keyed by exact configured names; alias entries are copies of the
same underlying location state. The fixture's vector length establishes a chip's
valid offsets. Missing chips and offsets can therefore be tested independently
of the pin map. Get/set records describe each attempted chip batch; init's
`Created` record is emitted only once the complete group succeeds. `Dropped`
identifies that group's pins without retaining any GPIO ownership. A failure
injection is consumed by the next matching operation, not an unrelated one.

Snapshots include per-location direction, requested options, ownership/consumer,
and logical/physical values when known. Represent an omitted initial value as
unknown in the mock, so tests cannot accidentally assert preservation or a
default. An explicit set makes that output known. Post-release driven output is
also unknown; retain external input state separately if needed by the fixture.

The default recorder is a shared `Vec<MockOperation>`. Records distinguish
attempted and completed sets and contain the target/value, group identity, and
result. Record a group-drop notification after removing its ownership. Tests
can identify the final set by its known pin/value and verify it precedes drop.
Callbacks from individual batches are insufficient for that test because they
do not observe destruction; the probe's observer receives lifecycle records too.

An optional observer can use
`Box<dyn FnMut(MockOperation) + Send + 'static>`, serialized separately and invoked
after releasing the state mutex. These bounds apply to a callback retained by a
mock used by spawned reactors, not to the synchronous per-operation callbacks
in the GPIO interface. No `Sync` bound is needed on the closure. A default vector
is sufficient; no file writer or observer task is needed. Observers should
record notifications without reentering the observer or panicking, especially
during drop. The stored operation sequence is authoritative if concurrent
threads cause observer invocation order to differ.

`set_input` updates simulated input state and queues matching owned edge events,
waking the group's event waiter. Logical polarity and edge filtering follow the
shared contract; bias/drive configuration is recorded without electrical
simulation. Hardware capability and timing emulation are out of scope.
Failure points include create on a selected chip, get/set on a selected chip,
inspection, and event read. Injection is test support, not production GPIO API.
The mock group follows the same bounded-batch, cancellation, and terminal-error
contract. A pending mock poll leaves queued events in group-associated state;
only a successful poll removes the batch it returns. Register/check its queue and waker under synchronization to avoid lost
wakes. Drop removes group ownership and its waiter. Mock state still needs
synchronization for probe injection and inspection from other tasks; removing
the real implementation's FFI mutex does not remove this separate requirement.

## Module layout and migration

```text
src/gpio/
  mod.rs          public facade, GPIODevice and GPIOGroup
  types.rs        values/options, GPIOPin trait, metadata, EdgeEvent<P>
  error.rs        typed errors and preserved I/O causes
  compiled.rs     private PinMap/PinLocation, group layout and pin-handle lookup
  batch.rs        operation traits and reusable planning/attachment helpers
  real.rs         RealDevice, RealGroup, RealPin and real operation types
  events.rs       private readiness/nonblocking read helpers and owned conversion
  sys/            public concrete RAII libgpiod wrappers; private pointer fields
  mock.rs         in-memory device/group, MockPin, mock operations and MockProbe
```

| Current area | Change |
| --- | --- |
| `gpio/mod.rs` trait family | Replace with GPIODevice, GPIOGroup, GPIOPin, and three operation traits; low-level wrappers use inherent methods. |
| `session/compiled.rs`, `session/batch.rs` | Move useful pure algorithms into GPIO; replace public chip indices with opaque pins. |
| `session/initialized.rs` | Translate protocol init to an operation; own group/name map/init ID/final plan. |
| `session/execute.rs` | Thin adapter from target names to handles/operations and callbacks to protocol results. |
| `session/sequence.rs` | Retain scheduling, store and consume GPIO set operations. |
| `session/query.rs` | Call device inspection and attach protocol IDs. |
| `session/reactor.rs` | Generic over the new device; select owned event batches from the group and apply finals explicitly. |
| `app.rs`, `main.rs` | Construct RealDevice, validate mappings, remove XML backend selection and mock-log CLI/environment behavior. Retain generic runtime for caller tests. |
| `src/gpio/mock/` | Retire XML parsing, watchers, persistence, and file logs after migrating useful behavior tests. |

Add a small library entry point if needed to reuse service modules from integration
tests. Gate the in-memory implementation with `cfg(test)` and an optional
`test-support` feature for integration-test crates; it is not a production CLI
mode. Keep `--mock` removal and the developer's gpio-sim invocation documented.
Remove `quick-xml` and unused `inotify` after checking active uses. Retain current
libgpiod build/link prerequisites; device-free tests do not imply a portable build.

Implement in this order: common types/builders and contract tests; concrete GPIO
implementation and event reader; in-memory implementation/probe; caller migration;
retire XML implementation and update protocol/development docs. Avoid maintaining
a second implementation of grouping/validation inside the mock.

## Verification and acceptance

| Layer | Required checks |
| --- | --- |
| Pure GPIO planning | Exact names; cross-chip grouping; duplicate init locations; wrong group/device; repeated get attachments; equal/conflicting writes; no I/O on validation failure. |
| GPIO against gpio-sim | Explicit initial values; reads/writes across two chips; active-low; metadata without reservation; busy lines; partial-init cleanup; acquisition/release; edges and filtering; stale readiness; cancelled event waits without event loss; bounded reads and chip fairness; group-drop deregistration; no ownership retained by cloned pins/plans. |
| Caller tests with mock | Protocol responses and correlation; result ordering independent of callback order; full sequence prevalidation; scheduled operation order; cancellation; query during sequence; event forwarding; injected failures; final set before drop for disconnect and service shutdown. |
| Small production smoke suite | Executable/UDS startup, init/get/set/query, representative event, graceful shutdown and release with the real implementation. |

Use the existing verified two-chip gpio-sim fixture, a cross-process lock, explicit
setup/restoration, access-based input-injection gating, and real runtime skips.
Required integration runs fail when prerequisites are absent. Do not create,
reset, or stop the developer's topology from tests. Post-drop final-level tests
remain omitted/ignored; caller final-set-before-drop coverage is required.

Before implementation acceptance, compile-check `RealGroup`, its borrowed
event-polling future, and the reactor future as `Send`, without requiring `Sync` on
the group; ensure borrowed FFI events cannot escape. Exercise non-`Send` local
attachments in synchronous callbacks. Test cancellation of pending waits,
no-edge groups, stale readiness, partial batches with deferred errors, terminal
error disabling, and command/timer progress under sustained edges. Check direct
group-drop deregistration and release, including after cancelled waits. Verify
`WouldBlock` against the actual wrapper, not only a fake.

The design signature check does not prove those runtime behaviors. Run the Rust
suite, the selected simulator/production smoke cases, and the existing Python
client/helper tests as appropriate during implementation, reporting executed
and skipped integration cases separately.

## Design validation performed

The original 2026-10-13 design validation extracted the Rust API and caller-example
blocks into a temporary crate, supplying
only private representation stubs for the opaque plans/probe. Checked them with
`cargo check --offline` using Tokio 1.53.1, the version in this repository's lock
file. Also checked a separate ownership sketch with `Send + !Sync` request/buffer
stand-ins, mutable AsyncFd polling, split request/buffer borrowing under a mutex,
group drop, a spawned generic reactor future, and borrowed callbacks containing
non-`Send` local attachments. Those checks passed for the original draft.

Checked the installed libgpiod header's threading contract, the local C event-read
path, and Tokio 1.53.1's AsyncFd deregistration implementation. No live GPIO test
or implementation migration was performed. Resource stand-ins validate Rust
bounds and borrowing, not FFI behavior; simulator execution remains an
implementation acceptance requirement.

On 2026-10-17, re-extracted all four revised Rust blocks and checked them with
`cargo check --offline`, using private plan/probe/pin-identity stubs. The associated
pin types, generic operations/events, mock records, and caller examples compile.
Also checked that the common public API has no `PinLocation` parameters or fields
and uses the `GPIO` spelling. This revision did not rerun the earlier event-owner
sketch or any runtime GPIO tests.


On 2026-10-18, checked the operation-trait revision with `cargo check --offline`.
All four Rust blocks compile with only mock pin/probe representation stubs;
operation representation stubs are no longer needed because operations are
traits. Also checked a spawned generic caller retaining its final plan across an
await with `<D::Group as GPIOGroup>::Set<()>: Send + 'static`, and a synchronous
init callback using a non-`Send` local attachment. The examples retain names in
the caller and compile with a nameless mock pin identity. No runtime GPIO tests
were run for this document revision.

The subsequent 2026-10-18 event revision extracted all five Rust blocks and passed
`cargo check --offline` with Tokio 1.53.1. The generic spawned-caller check now
awaits the readiness/select example using `&mut session.group`, then consumes
the session for final writes and release. It compiles with only the documented
`Send` bounds and no `Sync` bound on the group. The non-`Send` synchronous
attachment check also passes. These checks validate signatures and async borrow
boundaries; the new direct FFI owner and event behavior still require implementation
and runtime validation. No service source or runtime GPIO tests changed.

On 2026-10-19, extracted all five Rust blocks for the combined `poll_events`
interface and passed `cargo check --offline` with Tokio 1.53.1. The caller example
now executes get/set commands after selection and receives owned event batches.
The spawned generic caller and non-`Send` synchronous attachment checks also
pass, without adding a `Sync` bound to the group. This supersedes the earlier
readiness/read split. No service implementation or runtime GPIO tests changed;
cancellation safety and nonblocking FFI behavior remain runtime acceptance checks.
