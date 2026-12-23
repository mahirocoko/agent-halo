use crate::{BridgeConfig, BridgeProbe, probe};
use std::{
    io,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread::{self, JoinHandle},
    time::Duration,
};
use tokio::{sync::oneshot, time};

const INTERVAL: Duration = Duration::from_secs(1);
const FAILURE_LIMIT: u8 = 3;

/// Owns a standalone fallback subprocess only when the configured port is offline.
/// Dropping the handle or calling stop closes the child's stdio lease and joins.
pub struct BridgeSupervisor {
    shutdown: Option<oneshot::Sender<()>>,
    worker: Option<JoinHandle<()>>,
}

impl BridgeSupervisor {
    /// `executable` is the native halo-bridge binary with its `serve` subcommand.
    /// Use the configured fixed port so that external owners may be reused.
    pub fn start(executable: impl Into<PathBuf>, config: BridgeConfig) -> io::Result<Self> {
        let executable = executable.into().canonicalize()?;
        if !executable.is_file() || config.port == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "supervisor requires a bridge binary and a fixed port",
            ));
        }
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let (shutdown, stopped) = oneshot::channel();
        let worker = thread::Builder::new()
            .name("halo-bridge-supervisor".into())
            .spawn(move || runtime.block_on(supervise(&executable, &config, stopped)))?;
        Ok(Self {
            shutdown: Some(shutdown),
            worker: Some(worker),
        })
    }

    pub fn stop(mut self) {
        self.shutdown();
    }

    fn shutdown(&mut self) {
        if let Some(shutdown) = self.shutdown.take() {
            let _ = shutdown.send(());
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl Drop for BridgeSupervisor {
    fn drop(&mut self) {
        self.shutdown();
    }
}

async fn supervise(executable: &Path, config: &BridgeConfig, mut stopped: oneshot::Receiver<()>) {
    let mut child: Option<Child> = None;
    let mut failures = 0;
    let mut tick = time::interval(INTERVAL);
    tick.set_missed_tick_behavior(time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            biased;
            _ = &mut stopped => break,
            _ = tick.tick() => {}
        }
        if let Some(owned) = &mut child {
            match owned.try_wait() {
                Ok(Some(_)) => {
                    child.take();
                    failures = 0;
                }
                Err(_) => {
                    stop_child(child.take()).await;
                    failures = 0;
                }
                Ok(None) => {}
            }
        }
        let health = tokio::select! {
            biased;
            _ = &mut stopped => break,
            health = probe(config.port) => health,
        };
        if child.is_some() {
            if health == BridgeProbe::Healthy {
                failures = 0;
            } else {
                failures += 1;
                if failures >= FAILURE_LIMIT {
                    stop_child(child.take()).await;
                    failures = 0;
                }
            }
        } else if health == BridgeProbe::Offline {
            match spawn(executable, config) {
                Ok(owned) => child = Some(owned),
                Err(error) => {
                    eprintln!("Agent Halo could not start its standalone bridge: {error}")
                }
            }
        }
    }
    stop_child(child).await;
}

fn spawn(executable: &Path, config: &BridgeConfig) -> io::Result<Child> {
    Command::new(executable)
        .arg("serve")
        .arg("--port")
        .arg(config.port.to_string())
        .arg("--mod-dir")
        .arg(&config.mod_dir)
        .arg("--log-file")
        .arg(&config.log_file)
        .arg("--parent-stdio")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .spawn()
}

async fn stop_child(child: Option<Child>) {
    if let Some(mut child) = child {
        drop(child.stdin.take());
        let exit = time::timeout(Duration::from_millis(500), async {
            loop {
                if child.try_wait()?.is_some() {
                    return Ok::<_, io::Error>(());
                }
                time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await;
        if !matches!(exit, Ok(Ok(()))) {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}
