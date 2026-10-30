# Get and set optimization design

Status: implemented. This document records the design and implementation order.

## Goals

- Reject duplicate pins in a `get` request, an immediate `set`, or any individual `set` sequence step.
- Use GPIO batch attachments directly to collect read results in request order.
- Use single-pin GPIO operations whenever a request or sequence step contains one pin.
- Preserve validation of every sequence step before the first write executes.

The same pin may appear in different steps of a set sequence. Pin names remain exact configured strings; no chip or line identifiers are inferred from their spelling.

## 1. Reject duplicate pins in GPIO batch builders

Change `GetOperation::put()` and `SetOperation::put()` in both the real and mock backends to reject a pin already present in the operation. This replaces the current behavior in which another `put()` replaces the previous attachment and, for writes, its value.

Builders receive resolved pin identifiers, so duplication is checked by pin identity within the group. Names are resolved before calling `put()`.

A rejected duplicate must leave the existing operation unchanged, including its retained attachments and write values. The rejected entry is not added and receives no execution callback. Existing ownership, mode, and invalid-append guarantees remain in force.

Update the GPIO API documentation and tests that currently expect replacement. The duplicate error is `GPIOErrorKind::DuplicatePin`; session preparation reports the offending name as invalid parameters.

At the request layer, immediate set maps and individual steps already reject duplicate keys. Duplicate get targets will fail during batch preparation, before GPIO reads execute. Remove the session adapter's existing duplicate-read coalescing when integrating this behavior. Query deduplication is outside this change; do not impose get-specific uniqueness rules on the shared target selector indiscriminately.

## 2. Expose capabilities through GPIOPin

Add these methods to `GPIOPin`:

```rust
fn readable(&self) -> bool;

fn writable(&self) -> bool;
```

Implement them for real and mock pins according to the initialized pin mode:

| Initialized mode | Readable | Writable |
| --- | --- | --- |
| Input | Yes | No |
| Trigger | Yes | No |
| Output | No | Yes |

Use the methods during session preparation, especially for single-pin writes in sequences. Do not add the previously proposed `validate_set()` method.

Capabilities do not establish ownership or guarantee that a GPIO request is still live. Single and batch GPIO operations must continue checking ownership and validity themselves. Pin handles must retain their existing property of not extending the lifetime of acquired GPIO requests. Both capabilities return false after the group is dropped. `SysGPIOPin` upgrades its weak `inner` reference and reads the direction from `PinInner`, without storing a second direction field. The mock also checks its weak owner reference before reporting capabilities.

## 3. Simplify get execution and result collection

Provide one session helper that prepares and executes a get request.

For multiple pins:

1. Allocate a result vector with one initialized slot per requested pin.
2. Resolve each pin and add it to the batch with its result index as a `usize` attachment.
3. Finish preparing the entire batch before executing it.
4. In each successful callback, write the value to the attached result index.
5. Return the result vector only if batch execution succeeds.

This removes the session-level duplicate-position `HashMap`, intermediate target collection, and per-pin `Vec<usize>` attachments. Duplicate detection belongs to the batch builder. Result ordering remains independent of chip execution order. A failure returns an error, never a partially filled response.

For one pin, resolve the pin and call `group.get()` directly without constructing a batch or a temporary result vector for scalar requests. Choose the execution path by pin count, while preserving the request's response shape:

| Target | GPIO operation | Response value shape |
| --- | --- | --- |
| `"A"` | Single get | Scalar |
| `["A"]` | Single get | One-element array |
| `["A", "B"]` | Batch get | Array in request order |

## 4. Prepare single or batch writes

Introduce a prepared-write representation with two variants:

- Single: an owned pin identifier and `PinValue`.
- Batch: the backend's prepared `G::Set<()>` operation.

Share preparation and application helpers between immediate writes and sequence steps. Preparation resolves names and validates values and capabilities without performing I/O. Application dispatches to `group.set()` for a single pin or `group.set_batch()` for multiple pins.

Set responses remain acknowledgements, so batch writes can continue using unit attachments and a callback that does not collect individual results. Propagate the batch's overall execution error.

Immediate writes can prepare and apply within one request helper. Sequences must keep these phases separate:

1. Prepare and validate every step, including single-pin steps through `writable()`.
2. Reject the sequence without writing anything if any step is invalid.
3. Store prepared single or batch operations in the pending sequence.
4. Apply each operation at its existing scheduled time.

Update sequence storage and naming such as `take_batch()` to reflect that a step may contain a single operation.

Preserve existing timing, cancellation, set-in-progress handling, and response timing. Cross-chip batch failures may leave earlier writes applied; this design does not add rollback or cross-chip atomicity.

The real backend already implements single-pin operations using stack arrays. Initially, the mock may keep its internal single-operation implementation through batch helpers; the session must still dispatch through the single GPIO API for one-pin requests and steps.

## Implementation order

1. Change real and mock GPIO batch builders to reject duplicates, with corresponding API tests and documentation.
2. Add and test `GPIOPin::readable()` and `GPIOPin::writable()`.
3. Simplify get preparation and result collection, including single-pin dispatch and duplicate-request rejection.
4. Introduce prepared single/batch writes and integrate immediate and scheduled execution.
5. Update protocol and architecture documentation and run the relevant checks.

The architecture and protocol documents reflect this implementation. Rejecting repeated get names is an intentional protocol behavior change from returning a value at every repeated position.

## Validation

- Duplicate get/set batch entries fail and preserve the original entry and attachment.
- Real and mock pins report capabilities consistently with initialized modes.
- Repeated get names fail before GPIO reads occur; repeated writes remain allowed across separate steps.
- Multi-pin reads retain request order across chip boundaries and propagate failures.
- One-pin requests and sequence steps use the single-operation API; multi-pin operations use batches.
- String and one-element-array gets retain their distinct response shapes.
- An invalid later single-pin step prevents every write in the sequence.
- Existing sequence timing, cancellation, and partial batch failure behavior remain intact.

Update affected duplicate-read and replacement tests, including gpio-sim coverage where applicable. Run `cargo fmt` and `cargo test` after Rust changes; run GPIO simulator checks in the required environment. Run the Python debug-client tests if its code changes.
