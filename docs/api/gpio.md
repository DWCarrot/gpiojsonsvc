# GPIO API

See the [protocol](protocol.md) for framing, request IDs, and error handling.
The examples use names from the [Rock 5B configuration](../../assets/rock5b/config.toml).
Run the [initialization example](#3-init) on the same connection before trying
the reads and writes. Query results and input levels depend on the hardware.

| Action | Available before init | Available during a stepped write | Success status |
| --- | --- | --- | --- |
| [`query`](#2-query) | Yes | Yes | `query_result` |
| [`init`](#3-init) | Yes | No | `ok` |
| [`get`](#4-get) | No | Yes | `get_result` |
| [`set`](#5-set) | No | No | `ok` |

Trigger pins also produce [events](#6-events). All object fields below are
required unless marked optional or conditional.

## 1. Common types

| Type | JSON representation |
| --- | --- |
| `PinName` | Non-empty string matching a configured `[pins.gpiod]` key exactly. |
| `PinExpression` | One `PinName` or several distinct names joined by `\|` for initialization only. |
| `PinSelector` | One `PinName` or a non-empty array of names. |
| `PinValue` | Integer `0` (inactive) or `1` (active). |

Names are case-sensitive. The service preserves whitespace and looks up the
device and line in the configuration. It never infers them from a name.
The exact name `lag` and the separator `|` are reserved. Empty components
and repeated names make expressions such as `A||B`, `|A`, `A|`, and `A|A`
invalid. There is no eight-pin limit on expressions or reads.

Two configured names can refer to the same physical location (device and
line). A query can include both aliases. Initialization can include only
one, and subsequent reads and writes must use that exact name.

## 2. Query

Inspect GPIO metadata without acquiring lines or changing the session.

### Request object

| Field | Type | Meaning |
| --- | --- | --- |
| `id` | string | Request ID. |
| `action` | `"query"` | Inspect resources. |
| `target` | `"gpio"` | GPIO subsystem. |
| `pin` | `PinSelector`, optional | Omit to select all configured names. |

### Response object

| Field | Type | Meaning |
| --- | --- | --- |
| `id` | string | Request ID. |
| `status` | `"query_result"` | Inspection succeeded. |
| `target` | `"gpio"` | GPIO subsystem. |
| `pins` | object | Maps each selected name to a `PinInfo` object, even for a single selection. |

### PinInfo object

| Field | Type | Meaning |
| --- | --- | --- |
| `id` | unsigned 32-bit integer | GPIO ID from the configuration. |
| `is_used` | boolean | Any consumer holds the line, including this session. |
| `consumer` | string or null | Reported label, which does not establish ownership. |
| `direction` | `"input"` or `"output"` | Current direction. Triggers report `"input"`. |

### Behavior

Queries can include pins outside the session. The service resolves all names
and removes duplicates before accessing GPIO. It returns keys in lexical
order. Aliases share a fresh snapshot but retain their own configured IDs.
A filtered query accesses only selected devices. Startup checks still apply
to every mapping.

The result contains no pin values. Snapshots across lines are not atomic,
and a free line can become occupied before initialization.

### Examples

Each line is a separate request for all pins, one pin, or several pins.

```jsonl
{"id":"q1","action":"query","target":"gpio"}
{"id":"q2","action":"query","target":"gpio","pin":"GPIO3_C1"}
{"id":"q3","action":"query","target":"gpio","pin":["GPIO3_C1","GPIO4_B3"]}
```

Example reply for `q2`

```json
{
  "id": "q2",
  "status": "query_result",
  "target": "gpio",
  "pins": {
    "GPIO3_C1": {"id": 11, "is_used": false, "consumer": null, "direction": "input"}
  }
}
```

### Errors

- **Protocol** — Missing or non-string `target`, or an invalid `pin` such as
  `null`, an empty array, a non-string entry, or a combined expression.
- **Session** — Unsupported target string, unknown pin, or failure to inspect a
  selected device or line. The service sends one error without partial results.

## 3. Init

Acquire lines and configure their modes for the lifetime of the connection.

### Request object

| Field | Type | Meaning |
| --- | --- | --- |
| `id` | string | Request ID, also used for subsequent trigger events. |
| `action` | `"init"` | Initialize the session. |
| `target` | object | Non-empty map from `PinExpression` to one configuration object below. |

### Input configuration

| Field | Type | Meaning |
| --- | --- | --- |
| `mode` | `"input"` | Readable pin. |
| `bias` | string, optional | `as_is`, `disabled`, `pull_up`, or `pull_down`. Omission leaves bias unchanged. |

### Output configuration

| Field | Type | Meaning |
| --- | --- | --- |
| `mode` | `"output"` | Writable pin. |
| `drive` | string, optional | `push_pull` (default), `open_drain`, or `open_source`. |
| `initial` | `PinValue`, optional | Value to apply on acquisition. Omission leaves the level unspecified until a write. |
| `final` | `PinValue`, optional | Value to attempt before release. Omission skips the close write. |

### Trigger configuration

| Field | Type | Meaning |
| --- | --- | --- |
| `mode` | `"trigger"` | Readable input with edge notifications. |
| `edge` | string, optional | `rising` (default), `falling`, or `both`. |

### Response object

A successful reply contains the request `id` and `status: "ok"`.

### Behavior

A shared expression applies every setting, including each initial and final
bit, to every named pin. Use separate entries for different values. The
expression creates no persistent group. Address pins individually afterward.

Each physical location may appear once across the entire request. Validation
precedes acquisition. If acquisition fails, the service releases acquired
lines. Initial writes on earlier chips may already have taken effect.

On graceful teardown, including disconnect, service shutdown, command
channel closure, or reply failure, the service attempts final writes before
release. It logs failures and continues closing. Forced termination can
prevent final writes. The electrical level after release is unspecified.

### Example

```json
{
  "id": "init-1",
  "action": "init",
  "target": {
    "GPIO4_B3|GPIO4_B2": {"mode": "output", "drive": "push_pull", "initial": 0, "final": 0},
    "GPIO3_C3": {"mode": "output", "drive": "open_drain"},
    "GPIO3_C1|GPIO3_B5": {"mode": "input", "bias": "pull_up"},
    "GPIO3_B7|GPIO3_C0": {"mode": "trigger", "edge": "both"}
  }
}
```

```json
{"id":"init-1","status":"ok"}
```

### Errors

- **Protocol** — Empty map, duplicate JSON keys, malformed expression,
  invalid mode or value, or unknown configuration field such as `pin`,
  `default`, or `filter`.
- **Session** — Prior successful initialization, unmapped pin, overlapping
  entries, duplicate physical location, unavailable device, missing line,
  or acquisition failure.

## 4. Get

Read logical values from initialized inputs and triggers in any combination.

### Request object

| Field | Type | Meaning |
| --- | --- | --- |
| `id` | string | Request ID. |
| `action` | `"get"` | Read pins. |
| `target` | `PinSelector` | One name or an ordered array of distinct names. |

### Response object

| Field | Type | Meaning |
| --- | --- | --- |
| `id` | string | Request ID. |
| `status` | `"get_result"` | Read succeeded. |
| `value` | `PinValue` or array of `PinValue` | Values in request order. |

### Behavior

A string target returns one integer. An array target always returns an
array, even for one pin. Duplicate names fail before any read takes place.

### Examples

Single input, then an input and a trigger together

```jsonl
{"id":"get-1","action":"get","target":"GPIO3_C1"}
{"id":"get-2","action":"get","target":["GPIO3_C1","GPIO3_B7"]}
```

Corresponding replies

```jsonl
{"id":"get-1","status":"get_result","value":1}
{"id":"get-2","status":"get_result","value":[1,0]}
```

### Errors

- **Protocol** — Invalid selector, including an empty array or combined expression.
- **Session** — Missing initialization, uninitialized pin, output pin, duplicate
  name, or read failure.

## 5. Set

Write logical values to initialized outputs immediately or in a timed sequence.

### Request object

| Field | Type | Meaning |
| --- | --- | --- |
| `id` | string | Request ID. |
| `action` | `"set"` | Write pins. |
| `target` | object or non-empty array of `SetStep` | One immediate write or a sequence of steps. |

### Immediate write object

Each key is a `PinName` and each value is a `PinValue`. Include at least
one pin. Each name may appear once. Timing fields are invalid here.

### SetStep object

| Field | Type | Meaning |
| --- | --- | --- |
| Each pin name | `PinValue` | Include at least one write per step. Each name may appear once per step. |
| `lag` | unsigned 32-bit integer, conditional | Delay in milliseconds from the previous step. Omit or use zero for step 0. Every later step requires a positive delay. |

### Response object

The service sends one reply with the request `id` and `status: "ok"` after
the last successful write. A failed write ends the operation with an error.

### Behavior

The service validates all steps before the first write. Steps can use
different pins or write the same pin again. Delays accumulate from the
start of the sequence. Writes across chips run sequentially without
atomicity or rollback. A failure can leave earlier writes in effect.

During a sequence, `get` and `query` remain available. A second `set`
returns `a set request is already in progress`. Disconnect cancels pending
steps without a set reply. The service still attempts configured final writes.

### Examples

Immediate write and reply

```json
{"id":"set-1","action":"set","target":{"GPIO4_B3":1,"GPIO3_C3":0,"GPIO4_B2":1}}
```

```json
{"id":"set-1","status":"ok"}
```

Sequence with steps scheduled at 0, 100, and 300 milliseconds

```json
{
  "id": "set-2",
  "action": "set",
  "target": [
    {"GPIO4_B3": 1, "GPIO3_C3": 0},
    {"lag": 100, "GPIO3_C3": 0, "GPIO4_B2": 1},
    {"lag": 200, "GPIO4_B3": 0}
  ]
}
```

```json
{"id":"set-2","status":"ok"}
```

### Errors

- **Protocol** — Empty write, empty sequence, step without pins, duplicate
  keys within a write or step, invalid pin name, invalid bit, or invalid timing.
- **Session** — Missing initialization, uninitialized pin, input or trigger
  pin, another set in progress, or write failure.

## 6. Events

Each trigger pin emits its own notifications, including pins that shared
one initialization expression.

### Event message

| Field | Type | Meaning |
| --- | --- | --- |
| `id` | string | ID of the successful `init` request. |
| `status` | `"event"` | Asynchronous notification. |
| `event` | object | Edge details defined below. |

### Event object

| Field | Type | Meaning |
| --- | --- | --- |
| `target` | `PinName` | Individual pin that changed. |
| `type` | `"rising"` or `"falling"` | Observed edge. |

### Behavior

Selecting `both` enables both edge directions. Each event reports one
direction. The protocol provides no debounce or software filter.

### Example

```json
{"id":"init-1","status":"event","event":{"target":"GPIO3_B7","type":"rising"}}
```
