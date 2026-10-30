# In-memory GPIO test support

The former XML mock implementation has been removed. A running development
service uses gpio-sim through the real GPIO implementation. Caller tests use
`gpio::mock::{MockGPIODevice, MockFixture, MockProbe}` from `cfg(test)` or the
`test-support` Cargo feature.

`MockGPIODevice::new(&pin_mappings, fixture)` returns a device and retained probe.
The fixture is a map of private test chip paths to dense vectors of external
input levels. Pin names resolve only through the configured mapping; mock paths
are test identifiers and are never opened as files. Devices cloned from one
fixture share line ownership; separately constructed fixtures remain isolated.

Use the common init/get/set operation traits and `GPIOGroup::poll_events` to
exercise callers. Pass the live group to each builder append, for example
`op.put(&group, &pin, value, attachment)`. Repeated get/set targets return
`DuplicatePin` without changing the existing attachment or value. Rejected
attachments receive no callback. Pin `readable()` and `writable()` capabilities
describe the initialized mode and both return false after release; GPIO operations still check
ownership and liveness. The probe provides:

- `snapshot()` — named line metadata and known logical/physical values;
- `take_operations()` — drain the default in-memory operation recorder;
- `set_input(name, physical)` — change an external input and wake edge polling;
- `fail_next(point, error)` — inject failure on a selected chip or event read;
- `set_observer(Some(callback))` — optionally observe owned operation records.

An omitted output initial value stays unknown until explicitly set. After drop,
external input state remains available, but no driven output level is promised.
Bias/drive are recorded configuration; the mock does not simulate their electrical
effects. Active-low conversion and edge filtering follow the common contract.

Operation records distinguish attempted/completed chip sets, gets, inspection,
successful group creation, and drop. Pins in those records retain weak allocation identities only. Their equality
and hash remain stable after group drop, but they do not retain name contents
or line ownership.
To verify final-write behavior, assert the matching set records precede the
`Dropped` record; do not infer final application from a post-release snapshot.

Per-operation callbacks run synchronously outside the state mutex and may borrow
local data. The optional stored observer is `FnMut + Send + 'static`, serialized
separately after releasing that mutex. Keep observers short, do not reenter the
observer, and do not panic during drop. Clear an observer that captures its own
probe when finished to avoid retaining that reference cycle. The stored record
sequence is authoritative when multiple threads notify observers concurrently.
No file log, polling watcher, or background observer task is needed.
