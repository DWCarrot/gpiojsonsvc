# Architecture

The service uses a cross-chip GPIO facade. Production runs `SysGPIODevice` over
libgpiod 2.x; caller tests run the same session/runtime code with `MockGPIODevice`.
The executable always uses the real implementation, including with gpio-sim.

```mermaid
flowchart LR
    JSON[JSON protocol] --> Reactor[Session reactor]
    Config[TOML exact pin map] --> Device[GPIODevice]
    Reactor --> Device
    Device --> Group[GPIOGroup + opaque GPIOPin]
    Group --> Real[SysGPIOGroup: exclusive requests and AsyncFd]
    Group --> Mock[MockGPIOGroup: in-memory fixture]
```

`src/main.rs` loads configuration and starts Tokio. `app::run` constructs a
`SysGPIODevice` and validates every mapped line before binding. SIGINT/SIGTERM
broadcast shutdown to the listener and sessions. Socket cleanup and a bounded
session shutdown grace period remain in `src/app.rs`.

| Module | Responsibility |
| --- | --- |
| `protocol` | Strict envelopes, selectors, ordered request maps, bit validation |
| `transport` | Unix socket framing and reader task forwarding commands |
| `session` | Protocol adaptation, state, correlation, timers, final-write policy |
| `gpio/mod.rs`, `types.rs` | GPIO traits, values/options, metadata, errors, owned events |
| `gpio/compiled.rs`, `init.rs` | Private mappings and pure initialization compilation |
| `gpio/sys/operation.rs`, `gpio/mock/operation.rs` | Backend-specific prepared plans and callbacks |
| `gpio/sys/` | Concrete RAII libgpiod owners, cross-chip I/O and nonblocking events |
| `gpio/mock/` | Test fixture, snapshots, lifecycle records, input/failure injection |

`GPIOPin` has no name or location accessor. Handles carry weak allocation identities;
cloned handles and prepared operations cannot retain requests. The caller keeps
a handle-to-name map populated by init attachments. Only exact initialized names
are available through `GPIOGroup::pin`; device inspection supports all configured
names, including aliases. No chip/offset is inferred from spelling.

The three operation traits have implementation-selected associated types. The
implementations have separate concrete builders: native libgpiod integers and
offset arrays for sys operations, and logical `PinValue` buffers for the mock.
Only pure initialization compilation is shared. During `put`, builders group targets, reject duplicates, and prepare offset
arrays and value/read buffers, with one aligned attachment per target.
Each chip batch uses a private HashMap-backed PinOffsetMap<usize> to find an existing
offset without scanning its vector. Vectors preserve insertion order; the index
is used only during construction, with no extra allocations during execution.
Repeated puts return `DuplicatePin` without changing existing values or attachments.
Rejected attachments are dropped without a callback. The session adapter attaches
one result index per read and fills a preallocated vector in callbacks, preserving
request order across chips. Duplicate get names fail before any read executes.
One-pin get requests and set steps use the single-operation API; an array get
still returns an array even when it contains only one pin. Prepared sequence steps
store either a pin/value pair or a batch, and all steps are validated before the
first write. `GPIOPin::readable()` and `writable()` describe the initialized mode,
and both return false after group drop; they do not establish ownership or liveness. GPIO
operations continue to enforce ownership and validity.
Successful prepared real get/set execution allocates no additional Rust buffers.
Single-pin real get/set uses stack arrays. User callbacks, mock recording, and
error construction are outside that allocation guarantee.
Plans are consumed once; attachments move into synchronous callbacks. Builders
validate ownership and modes through a temporary live-group borrow at put.
Duplicate initialization locations remain invalid; repeated writes within one
operation are rejected. The same pin may be written in separate sequence steps. A rejected put leaves the previous plan intact. Chips
execute in first-init-appearance order. Failure stops later chips, and earlier
writes remain applied without rollback. Init callbacks run after every chip and
event registration succeeds; failed acquisition releases earlier requests.

The public `gpio::sys::wrapper` module exposes thin libgpiod object methods with native enums,
caller-provided slices, RAII ownership, and error conversion. It validates slice
lengths needed for memory safety but does not allocate conversion vectors.
The real implementation translates configuration and metadata; event reads fill
the existing C buffer. `EdgeEventBuffer::iter()` and iteration over `&buffer`
yield borrowed records without allocating or copying them. The borrow
prevents overwriting or dropping the buffer while an iterator or record is still
in use. The real group copies these records directly into the public owned event
batch.

`SysGPIOGroup` owns a vector of chip entries, each with its request, an optional
edge-event buffer, and a private `PinOffsetMap`. The shared generic map currently wraps HashMap;
its storage API preserves allocation identities and does not expose the backing
collection. Each PinInner holds only an initialized name and direction. The
chip handle is closed after acquisition; the request has an independent lifetime.
The group has no name index: `pin(name)` scans initialized pins. Values and events
use chip slots and offsets directly. Event conversion uses the per-chip offset
map rather than scanning all initialized lines.

SysGPIOPin holds its chip slot, offset and Weak<PinInner>; MockGPIOPin holds a
Weak<str> identifying a fresh group-owned name allocation. Equality and hashing
use allocation identity and remain stable after group drop. Mock groups own a
name-keyed table separately from the shared fixture/probe state. Foreign or stale
pins and plans are rejected before I/O. Plans retain a group ID and prepared batches only. Validation reads the live
group during `op.put(&group, &pin, ...)` and retains no borrow or metadata table.
Plans can outlive group drop but cannot append or execute with a replacement
group. Temporary initialization uses owned per-chip entries with attachments;
there is no persistent Layout or parallel init attachment array.

Each initialized session owns one `GPIOGroup`, its name map, the init ID, and an
optional prepared final set. The reactor selects command reception, shutdown,
sequence deadlines, and `poll_events(&mut group, cx, limit)`. Selection ends
before command execution or event response writing. The real group is `Send`
and intentionally not `Sync`: live FFI state has one owner and no shared mutex.
AsyncFd owns each edge request and deregisters it before closing. Nonblocking
reads produce owned bounded batches; stale readiness and cancellation are handled
inside GPIO. Terminal event errors disable delivery while value operations remain
available. Kernel buffer overflow remains possible; sequence numbers are omitted.

Stepped sets compile every operation before step zero, then consume each plan at
its accumulated deadline. Queries and gets remain available during the sequence.
Another set is rejected. Disconnect cancels remaining plans, attempts final sets,
releases the group, and closes the writer. Forced task abortion cannot guarantee
final writes; group drop still releases resources.

Metadata inspection resolves the full selection first, opens each selected chip
once, and reads one snapshot per location. Aliases keep separate configured IDs
in the protocol result. Inspection reserves nothing and is not an atomic snapshot.
Both synchronous GPIO calls and response writing can delay a reactor turn.

`src/lib.rs` exposes service modules to integration tests. The in-memory GPIO is
available under `cfg(test)` or `test-support`; it is not a production CLI mode.
See [mock_chip.md](mock_chip.md) for its test API and [../README.md](../README.md)
for simulator tests and build prerequisites. `src/_archived/` is not compiled.
