# API protocol

## 1. Overview

Each connection carries a session. Clients send requests and receive replies
and asynchronous events. For pin configuration, reads, writes, and edge
notifications, see the [GPIO API](gpio.md).

## 2. Transport

Connect to the configured Unix domain socket (`SOCK_STREAM`). Encode each
message as one UTF-8 JSON object on a single line. Clients may terminate a
line with LF (`\n`) or CRLF (`\r\n`). The server sends LF.

Read through the line terminator before decoding a message. A socket read
can contain part of a message or several messages. Some examples in the API
reference span multiple lines for readability. Serialize each object on one
line before sending it.

## 3. Message structure

### Request object

| Field | Type | Required | Meaning |
| --- | --- | --- | --- |
| `id` | string | Yes | Client identifier containing at least one non-whitespace character. |
| `action` | string | Yes | Operation to perform. |
| `target` | string, object, or array | Yes | Selection or configuration defined by the action. |

Action-specific fields appear alongside these fields in the same object.

```json
{"id":"q1","action":"query","target":"gpio","pin":"GPIO3_C1"}
```

### Response object

Every response contains a string `id` and a string `status`. The status
determines which additional fields appear.

| Status | Additional fields | Meaning |
| --- | --- | --- |
| `ok` | None | The operation completed successfully. |
| `error` | `error` (string) | The operation failed. |
| `query_result` | `target` and module-specific fields | Requested metadata. |
| `get_result` | `value` | [GPIO read result](gpio.md#4-get). |
| `event` | `event` (object) | An asynchronous notification. |

### Correlation and events

Replies echo the request ID. Choose distinct IDs for outstanding requests
and keep the successful `init` ID available for events. A later request can
finish before an earlier one. For example, a read can complete while a
stepped write is pending.

Dispatch messages by `status` and `id`. An `event` can arrive between
replies and carries the successful `init` ID. Receiving an event leaves
outstanding requests pending.

## 4. Session lifecycle

1. Open a connection. You can query resources immediately.
2. Send `init` on that connection before operations that require resources.
   You can retry after an initialization error. Only one initialization can succeed.
3. Keep the connection open for subsequent operations and events.
4. Close the connection to end the session. The service cancels pending
   steps, attempts configured final writes, and releases resources. There is
   no close reply. A new connection starts a new session.

## 5. Common actions

- [`query`](gpio.md#2-query) inspects the subsystem named by `target`.
- [`init`](gpio.md#3-init) configures the resources listed in `target` for this session.

## 6. Error handling

| Category | Examples | Client behavior |
| --- | --- | --- |
| Protocol error | Malformed JSON, blank ID, unknown action, invalid field type | The server closes the connection without a reply for that request. Correct the message and reconnect. |
| Session error | Unknown resource, unsupported query target, operation before required initialization | The server replies with `status: "error"` and the request ID. Continue on the same connection. |

For example, sending a GPIO read before initialization produces this reply.

```json
{"id":"get-1","status":"error","error":"session is not initialized"}
```

## 7. API reference

- [GPIO](gpio.md) covers pin selection, configuration, reads, writes, and events.
- [Client migration](../migration.md) covers changes to older GPIO messages.
