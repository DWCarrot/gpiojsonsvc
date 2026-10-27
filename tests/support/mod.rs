#![allow(dead_code)]
use gpiojsonsvc::config::GPIODPinSpec;
use gpiojsonsvc::gpio::GPIODevice;
use gpiojsonsvc::gpio::sys::SysGPIODevice;
use libtest_mimic::Completion;
use libtest_mimic::Failed;
use libtest_mimic::Trial;
use nix::fcntl::Flock;
use nix::fcntl::FlockArg;
use std::collections::BTreeMap;
use std::fs::File;
use std::fs::OpenOptions;
use std::os::unix::fs::FileTypeExt;
use std::path::Path;
use std::path::PathBuf;
use std::time::Duration;
use std::time::Instant;

pub struct Fixture {
    pub chips: Vec<PathBuf>,
    pub sysfs: Vec<PathBuf>,
    _lock: Flock<File>,
    pulls: Vec<(PathBuf, String)>,
}

fn required(input: bool) -> bool {
    std::env::var_os("GPIOJSONSVC_REQUIRE_GPIO_SIM").is_some_and(|s| s == "1")
        || input && std::env::var_os("GPIOJSONSVC_REQUIRE_GPIO_SIM_INPUT").is_some_and(|s| s == "1")
}

fn component(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
        && value != "."
        && value != ".."
}

impl Fixture {
    fn discover(input: bool) -> Result<Self, String> {
        let state_path = Path::new("/run/gpiojsonsvc-gpio-sim/state.json");
        // Lock the existing topology's read-only state file. flock does not
        // require write permission; root and normal-user tests share this inode.
        let mut file =
            File::open(state_path).map_err(|e| format!("simulator not prepared: {e}"))?;
        let until = Instant::now() + Duration::from_secs(5);
        let guard = loop {
            match Flock::lock(file, FlockArg::LockExclusiveNonblock) {
                Ok(lock) => break lock,
                Err((f, e)) => {
                    file = f;
                    if e != nix::errno::Errno::EWOULDBLOCK {
                        return Err(e.to_string());
                    }
                    if Instant::now() >= until {
                        return Err("simulator test lock is busy".into());
                    }
                    std::thread::sleep(Duration::from_millis(20));
                }
            }
        };
        let state: serde_json::Value =
            serde_json::from_reader(&*guard).map_err(|e| e.to_string())?;
        if state["version"] != 1 {
            return Err("unsupported simulator state".into());
        }
        let device_name = state["device_name"]
            .as_str()
            .filter(|s| component(s))
            .ok_or("invalid simulator device name")?;
        let platform = PathBuf::from("/sys/devices/platform").join(device_name);
        let driver = std::fs::canonicalize(platform.join("driver"))
            .map_err(|e| format!("simulator driver unavailable: {e}"))?;
        if driver.file_name().and_then(|s| s.to_str()) != Some("gpio-sim") {
            return Err("state does not identify gpio-sim".into());
        }
        let configured = state["chips"].as_array().ok_or("missing chips")?;
        if configured.len() != 2 {
            return Err("expected the documented two-chip topology".into());
        }
        let mut fixture = Self {
            chips: Vec::new(),
            sysfs: Vec::new(),
            _lock: guard,
            pulls: Vec::new(),
        };
        for chip in configured {
            let kernel = chip["kernel_chip"]
                .as_str()
                .filter(|s| component(s))
                .ok_or("invalid kernel chip")?;
            let device = PathBuf::from("/dev").join(kernel);
            let link = chip["link"].as_str().ok_or("missing stable chip path")?;
            if std::fs::canonicalize(link).map_err(|e| e.to_string())? != device {
                return Err("stale chip link".into());
            }
            if !std::fs::metadata(&device)
                .map_err(|e| e.to_string())?
                .file_type()
                .is_char_device()
            {
                return Err("chip is not a character device".into());
            }
            let sysfs = platform.join(kernel);
            if !sysfs.join("sim_gpio7/value").exists() {
                return Err("expected eight simulated lines".into());
            }
            if chip["lines"].as_array().map(Vec::len) != Some(8) {
                return Err("state line count mismatch".into());
            }
            fixture.chips.push(PathBuf::from(link));
            fixture.sysfs.push(sysfs);
        }
        let d = SysGPIODevice::new(&fixture.mappings()).map_err(|e| e.to_string())?;
        d.validate_mappings().map_err(|e| e.to_string())?;
        if input {
            if unsafe { nix::libc::geteuid() } != 0 {
                return Err("input injection requires effective UID 0".into());
            }
            for dir in &fixture.sysfs {
                for offset in 0..8 {
                    let path = dir.join(format!("sim_gpio{offset}/pull"));
                    let _ = OpenOptions::new()
                        .write(true)
                        .open(&path)
                        .map_err(|e| format!("pull control unavailable: {e}"))?;
                    let previous = std::fs::read_to_string(&path).map_err(|e| e.to_string())?;
                    fixture.pulls.push((path, previous));
                }
            }
        }
        Ok(fixture)
    }

    pub fn mappings(&self) -> BTreeMap<String, GPIODPinSpec> {
        [
            ("A", 0, 1),
            ("IN", 0, 0),
            ("B", 1, 1),
            ("IN2", 1, 0),
            ("alias", 0, 1),
            ("last", 0, 7),
        ]
        .into_iter()
        .map(|(name, chip, line)| {
            (
                name.into(),
                GPIODPinSpec {
                    id: if name == "A" { 26 } else { line },
                    device: self.chips[chip].to_str().unwrap().into(),
                    line,
                },
            )
        })
        .collect()
    }

    pub fn value(&self, chip: usize, offset: usize) -> String {
        std::fs::read_to_string(self.sysfs[chip].join(format!("sim_gpio{offset}/value")))
            .unwrap()
            .trim()
            .to_owned()
    }

    pub fn input(&self, chip: usize, offset: usize, high: bool) {
        std::fs::write(
            self.sysfs[chip].join(format!("sim_gpio{offset}/pull")),
            if high { "pull-up" } else { "pull-down" },
        )
        .unwrap();
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        for (path, value) in &self.pulls {
            if let Err(e) = std::fs::write(path, value) {
                if std::thread::panicking() {
                    eprintln!("failed to restore {}: {e}", path.display());
                } else {
                    panic!("failed to restore {}: {e}", path.display());
                }
            }
        }
    }
}

pub fn simulator(name: &str, input: bool, case: impl FnOnce(Fixture) + Send + 'static) -> Trial {
    Trial::ignorable_test(name, move || {
        let fixture = match Fixture::discover(input) {
            Ok(f) => f,
            Err(reason) => {
                return if required(input) {
                    Err(Failed::from(reason))
                } else {
                    Ok(Completion::ignored_with(reason))
                };
            }
        };
        case(fixture);
        Ok(Completion::Completed)
    })
}

pub fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
}
