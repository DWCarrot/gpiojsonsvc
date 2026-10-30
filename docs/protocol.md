# Protocol Reference

The service listens on a Unix domain socket (`SOCK_STREAM`). Each request and response is one JSON object on a single line. The server frames with `\n`; clients may send `\n` or `\r\n`. Every request requires a non-empty string `id` and an `action`. Responses reuse the request ID; unsolicited trigger events reuse the successful `init` ID.

## Pin expressions

For `init`, `get`, and `set`, the `target` field addresses configured pin names directly. For `query`, `target` selects a subsystem (`gpio`) and the optional `pin` field selects configured names. There are no user-defined target bindings. In `init` only, `A|B|C` shares parameters across three pins. Each component must exactly match a `[pins.gpiod]` key: no trimming, case folding, or inference of chip/line from its spelling. `|` is reserved as a separator; configuration keys containing it and the exact key `lag` are rejected. `lag` is reserved for stepped-write timing.

Empty components (`A||B`, `|A`, `A|`) and repeated pins within an expression are invalid. Physical locations are identified by configured `(device, line)`; aliases resolving to the same location cannot be initialized together.

Init sharing creates no lasting group. Get and set accept only individual pin names; `|` is rejected. Each value is 0 or 1.

## `init`

Must succeed once per connection before `get` or `set`. A second successful initialization on the same connection is rejected. `target` is a non-empty map from pin expression to parameters:

```json
{
  "id": "init-1",
  "action": "init",
  "target": {
    "GPIO4_B3|GPIO4_B2": {
      "mode": "output",
      "drive": "push_pull",
      "initial": 0,
      "final": 0
    },
    "GPIO3_C3": { "mode": "output", "drive": "open_drain" },
    "GPIO1_A0|GPIO1_A1": { "mode": "input", "bias": "pull_up" },
    "GPIO1_A2|GPIO1_A3": { "mode": "trigger", "edge": "both" }
  }
}
```

Supported parameters:

- `input`: optional `bias` (`as_is`, `disabled`, `pull_up`, `pull_down`); omission leaves bias unchanged.
- `output`: optional `drive` (`push_pull`, the default; `open_drain`; `open_source`); optional `initial` and `final`, each an integer **0 or 1 applied to every pin in the entry**.
- `trigger`: optional `edge` (`rising`, the default; `falling`; `both`). Each pin produces its own events.

There is no eight-pin limit on init groups. Each pin/physical location may appear only once across the entire init request, even when repeated entries would use the same parameters. Duplicate JSON init keys are also rejected. Unmapped pins, unavailable devices, and missing lines fail initialization. Devices are opened once per distinct configured path within the session.

Omitting `initial` leaves the output value unspecified until an explicit set. Omitting `final` skips a close write for that pin. To assign different initial/final values, use separate init entries. Address each pin individually in subsequent get/set requests.

Graceful close attempts configured final values, then releases GPIO. The electrical level after release is not guaranteed. This runs for disconnect, explicit session shutdown, service shutdown, command-channel closure, and response-write failure. A failed final write is logged and teardown continues; there is no close reply. Init validation is performed before requesting lines, but backend failures across multiple chips do not provide transactional rollback of initial writes.

Unknown init parameters, including the removed `pin` field, are rejected. There is no protocol `default` on outputs or `filter` on triggers.

## `query`

Inspect configured GPIO line metadata without initializing or requesting lines:

```json
{"id":"query-1","action":"query","target":"gpio"}
{"id":"query-2","action":"query","target":"gpio","pin":"GPIO1_A0"}
{"id":"query-3","action":"query","target":"gpio","pin":["GPIO1_A0","GPIO1_B5"]}
```

Only `target: "gpio"` is supported. Omit `pin` to return all `[pins.gpiod]` keys;
otherwise supply one exact name or a non-empty array. Query is allowed before
and after `init` and during a stepped set, including for configured pins that
this connection has not initialized. It does not change session state or cancel
the pending set. Result keys are sorted lexically; duplicate requested names
collapse to one entry. A single selection still returns a map.

```json
{
  "id":"query-2",
  "status":"query_result",
  "target":"gpio",
  "pins":{
    "GPIO1_A0":{"id":11,"is_used":false,"consumer":null,"direction":"input"}
  }
}
```

Each entry contains the configured GPIO `id` and a fresh line-info snapshot:
`is_used` reports any consumer, including the caller's own requests;
`consumer` is the reported label or null; `direction` is `input` or `output`
(a trigger is input). Labels do not prove ownership. Selected aliases for one
configured `(device, line)` share one snapshot but retain their own GPIO IDs.
The response has no line values and is not an atomic snapshot across lines.
An unused line can become occupied before a later init.

Any unknown pin or selected device/line inspection failure produces one
correlated string `error` response, with no partial result. Unsupported targets
also return an error. These errors leave the connection usable. Unselected
devices are not opened for a filtered query; configuration startup checks still
apply to every mapped pin. Missing/non-string target, null/empty filters,
non-string array entries, `|` expressions, and reserved names are protocol
errors and close the connection through the existing transport error path.

Queries resolve and deduplicate all selected exact names before GPIO I/O. Aliases
share one location snapshot but retain their individual configured IDs. A group
permits get/set only through names explicitly included in its initialization,
even if another configured name aliases the same location.

## `get`

Reads initialized `input` and `trigger` pins. A request may read both modes. Output pins are not readable.

```json
{"id":"get-1","action":"get","target":"GPIO1_A1"}
{"id":"get-2","action":"get","target":["GPIO1_A0","GPIO1_A2"]}
```

A string returns one value (0 or 1). A non-empty array of pin names returns an array of values in request order, including for a one-element array. Repeated names are rejected with a session `error` before any GPIO read occurs. There is no eight-pin limit.

All referenced pins must have been initialized on this connection, even if they exist in the service configuration. Init grouping does not affect reads.

## `set`

Writes initialized output pins. Each entry accepts only the integer 0 or 1.

```json
{"id":"set-1","action":"set","target":{"GPIO4_B3":1,"GPIO3_C3":0,"GPIO4_B2":1}}
```

Here `GPIO4_B3=1`, `GPIO3_C3=0`, and `GPIO4_B2=1`. Each pin retains its initialization settings.

Stepped writes use a non-empty array:

```json
{
  "id":"set-2",
  "action":"set",
  "target":[
    {"GPIO4_B3":1,"GPIO3_C3":0},
    {"lag":100,"GPIO3_C3":0,"GPIO4_B2":1},
    {"lag":200,"GPIO4_B3":0}
  ]
}
```

Rules:

- Immediate maps and each step must contain at least one pin value.
- Step 0 omits `lag` or uses zero. Later steps require a positive `u32` `lag` in milliseconds, relative to the previous step.
- Duplicate pin keys within an immediate map or a step are rejected. Pins may be written again in later steps.
- Every step is validated and compiled before step 0 executes. Later steps can address different pins.
- One-pin writes use the single GPIO operation; multi-pin writes are batched per chip. Multiple chips are applied sequentially; there is no atomicity or rollback guarantee across chips. A backend apply failure can leave earlier chip writes applied.
- The `ok` reply follows the last applied step. An apply failure produces an `error` reply.
- A second `set` while a sequence is running returns `a set request is already in progress`; `get` remains allowed.
- Disconnect cancels remaining steps without a set reply; configured per-pin final values are still applied.

## Responses

Successful init or set:

```json
{"id":"init-1","status":"ok"}
```

Get results:

```json
{"id":"get-1","status":"get_result","value":1}
{"id":"get-2","status":"get_result","value":[0,1]}
```

Session errors use a string field:

```json
{"id":"get-1","status":"error","error":"pin `GPIO1_A0` is not initialized"}
```

Other errors include uninitialized/already initialized/closed sessions, unreadable/unwritable pins, unmapped pins, duplicate physical locations, unavailable devices. Malformed JSON, invalid init expressions, combined get/set names, set values other than 0 or 1, invalid init parameters, empty IDs, and unknown actions fail at the transport/protocol layer rather than returning a session `error` status.

Events identify the individual configured pin, even when triggers were initialized together:

```json
{"id":"init-1","status":"event","event":{"target":"GPIO1_A2","type":"rising"}}
```

`event.type` is `rising` or `falling`, never `both`. There is no protocol debounce or software filter.

## Get response status migration

Successful get replies now use `status: "get_result"` instead of `pin_value`.
Update clients that inspect the status. The `value` field, scalar/array rules,
and request format are unchanged; the old response status is not accepted by
the Rust response decoder.

## Migrating from named targets

Replace `"LED":{"mode":"output","pin":"GPIO1_B5"}` with `"GPIO1_B5":{"mode":"output"}` and address `GPIO1_B5` directly thereafter. For init sharing, replace pin arrays with `|`-separated keys. Replace combined get targets with arrays of individual names, and expand packed set values into separate per-pin entries. Packed initial/final values must be expanded into separate per-pin entries when bits differ; grouped initial/final values now broadcast one bit. Remove debug-client `--name` arguments. Legacy bindings are not accepted.
