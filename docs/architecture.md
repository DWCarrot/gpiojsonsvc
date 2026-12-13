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

## GPIO access

`GPIOPin` has no name or location accessor. Handles carry weak allocation identities;
cloned handles and prepared operations cannot retain requests. The caller keeps
a handle-to-name map populated by init attachments. Only exact initialized names
are available through `GPIOGroup::pin`; device inspection supports all configured
names, including aliases. No chip/offset is inferred from spelling.

Initialization acquires all requested lines before exposing the group to
the session. If acquisition or event registration fails, the backend releases
any requests it already acquired. The group owns the requests. Pins and
prepared operations from a different or released group are rejected before I/O.

The session validates requests before execution. Each get or set step may
target a pin only once. Reads return results in request order, even when the
backend batches work by chip. Chips execute in the order they first appeared
during initialization. A write failure stops execution and leaves writes to
earlier chips in effect.

## Session lifecycle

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

## Queries

Metadata inspection resolves the full selection first, opens each selected chip
once, and reads one snapshot per location. Aliases keep separate configured IDs
in the protocol result. Inspection reserves nothing and is not an atomic snapshot.
Both synchronous GPIO calls and response writing can delay a reactor turn.

## Test support

`src/lib.rs` exposes service modules to integration tests. The in-memory GPIO is
available under `cfg(test)` or `test-support`; it is not a production CLI mode.
See [mock_chip.md](mock_chip.md) for its test API and [../README.md](../README.md)
for simulator tests and build prerequisites. `src/_archived/` is not compiled.
