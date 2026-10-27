use std::process::Command;
use tempfile::TempDir;

fn bin() -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_gpiojsonsvc"));
    c.env_remove("GPIOJSONSVC_CONFIG");
    c
}

#[test]
fn help_and_version_describe_production_cli() {
    let output = bin().arg("--help").output().unwrap();
    assert!(output.status.success());
    let help = String::from_utf8(output.stdout).unwrap();
    assert!(help.contains("CONFIG"));
    assert!(!help.contains("--mock"));
    assert!(!help.contains("MOCK_LOG"));
    assert!(bin().arg("--version").output().unwrap().status.success());
}

#[test]
fn rejects_removed_mock_flag() {
    let output = bin().arg("--mock").output().unwrap();
    assert!(!output.status.success());
    assert!(
        String::from_utf8(output.stderr)
            .unwrap()
            .contains("unknown option")
    );
}

fn config(dir: &TempDir, device: &str, line: u32) -> std::path::PathBuf {
    let config = dir.path().join("config.toml");
    let socket = dir.path().join("service.sock");
    std::fs::write(&config,format!("[service]\nsocket={:?}\n[pins.gpiod]\nopaque={{id=26,device={device:?},line={line}}}\n",socket.to_str().unwrap())).unwrap();
    config
}

#[test]
fn invalid_device_fails_before_binding() {
    let dir = TempDir::new().unwrap();
    let chip = dir.path().join("regular-file");
    std::fs::write(&chip, "not gpio").unwrap();
    let config = config(&dir, chip.to_str().unwrap(), 0);
    let output = bin().arg(config).output().unwrap();
    assert!(!output.status.success());
    assert!(!dir.path().join("service.sock").exists());
}

#[test]
fn environment_config_discovery_rejects_missing_device() {
    let dir = TempDir::new().unwrap();
    let config = config(&dir, "/no/such/gpiochip", 0);
    let output = bin().env("GPIOJSONSVC_CONFIG", config).output().unwrap();
    assert!(!output.status.success());
    assert!(!dir.path().join("service.sock").exists());
}

#[test]
fn rejects_extra_arguments_and_invalid_config() {
    let output = bin().args(["a", "b"]).output().unwrap();
    assert!(!output.status.success());
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("bad.toml");
    std::fs::write(&path, "not toml").unwrap();
    assert!(!bin().arg(path).output().unwrap().status.success());
}
