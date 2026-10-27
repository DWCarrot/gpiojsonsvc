//! Service TOML configuration: socket path and exact opaque pin mappings.

use std::collections::BTreeMap;
use std::ops::Range;
use std::path::Path;
use std::path::PathBuf;
use std::str;

use serde::Deserialize;
use thiserror::Error;

/// Environment variable that can supply the config file path.
pub const CONFIG_ENV_VAR: &str = "GPIOJSONSVC_CONFIG";

/// Default config file name when neither a positional path nor `GPIOJSONSVC_CONFIG` is set.
pub const DEFAULT_CONFIG_PATH: &str = "gpiojsonsvc.toml";

/// Default `service.gpio-consumer` when the TOML key is omitted.
pub const DEFAULT_GPIO_CONSUMER: &str = "svc_{id}";

/// Maximum length of the configured `service.gpio-consumer` string (not the rendered result).
pub const GPIO_CONSUMER_MAX_LEN: usize = 12;

/// Pin identity and libgpiod location for one exact protocol pin string.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct GPIODPinSpec {
    pub id: u32,
    pub device: String,
    pub line: u32,
}

#[derive(Debug, Deserialize)]
struct RawService {
    socket: String,
    #[serde(rename = "gpio-consumer", default = "default_gpio_consumer")]
    gpio_consumer: String,
}

fn default_gpio_consumer() -> String {
    DEFAULT_GPIO_CONSUMER.to_owned()
}

/// Validated `service.gpio-consumer` template or literal name.
///
/// Allowed characters are ASCII letters, digits, `-`, and `_`, plus at most one
/// exact `{id}` placeholder. Length is enforced on this configured string only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GpioConsumer {
    template: Box<[u8]>,
    arg: Option<Range<usize>>,
}

impl GpioConsumer {
    /// Parse and validate a configured consumer string.
    pub fn parse(value: impl AsRef<str>) -> Result<Self, ConfigError> {
        let value = value.as_ref();
        if value.is_empty() {
            return Err(ConfigError::EmptyGpioConsumer);
        }
        if value.len() > GPIO_CONSUMER_MAX_LEN {
            return Err(ConfigError::GpioConsumerTooLong {
                len: value.len(),
                max: GPIO_CONSUMER_MAX_LEN,
            });
        }
        let bytes = value.as_bytes();
        let mut i = 0;
        let mut arg = None;
        while i < bytes.len() {
            match bytes[i] {
                b'{' => {
                    if bytes.get(i..i + 4) == Some(b"{id}") && arg.is_none() {
                        arg = Some(i..i + 4);
                        i += 4;
                    } else {
                        return Err(ConfigError::InvalidGpioConsumer {
                            value: value.to_owned(),
                        });
                    }
                }
                b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' => i += 1,
                _ => {
                    return Err(ConfigError::InvalidGpioConsumer {
                        value: value.to_owned(),
                    });
                }
            }
        }
        Ok(Self {
            template: bytes.to_vec().into_boxed_slice(),
            arg,
        })
    }

    /// The validated configured string, before `{id}` expansion.
    pub fn as_str(&self) -> &str {
        unsafe { str::from_utf8_unchecked(&self.template) }
    }

    /// Replace the `{id}` placeholder with `session_id` in decimal.
    pub fn render(&self, session_id: u64) -> String {
        if let Some(range) = &self.arg {
            let id = session_id.to_string();
            let mut rendered = Vec::with_capacity(self.template.len() - range.len() + id.len());
            rendered.extend_from_slice(unsafe { self.template.get_unchecked(..range.start) });
            rendered.extend_from_slice(id.as_bytes());
            rendered.extend_from_slice(unsafe { self.template.get_unchecked(range.end..) });
            unsafe { String::from_utf8_unchecked(rendered) }
        } else {
            unsafe { String::from_utf8_unchecked(self.template.to_vec()) }
        }
    }
}

impl Default for GpioConsumer {
    fn default() -> Self {
        Self::parse(DEFAULT_GPIO_CONSUMER).expect("default gpio-consumer is valid")
    }
}

#[derive(Debug, Deserialize)]
struct RawPins {
    gpiod: BTreeMap<String, GPIODPinSpec>,
}

#[derive(Debug, Deserialize)]
struct RawConfig {
    service: RawService,
    pins: RawPins,
}

/// Validated service settings and full-string pin maps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceConfig {
    pub socket: String,
    pub gpio_consumer: GpioConsumer,
    gpiod_pins: BTreeMap<String, GPIODPinSpec>,
}

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("failed to read config file {}: {source}", path.display())]
    Read {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("failed to parse config{}: {source}", path.as_ref().map(|path| format!(" {}", path.display())).unwrap_or_default())]
    Parse {
        path: Option<PathBuf>,
        #[source]
        source: toml::de::Error,
    },
    #[error("service.socket must be a non-empty path")]
    EmptySocket,
    #[error("config [pins.gpiod] must contain at least one mapping")]
    EmptyPinMap,
    #[error("pin mapping keys must be non-empty")]
    EmptyPinKey,
    #[error("{0}")]
    InvalidPinKey(String),
    #[error("pin `{pin}` has an empty device path")]
    EmptyDevice { pin: String },
    #[error("service.gpio-consumer must be a non-empty string")]
    EmptyGpioConsumer,
    #[error(
        "service.gpio-consumer `{value}` is invalid: only ASCII letters, digits, '-', '_', and at most one exact `{{id}}` placeholder are allowed"
    )]
    InvalidGpioConsumer { value: String },
    #[error("service.gpio-consumer must be at most {max} characters (got {len})")]
    GpioConsumerTooLong { len: usize, max: usize },
}

/// Resolve the config file path: positional CLI path, then `GPIOJSONSVC_CONFIG`, then `gpiojsonsvc.toml`.
pub fn resolve_config_path(cli_path: Option<&Path>, env_path: Option<&str>) -> PathBuf {
    if let Some(path) = cli_path {
        return path.to_owned();
    }
    if let Some(path) = env_path.filter(|path| !path.is_empty()) {
        return PathBuf::from(path);
    }
    PathBuf::from(DEFAULT_CONFIG_PATH)
}

impl ServiceConfig {
    /// Load and validate TOML from a string.
    pub fn from_toml_str(contents: &str) -> Result<Self, ConfigError> {
        Self::from_toml_str_at(contents, None)
    }

    /// Load and validate TOML from `path`.
    pub fn load_from_path(path: &Path) -> Result<Self, ConfigError> {
        let contents = std::fs::read_to_string(path).map_err(|source| ConfigError::Read {
            path: path.to_owned(),
            source,
        })?;
        Self::from_toml_str_at(&contents, Some(path.to_owned()))
    }

    /// Discover the config file, then load it.
    pub fn load(cli_path: Option<&Path>) -> Result<Self, ConfigError> {
        let env_path = std::env::var(CONFIG_ENV_VAR).ok();
        let path = resolve_config_path(cli_path, env_path.as_deref());
        Self::load_from_path(&path)
    }

    /// Exact lookup of a complete protocol pin string in `[pins.gpiod]`.
    /// No rewriting or case folding.
    pub fn resolve_gpiod_pin(&self, pin: &str) -> Option<&GPIODPinSpec> {
        self.gpiod_pins.get(pin)
    }

    pub fn gpiod_pins(&self) -> &BTreeMap<String, GPIODPinSpec> {
        &self.gpiod_pins
    }

    fn from_toml_str_at(contents: &str, path: Option<PathBuf>) -> Result<Self, ConfigError> {
        let raw: RawConfig =
            toml::from_str(contents).map_err(|source| ConfigError::Parse { path, source })?;
        Self::from_raw(raw)
    }

    fn from_raw(raw: RawConfig) -> Result<Self, ConfigError> {
        if raw.service.socket.is_empty() {
            return Err(ConfigError::EmptySocket);
        }
        if raw.pins.gpiod.is_empty() {
            return Err(ConfigError::EmptyPinMap);
        }

        for (pin, spec) in &raw.pins.gpiod {
            if pin.is_empty() {
                return Err(ConfigError::EmptyPinKey);
            }
            crate::protocol::request::validate_pin_name(pin).map_err(ConfigError::InvalidPinKey)?;
            if spec.device.is_empty() {
                return Err(ConfigError::EmptyDevice { pin: pin.clone() });
            }
        }

        Ok(Self {
            socket: raw.service.socket,
            gpio_consumer: GpioConsumer::parse(raw.service.gpio_consumer)?,
            gpiod_pins: raw.pins.gpiod,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;
    use std::path::PathBuf;

    use tempfile::TempDir;

    use super::ConfigError;
    use super::DEFAULT_CONFIG_PATH;
    use super::DEFAULT_GPIO_CONSUMER;
    use super::GPIO_CONSUMER_MAX_LEN;
    use super::GPIODPinSpec;
    use super::GpioConsumer;
    use super::ServiceConfig;
    use super::resolve_config_path;

    const SAMPLE: &str = r#"
[service]
socket = "/tmp/gpiojsonsvc.sock"

[pins.gpiod]
"gpiochip0:7" = { id = 7, device = "/path/to/gpiochip0.xml", line = 7 }
"GPIO1_B5" = { id = 26, device = "/path/to/gpiochip1.xml", line = 13 }
"#;

    fn pins_toml(gpio_consumer: Option<&str>) -> String {
        let consumer = match gpio_consumer {
            Some(value) => format!("gpio-consumer = {value:?}\n"),
            None => String::new(),
        };
        format!(
            r#"
[service]
socket = "/tmp/gpiojsonsvc.sock"
{consumer}
[pins.gpiod]
"gpiochip0:7" = {{ id = 7, device = "/path/to/gpiochip0.xml", line = 7 }}
"#
        )
    }

    fn assert_sample(config: &ServiceConfig) {
        assert_eq!(config.socket, "/tmp/gpiojsonsvc.sock");
        assert_eq!(config.gpio_consumer.as_str(), DEFAULT_GPIO_CONSUMER);
        assert_eq!(
            config.resolve_gpiod_pin("gpiochip0:7"),
            Some(&GPIODPinSpec {
                id: 7,
                device: "/path/to/gpiochip0.xml".to_owned(),
                line: 7,
            })
        );
        assert_eq!(
            config.resolve_gpiod_pin("GPIO1_B5"),
            Some(&GPIODPinSpec {
                id: 26,
                device: "/path/to/gpiochip1.xml".to_owned(),
                line: 13,
            })
        );
    }

    #[test]
    fn maps_opaque_pin_strings_by_exact_key() {
        let config = ServiceConfig::from_toml_str(SAMPLE).expect("sample config");
        assert_sample(&config);
        assert_eq!(config.gpiod_pins().len(), 2);
    }

    #[test]
    fn preserves_explicit_pin_id_independently_of_pin_name_and_location() {
        for id in [0, 139, u32::MAX] {
            let toml = SAMPLE.replace("id = 26", &format!("id = {id}"));
            let config = ServiceConfig::from_toml_str(&toml).expect("explicit pin id");
            let pin = config.resolve_gpiod_pin("GPIO1_B5").expect("pin");
            assert_eq!(pin.id, id);
            assert_eq!(pin.device, "/path/to/gpiochip1.xml");
            assert_eq!(pin.line, 13);
        }
    }

    #[test]
    fn rejects_missing_pin_id() {
        let toml = SAMPLE.replace("id = 26, ", "");
        let error = ServiceConfig::from_toml_str(&toml).expect_err("missing pin id");
        match error {
            ConfigError::Parse { source, .. } => {
                assert!(source.to_string().contains("missing field `id`"));
            }
            other => panic!("unexpected error: {other}"),
        }
    }

    #[test]
    fn rejects_non_u32_pin_ids() {
        for value in ["-1", "4294967296", "1.5", "\"45\"", "true"] {
            let toml = SAMPLE.replace("id = 26", &format!("id = {value}"));
            let error =
                ServiceConfig::from_toml_str(&toml).expect_err(&format!("invalid pin id {value}"));
            assert!(matches!(error, ConfigError::Parse { .. }));
        }
    }

    #[test]
    fn rock5b_sample_pin_ids_match_board_gpio_indices() {
        let config = ServiceConfig::from_toml_str(include_str!("../assets/rock5b/config.toml"))
            .expect("Rock5B sample config");
        let board: serde_json::Value =
            serde_json::from_str(include_str!("../assets/rock5b/gpio.json"))
                .expect("Rock5B GPIO data");
        let mut checked = 0;
        for (index, entry) in board.as_object().expect("header pins") {
            for function in entry["function"].as_array().expect("pin functions") {
                if function["type"] != "gpio" {
                    continue;
                }
                let name = function["name"].as_str().expect("GPIO name");
                let pin = config.resolve_gpiod_pin(name).expect("mapped GPIO");
                assert_eq!(
                    pin.id,
                    index.parse::<u32>().expect("GPIO index"),
                    "pin {name}"
                );
                checked += 1;
            }
        }
        assert_eq!(checked, config.gpiod_pins().len());
    }

    #[test]
    fn lookup_is_exact_and_does_not_infer_device_or_line() {
        let config = ServiceConfig::from_toml_str(SAMPLE).expect("sample config");

        assert!(config.resolve_gpiod_pin("GPIOCHIP0:7").is_none());
        assert!(config.resolve_gpiod_pin("gpiochip0: 7").is_none());
        assert!(config.resolve_gpiod_pin("gpiochip0:07").is_none());
        assert!(config.resolve_gpiod_pin("gpio1_b5").is_none());
        assert!(config.resolve_gpiod_pin("GPIO1_B5 ").is_none());
        assert!(
            config
                .resolve_gpiod_pin("/path/to/gpiochip0.xml:7")
                .is_none()
        );
    }

    #[test]
    fn two_pin_strings_may_share_one_device() {
        let toml = r#"
[service]
socket = "/run/gpiojsonsvc.sock"

[pins.gpiod]
"gpiochip0:7" = { id = 7, device = "/dev/gpiochip0", line = 7 }
"GPIO1_B5" = { id = 26, device = "/dev/gpiochip0", line = 13 }
"#;
        let config = ServiceConfig::from_toml_str(toml).expect("shared device");
        let first = config.resolve_gpiod_pin("gpiochip0:7").expect("first pin");
        let second = config.resolve_gpiod_pin("GPIO1_B5").expect("second pin");
        assert_eq!(first.device, second.device);
        assert_eq!(first.device, "/dev/gpiochip0");
        assert_eq!(first.line, 7);
        assert_eq!(second.line, 13);
    }

    #[test]
    fn rejects_empty_pin_map() {
        let toml = r#"
[service]
socket = "/tmp/gpiojsonsvc.sock"

[pins.gpiod]
"#;
        let error = ServiceConfig::from_toml_str(toml).expect_err("empty pins");
        assert!(matches!(error, ConfigError::EmptyPinMap));
    }

    #[test]
    fn rejects_empty_pin_key() {
        let toml = r#"
[service]
socket = "/tmp/gpiojsonsvc.sock"

[pins.gpiod]
"" = { id = 0, device = "/dev/gpiochip0", line = 0 }
"#;
        let error = ServiceConfig::from_toml_str(toml).expect_err("empty key");
        assert!(matches!(error, ConfigError::EmptyPinKey));
    }

    #[test]
    fn rejects_empty_device() {
        let toml = r#"
[service]
socket = "/tmp/gpiojsonsvc.sock"

[pins.gpiod]
"GPIO1_B5" = { id = 26, device = "", line = 13 }
"#;
        let error = ServiceConfig::from_toml_str(toml).expect_err("empty device");
        match error {
            ConfigError::EmptyDevice { pin } => assert_eq!(pin, "GPIO1_B5"),
            other => panic!("unexpected error: {other}"),
        }
    }

    #[test]
    fn rejects_empty_socket() {
        let toml = r#"
[service]
socket = ""

[pins.gpiod]
"GPIO1_B5" = { id = 26, device = "/dev/gpiochip0", line = 13 }
"#;
        let error = ServiceConfig::from_toml_str(toml).expect_err("empty socket");
        assert!(matches!(error, ConfigError::EmptySocket));
    }

    #[test]
    fn rejects_missing_device_field() {
        let toml = r#"
[service]
socket = "/tmp/gpiojsonsvc.sock"

[pins.gpiod]
"GPIO1_B5" = { id = 26, line = 13 }
"#;
        let error = ServiceConfig::from_toml_str(toml).expect_err("missing device");
        assert!(matches!(error, ConfigError::Parse { .. }));
    }

    #[test]
    fn rejects_missing_line_field() {
        let toml = r#"
[service]
socket = "/tmp/gpiojsonsvc.sock"

[pins.gpiod]
"GPIO1_B5" = { id = 26, device = "/dev/gpiochip0" }
"#;
        let error = ServiceConfig::from_toml_str(toml).expect_err("missing line");
        assert!(matches!(error, ConfigError::Parse { .. }));
    }

    #[test]
    fn rejects_non_u32_line() {
        let toml = r#"
[service]
socket = "/tmp/gpiojsonsvc.sock"

[pins.gpiod]
"GPIO1_B5" = { id = 26, device = "/dev/gpiochip0", line = -1 }
"#;
        let error = ServiceConfig::from_toml_str(toml).expect_err("negative line");
        assert!(matches!(error, ConfigError::Parse { .. }));
    }

    #[test]
    fn resolve_config_path_prefers_cli_then_env_then_default() {
        let cli = Path::new("/explicit/cli.toml");
        assert_eq!(
            resolve_config_path(Some(cli), Some("/from/env.toml")),
            PathBuf::from("/explicit/cli.toml")
        );
        assert_eq!(
            resolve_config_path(None, Some("/from/env.toml")),
            PathBuf::from("/from/env.toml")
        );
        assert_eq!(
            resolve_config_path(None, Some("")),
            PathBuf::from(DEFAULT_CONFIG_PATH)
        );
        assert_eq!(
            resolve_config_path(None, None),
            PathBuf::from(DEFAULT_CONFIG_PATH)
        );
    }

    #[test]
    fn load_from_path_reads_validated_toml() {
        let dir = TempDir::new().expect("tempdir");
        let path = dir.path().join("gpiojsonsvc.toml");
        fs::write(&path, SAMPLE).expect("write config");
        let config = ServiceConfig::load_from_path(&path).expect("load");
        assert_sample(&config);
    }

    #[test]
    fn load_from_path_reports_missing_file() {
        let path = Path::new("/no/such/gpiojsonsvc.toml");
        let error = ServiceConfig::load_from_path(path).expect_err("missing file");
        match error {
            ConfigError::Read { path: reported, .. } => assert_eq!(reported, path),
            other => panic!("unexpected error: {other}"),
        }
    }

    #[test]
    fn load_discovers_path_then_reads_file() {
        let dir = TempDir::new().expect("tempdir");
        let path = dir.path().join("from-cli.toml");
        fs::write(&path, SAMPLE).expect("write config");
        let config = ServiceConfig::load(Some(&path)).expect("load via cli path");
        assert_sample(&config);
    }

    #[test]
    fn gpio_consumer_defaults_to_svc_id_template() {
        let config = ServiceConfig::from_toml_str(&pins_toml(None)).expect("default consumer");
        assert_eq!(config.gpio_consumer.as_str(), "svc_{id}");
        assert_eq!(config.gpio_consumer, GpioConsumer::default());
        assert_eq!(config.gpio_consumer.render(1), "svc_1");
        assert_eq!(config.gpio_consumer.render(42), "svc_42");
    }

    #[test]
    fn gpio_consumer_literal_name_is_unchanged_by_render() {
        let config =
            ServiceConfig::from_toml_str(&pins_toml(Some("myapp"))).expect("literal consumer");
        assert_eq!(config.gpio_consumer.as_str(), "myapp");
        assert_eq!(config.gpio_consumer.render(7), "myapp");
    }

    #[test]
    fn gpio_consumer_expands_the_id_placeholder() {
        let config =
            ServiceConfig::from_toml_str(&pins_toml(Some("s{id}"))).expect("short template");
        assert_eq!(config.gpio_consumer.render(9), "s9");

        let config =
            ServiceConfig::from_toml_str(&pins_toml(Some("{id}_svc"))).expect("leading id");
        assert_eq!(config.gpio_consumer.render(3), "3_svc");
    }

    #[test]
    fn gpio_consumer_allows_boundary_characters_and_max_configured_length() {
        let allowed = "_A0-{id}-z9_";
        assert_eq!(allowed.len(), GPIO_CONSUMER_MAX_LEN);
        let config =
            ServiceConfig::from_toml_str(&pins_toml(Some(allowed))).expect("boundary consumer");
        assert_eq!(config.gpio_consumer.as_str(), allowed);
        assert_eq!(config.gpio_consumer.render(2), "_A0-2-z9_");

        let at_limit = "abcdefghijkl";
        assert_eq!(at_limit.len(), GPIO_CONSUMER_MAX_LEN);
        let config =
            ServiceConfig::from_toml_str(&pins_toml(Some(at_limit))).expect("max length literal");
        assert_eq!(config.gpio_consumer.render(99), at_limit);
    }

    #[test]
    fn gpio_consumer_does_not_limit_rendered_length() {
        let consumer = GpioConsumer::parse("svc_{id}").expect("default-shaped template");
        let rendered = consumer.render(1_234_567_890);
        assert!(rendered.len() > GPIO_CONSUMER_MAX_LEN);
        assert_eq!(rendered, "svc_1234567890");
    }

    #[test]
    fn rejects_empty_gpio_consumer() {
        let error = ServiceConfig::from_toml_str(&pins_toml(Some(""))).expect_err("empty consumer");
        assert!(matches!(error, ConfigError::EmptyGpioConsumer));
    }

    #[test]
    fn rejects_invalid_gpio_consumer_values() {
        for value in [
            "{ID}",
            "{id",
            "{foo}",
            "{",
            "}",
            "svc {id}",
            "svc.id",
            "café",
            "a{id}b{id}",
            "{id}{id}",
        ] {
            let error = ServiceConfig::from_toml_str(&pins_toml(Some(value)))
                .expect_err(&format!("expected invalid consumer {value:?}"));
            match error {
                ConfigError::InvalidGpioConsumer { value: reported } => {
                    assert_eq!(reported, value);
                }
                other => panic!("unexpected error for {value:?}: {other}"),
            }
        }
    }

    #[test]
    fn rejects_gpio_consumer_longer_than_max_configured_length() {
        let too_long = "abcdefghijklm";
        assert_eq!(too_long.len(), GPIO_CONSUMER_MAX_LEN + 1);
        let error = ServiceConfig::from_toml_str(&pins_toml(Some(too_long)))
            .expect_err("overlong consumer");
        match error {
            ConfigError::GpioConsumerTooLong { len, max } => {
                assert_eq!(len, too_long.len());
                assert_eq!(max, GPIO_CONSUMER_MAX_LEN);
            }
            other => panic!("unexpected error: {other}"),
        }
    }

    #[test]
    fn rejects_reserved_pin_names() {
        for name in ["A|B", "lag"] {
            let toml = format!(
                "[service]\nsocket = '/tmp/test.sock'\n[pins.gpiod]\n'{name}' = {{ id = 0, device = '/dev/gpiochip0', line = 0 }}"
            );
            assert!(matches!(
                ServiceConfig::from_toml_str(&toml),
                Err(ConfigError::InvalidPinKey(_))
            ));
        }
    }
}
