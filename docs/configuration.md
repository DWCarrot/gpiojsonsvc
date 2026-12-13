# Configuration reference

## 1. General usage

The service reads a TOML file at startup. It defines the Unix socket clients
connect to and the GPIO lines they can address. Clients choose input, output,
or trigger mode when they [initialize a session](api/gpio.md#3-init).

Both [service settings](#21-service-settings) and [GPIO pin mappings](#22-gpio-pin-mappings)
are required.

### Example configuration

Save this example as `gpiojsonsvc.toml` in a directory you control. It exposes
two pins from the [Rock 5B sample](../assets/rock5b/config.toml). Check the
chip paths and line offsets against your board before starting the service.

```toml
[service]
socket = "./gpiojsonsvc.sock"
gpio-consumer = "svc_{id}"

[pins.gpiod]
"GPIO4_B3" = { id = 3, device = "/dev/gpiochip4", line = 11 }
"GPIO4_B2" = { id = 5, device = "/dev/gpiochip4", line = 10 }
```

For development on a machine **without hardware GPIO controllers**, follow
the [gpio-sim setup guide](gpio_sim_development.md) and use the
[simulator configuration](../assets/mock/config.toml) with its own socket
and pin names.

### File selection and startup

From the repository root, with the example file saved there, run the following
command after installing the [build prerequisites](../README.md#build).

```bash
cargo run -- ./gpiojsonsvc.toml
```

The service selects one configuration path in order of precedence.

1. The positional command-line path.
2. The value of `GPIOJSONSVC_CONFIG` if non-empty.
3. `gpiojsonsvc.toml` in the working directory.

The service exits if it cannot read or validate the selected file. It opens
every configured chip and checks line bounds before binding the socket.
Restart the service after editing the file.

For the [supplied systemd unit](../systemd/gpiojsonsvc.service), install the
file at `/etc/gpiojsonsvc/config.toml` and set `socket` to
`"/run/gpiojsonsvc/service.sock"`. The unit creates the runtime directory.
See [systemd installation](../README.md#systemd) for deployment commands.

### Verification

In a second terminal in the same directory, use the [debug client](debug_client.md)
to inspect a configured pin without acquiring it or driving an output.

```bash
python3 tools/debug_client.py --socket ./gpiojsonsvc.sock query --pin GPIO4_B3
```

Look for `status` equal to `"query_result"` and `pins.GPIO4_B3.id` equal to
`3`. Omit `--pin GPIO4_B3` to inspect the full map. A successful query
confirms that the service can inspect the line. Another consumer can still
hold it when you try to initialize it.

### Troubleshooting

| Symptom | What to check |
| --- | --- |
| Configuration fails to load | Check the selected path, TOML syntax, required fields, and consumer label. |
| Startup fails on a chip or line | Check every device path, the service account's device access, and each chip's line offsets. |
| Client cannot connect | Check the working directory, socket path, and [socket permissions](../README.md#group-access-to-the-socket). |
| Query reports an unmapped pin | Compare the requested name with the exact TOML key and restart after changes. |

## 2. Field definitions

### 2.1 Service settings

The `[service]` table defines where clients connect and how GPIO requests
appear to other applications.

| Field | Type | Required | Default | Description |
| --- | --- | --- | --- | --- |
| `socket` | string | Yes | — | Non-empty path to the Unix domain socket. |
| `gpio-consumer` | string | No | `"svc_{id}"` | Consumer label for each session's GPIO requests. |

#### `socket`

Relative paths resolve from the service process's working directory.
Create the parent directory first and make sure the service can write there.
**Reserve the socket path exclusively for this service.** Before binding, the
service removes an existing file at that path. Avoid paths used by another
service or containing data.

#### `gpio-consumer`

Use 1–12 ASCII characters. Letters, digits, hyphens,
underscores, and one optional `{id}` placeholder are allowed. The limit applies
before expansion. For session 42, `svc_{id}` becomes `svc_42`. A literal
such as `board_io` stays the same across sessions.

### 2.2 GPIO pin mappings

The `[pins.gpiod]` table maps each name used by clients to a Linux GPIO
chip and line. Define at least one entry.

#### Pin names

Quote each key to preserve punctuation such as dots and colons.

- Use exact, non-empty names. Capitalization and whitespace matter. The
  service never derives a device or offset from a name such as `gpiochip0:7`.
- Avoid `|` anywhere in a key and the exact key `lag`. Both are reserved.

#### Mapping fields

The example uses an inline TOML table for each pin. All three fields are required.

| Field | Type | Description |
| --- | --- | --- |
| `id` | integer, 0–4294967295 | Use the board's GPIO index. The Rock 5B sample uses the physical header pin number. The API returns this ID in query results. |
| `device` | non-empty string | Path to the Linux GPIO chip device that owns the line. |
| `line` | integer, 0–4294967295 | Zero-based line offset within that chip. It must be less than the chip's line count. |

The `device` and `line` pair selects the physical line. The pin `id` is
independent of the session ID in `gpio-consumer` and the client's request ID.
Multiple names can map to the same location. Clients can query all aliases
but can initialize only one of them per session.

#### Mapping example

Look up header pin `"3"` in the [Rock 5B pin data](../assets/rock5b/gpio.json).
Find the function whose `type` is `"gpio"`. Its name is `GPIO4_B3`, its chip
is `gpiochip4`, and its line is `11`. That gives the first mapping above.
Use the board data to prepare the TOML file. The service reads the mappings
directly from TOML.
