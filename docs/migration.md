# GPIO client migration

See the [GPIO API](api/gpio.md) for current request and response objects.

## Get response status

Match successful reads on `status: "get_result"`. The Rust response decoder
rejects the old `pin_value` status. The request format and the scalar and
array forms of `value` are unchanged.

## Named targets and packed values

- In `init.target`, replace `"LED":{"mode":"output","pin":"GPIO1_B5"}` with
  `"GPIO1_B5":{"mode":"output"}`. Use `GPIO1_B5` in subsequent operations.
  The service rejects legacy bindings. Remove debug-client `--name` arguments.
- Replace initialization pin arrays with keys such as `"A|B"`. Each shared
  `initial` or `final` value applies one bit to every pin in the entry.
  Use separate entries when the bits differ.
- Replace combined read targets with arrays of individual names, such as
  `["A","B"]`. Expand packed writes into individual entries, such as
  `{"A":1,"B":0}`.
