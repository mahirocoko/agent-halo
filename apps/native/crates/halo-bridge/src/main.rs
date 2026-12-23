use halo_bridge::{
    Bridge, BridgeConfig, BridgeProbe, BridgeSupervisor,
    hooks::{self, Provider},
    probe,
};
use std::{env, ffi::OsString, io, path::PathBuf, process::ExitCode};

const USAGE: &str = "Usage: halo-bridge [serve|supervise|probe|hook <agy|cursor|codex|letta>] [--mod-dir PATH] [--port PORT] [--log-file PATH] [--parent-stdio] [--event NAME]";

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    match run().await {
        Ok(code) => ExitCode::from(code),
        Err(error) => {
            eprintln!("halo-bridge: {error}");
            ExitCode::FAILURE
        }
    }
}

async fn run() -> Result<u8, Box<dyn std::error::Error>> {
    let mut args = env::args_os().skip(1).peekable();
    let command = match args.peek().and_then(|value| value.to_str()) {
        Some("serve" | "supervise" | "probe" | "hook") => args.next().unwrap(),
        _ => OsString::from("serve"),
    };
    let provider = if command == "hook" {
        Some(
            args.next()
                .and_then(|name| Provider::parse(name.to_str()?))
                .ok_or(USAGE)?,
        )
    } else {
        None
    };
    let mut mod_dir = None;
    let mut port = None;
    let mut log_file = None;
    let mut parent_stdio = false;
    let mut hook_event = None;
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--mod-dir") => mod_dir = Some(PathBuf::from(args.next().ok_or(USAGE)?)),
            Some("--port") => {
                port = Some(
                    args.next()
                        .and_then(|value| value.to_str()?.parse::<u16>().ok())
                        .ok_or(USAGE)?,
                )
            }
            Some("--log-file") => log_file = Some(PathBuf::from(args.next().ok_or(USAGE)?)),
            // Host is always normalized to IPv4 loopback, including legacy overrides.
            Some("--host") => {
                args.next().ok_or(USAGE)?;
            }
            Some("--parent-stdio") => parent_stdio = true,
            Some("--event") => hook_event = args.next().and_then(|value| value.into_string().ok()),
            Some("--help" | "-h") => {
                println!("{USAGE}");
                return Ok(0);
            }
            _ => return Err(USAGE.into()),
        }
    }
    let config = match mod_dir {
        Some(dir) => Ok(BridgeConfig::from_mod_dir(dir)),
        None => BridgeConfig::from_home(),
    }
    .map(|mut config| {
        if let Some(port) = port {
            config.port = port;
        }
        if let Some(log_file) = log_file {
            config.log_file = log_file;
        }
        config
    });
    if let Some(provider) = provider {
        let input = hooks::read_input(io::stdin().lock());
        let result = hooks::run(
            provider,
            hook_event.as_deref(),
            &input,
            config.as_ref().ok(),
        )
        .await;
        if let Some(response) = result.response {
            println!("{response}");
        }
        match result.delivery {
            hooks::HookDelivery::ConnectionClosed => {
                eprintln!(
                    "halo-bridge: hook delivery incomplete. The healthy bridge closed the verified connection."
                );
            }
            hooks::HookDelivery::Rejected => {
                eprintln!("halo-bridge: the bridge rejected a hook event.");
            }
            _ => {}
        }
        return Ok(0);
    }
    let config = config?;
    if command == "probe" {
        let health = probe(config.port).await;
        let (label, code) = match health {
            BridgeProbe::Healthy => ("healthy", 0),
            BridgeProbe::Occupied => ("occupied", 2),
            BridgeProbe::Offline => ("offline", 3),
        };
        println!("{label}");
        return Ok(code);
    }
    let mut shutdown = Shutdown::new(parent_stdio)?;
    if command == "supervise" {
        let supervisor = BridgeSupervisor::start(env::current_exe()?, config)?;
        shutdown.wait().await;
        supervisor.stop();
    } else {
        let bridge = Bridge::bind(config).await?;
        println!(
            "Agent Halo standalone bridge running on {}",
            bridge.address()
        );
        bridge.serve(shutdown.wait()).await?;
    }
    Ok(0)
}

struct Shutdown {
    lease: Option<tokio::sync::oneshot::Receiver<()>>,
    #[cfg(unix)]
    terminate: tokio::signal::unix::Signal,
    #[cfg(unix)]
    interrupt: tokio::signal::unix::Signal,
}

impl Shutdown {
    fn new(parent_stdio: bool) -> io::Result<Self> {
        let lease = if parent_stdio {
            let (closed, receiver) = tokio::sync::oneshot::channel();
            std::thread::Builder::new()
                .name("halo-bridge-parent-lease".into())
                .spawn(move || {
                    let _ = io::copy(&mut io::stdin().lock(), &mut io::sink());
                    let _ = closed.send(());
                })?;
            Some(receiver)
        } else {
            None
        };
        #[cfg(unix)]
        use tokio::signal::unix::{SignalKind, signal};
        Ok(Self {
            lease,
            #[cfg(unix)]
            terminate: signal(SignalKind::terminate())?,
            #[cfg(unix)]
            interrupt: signal(SignalKind::interrupt())?,
        })
    }

    async fn wait(&mut self) {
        let lease = async {
            if let Some(lease) = &mut self.lease {
                let _ = lease.await;
            } else {
                std::future::pending::<()>().await;
            }
        };
        #[cfg(unix)]
        tokio::select! {
            _ = lease => {},
            _ = self.terminate.recv() => {},
            _ = self.interrupt.recv() => {},
        }
        #[cfg(not(unix))]
        tokio::select! {
            _ = lease => {},
            _ = tokio::signal::ctrl_c() => {},
        }
    }
}
