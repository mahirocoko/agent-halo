use std::path::PathBuf;
use std::process::ExitCode;

fn main() -> ExitCode {
    let mut args = std::env::args_os().skip(1);
    let usage = || {
        "Usage: halo-app [--smoke [capture-directory] [--bridge executable] | --shell-smoke [capture-directory]]".to_owned()
    };
    let result = match args.next() {
        None => halo_app::run(|_| {}),
        Some(flag) if flag == "--shell-smoke" => {
            let captures = args.next().map(PathBuf::from);
            if args.next().is_some() {
                Err(usage())
            } else {
                halo_app::run_shell_smoke(captures)
            }
        }
        Some(flag) if flag == "--smoke-reopen" => match (args.next(), args.next(), args.next()) {
            (Some(profile), bridge, None) => {
                halo_app::run_smoke_reopen(&profile, bridge.map(PathBuf::from))
            }
            _ => Err(usage()),
        },
        Some(flag) if flag == "--smoke" => {
            let first = args.next();
            let (captures, next) = match first {
                Some(flag) if flag == "--bridge" => (None, Some(flag)),
                other => (other.map(PathBuf::from), args.next()),
            };
            match next {
                None => halo_app::run_smoke(captures, None),
                Some(flag) if flag == "--bridge" => match (args.next(), args.next()) {
                    (Some(path), None) => halo_app::run_smoke(captures, Some(PathBuf::from(path))),
                    _ => Err(usage()),
                },
                _ => Err(usage()),
            }
        }
        Some(_) => Err(usage()),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("halo-app: {error}");
            ExitCode::FAILURE
        }
    }
}
