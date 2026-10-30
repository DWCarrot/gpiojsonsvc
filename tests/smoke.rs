//! Production executable/UDS checks against the externally managed gpio-sim.
mod support;
use libtest_mimic::Arguments;
use serde_json::Value;
use serde_json::json;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;
use tokio::io::AsyncBufReadExt;
use tokio::io::AsyncWriteExt;
use tokio::io::BufReader;
use tokio::net::UnixStream;
use tokio::net::unix::OwnedReadHalf;
use tokio::net::unix::OwnedWriteHalf;
use tokio::process::Child;
use tokio::process::Command;

struct Service {
    child: Child,
    socket: PathBuf,
    _dir: tempfile::TempDir,
}

impl Service {
    async fn start(f: &support::Fixture) -> Self {
        let dir = tempfile::TempDir::new().unwrap();
        let socket = dir.path().join("service.sock");
        let config = dir.path().join("service.toml");
        let mut text = format!(
            "[service]\nsocket={:?}\n[pins.gpiod]\n",
            socket.to_str().unwrap()
        );
        for (name, spec) in f.mappings() {
            text.push_str(&format!(
                "{name:?}={{id={},device={:?},line={}}}\n",
                spec.id, spec.device, spec.line
            ));
        }
        std::fs::write(&config, text).unwrap();
        let child = Command::new(env!("CARGO_BIN_EXE_gpiojsonsvc"))
            .arg(config)
            .env_remove("GPIOJSONSVC_CONFIG")
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let mut service = Self {
            child,
            socket,
            _dir: dir,
        };
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                if service.socket.exists() {
                    break;
                }
                if let Some(status) = service.child.try_wait().unwrap() {
                    panic!("service exited before binding: {status}");
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        service
    }

    async fn connect(&self) -> Client {
        let (r, w) = UnixStream::connect(&self.socket)
            .await
            .unwrap()
            .into_split();
        Client {
            writer: w,
            reader: BufReader::new(r).lines(),
        }
    }

    async fn stop(&mut self) {
        nix::sys::signal::kill(
            nix::unistd::Pid::from_raw(self.child.id().unwrap() as i32),
            nix::sys::signal::Signal::SIGINT,
        )
        .unwrap();
        let status = tokio::time::timeout(Duration::from_secs(3), self.child.wait())
            .await
            .unwrap()
            .unwrap();
        assert!(status.success());
        assert!(!self.socket.exists());
    }
}

impl Drop for Service {
    fn drop(&mut self) {
        if self.child.try_wait().ok().flatten().is_none() {
            let _ = self.child.start_kill();
            if let Some(pid) = self.child.id() {
                // Reap before releasing the topology lock, including on test panic.
                unsafe { nix::libc::waitpid(pid as i32, std::ptr::null_mut(), 0) };
            }
        }
    }
}

struct Client {
    writer: OwnedWriteHalf,
    reader: tokio::io::Lines<BufReader<OwnedReadHalf>>,
}

impl Client {
    async fn send(&mut self, r: Value) {
        let mut bytes = serde_json::to_vec(&r).unwrap();
        bytes.push(b'\n');
        self.writer.write_all(&bytes).await.unwrap();
    }

    async fn recv(&mut self) -> Value {
        serde_json::from_str(
            &tokio::time::timeout(Duration::from_secs(3), self.reader.next_line())
                .await
                .unwrap()
                .unwrap()
                .expect("server ended"),
        )
        .unwrap()
    }

    async fn rpc(&mut self, r: Value) -> Value {
        let id = r["id"].clone();
        self.send(r).await;
        let response = self.recv().await;
        assert_eq!(response["id"], id);
        response
    }
}

fn main() {
    let cases = vec![
        support::simulator("uds_cross_chip_get_set_steps_and_validation", false, |f| {
            support::runtime().block_on(async{
    let mut service=Service::start(&f).await;let mut c=service.connect().await;
    assert_eq!(c.rpc(json!({"id":"pre","action":"get","target":"IN"})).await["status"],"error");
    assert_eq!(c.rpc(json!({"id":"bad","action":"init","target":{"missing":{"mode":"input"}}})).await["status"],"error");
    assert_eq!(c.rpc(json!({"id":"init","action":"init","target":{"A|B":{"mode":"output","initial":0},"IN|IN2":{"mode":"input"}}})).await["status"],"ok");
    assert_eq!(f.value(0,1),"0");assert_eq!(f.value(1,1),"0");
    let duplicate = c.rpc(json!({"id":"duplicate","action":"get","target":["IN2","IN","IN2"]})).await;
    assert_eq!(duplicate["status"], "error");
    let get = c.rpc(json!({"id":"get","action":"get","target":["IN2","IN"]})).await;
    assert_eq!(get["status"], "get_result");
    assert_eq!(get["value"].as_array().unwrap().len(), 2);
    assert_eq!(c.rpc(json!({"id":"set","action":"set","target":{"A":1,"B":0}})).await["status"],"ok");assert_eq!(f.value(0,1),"1");assert_eq!(f.value(1,1),"0");
    assert_eq!(c.rpc(json!({"id":"bad-step","action":"set","target":[{"A":0},{"lag":500,"missing":1}]})).await["status"],"error");assert_eq!(f.value(0,1),"1");
    c.send(json!({"id":"steps","action":"set","target":[{"A":0},{"lag":500,"A":1,"B":1},{"lag":500,"A":0}]})).await;
    // Observe intermediate values while the completion reply is still pending.
    let mut observed=Vec::new();let reply=tokio::time::timeout(Duration::from_secs(4),async{loop{tokio::select!{r=c.recv()=>break r,_=tokio::time::sleep(Duration::from_millis(10))=>{let state=(f.value(0,1),f.value(1,1));if observed.last()!=Some(&state){observed.push(state);}}}}}).await.unwrap();
    assert_eq!(reply["id"],"steps");assert_eq!(reply["status"],"ok");assert!(observed.contains(&("0".into(),"0".into())));assert!(observed.contains(&("1".into(),"1".into())));assert_eq!(f.value(0,1),"0");assert_eq!(f.value(1,1),"1");
    service.stop().await;
 });
        }),
        support::simulator(
            "uds_query_exclusivity_disconnect_and_sigint_release",
            false,
            |f| {
                support::runtime().block_on(async{
    let mut service=Service::start(&f).await;let mut owner=service.connect().await;let mut observer=service.connect().await;
    assert_eq!(observer.rpc(json!({"id":"query","action":"query","target":"gpio"})).await["status"],"query_result");
    assert_eq!(owner.rpc(json!({"id":"init","action":"init","target":{"A":{"mode":"output"}}})).await["status"],"ok");
    let info=observer.rpc(json!({"id":"query","action":"query","target":"gpio","pin":["A","alias"]})).await;assert_eq!(info["pins"]["A"]["id"],26);assert_eq!(info["pins"]["A"]["is_used"],true);
    assert_eq!(observer.rpc(json!({"id":"busy","action":"init","target":{"A":{"mode":"output"}}})).await["status"],"error");
    assert_eq!(owner.rpc(json!({"id":"set","action":"set","target":{"A":1}})).await["status"],"ok");assert_eq!(f.value(0,1),"1");drop(owner);
    tokio::time::timeout(Duration::from_secs(2),async{loop{let r=observer.rpc(json!({"id":"retry","action":"init","target":{"A":{"mode":"output","initial":0}}})).await;if r["status"]=="ok"{break;}tokio::time::sleep(Duration::from_millis(10)).await;}}).await.unwrap();
    service.stop().await;
    use gpiojsonsvc::gpio::GPIODevice;
    use gpiojsonsvc::gpio::sys::SysGPIODevice;
    let d=SysGPIODevice::new(&f.mappings()).unwrap();assert!(!d.inspect(&["A"]).unwrap()[0].used);
 });
            },
        ),
        support::simulator("uds_trigger_event_correlation", true, |f| {
            support::runtime().block_on(async{
    f.input(0,0,false);let mut service=Service::start(&f).await;let mut c=service.connect().await;assert_eq!(c.rpc(json!({"id":"trigger","action":"init","target":{"IN":{"mode":"trigger","edge":"both"}}})).await["status"],"ok");f.input(0,0,true);let event=c.recv().await;assert_eq!(event["id"],"trigger");assert_eq!(event["status"],"event");assert_eq!(event["event"]["target"],"IN");service.stop().await;
 });
        }),
    ];
    libtest_mimic::run(&Arguments::from_args(), cases).exit();
}
