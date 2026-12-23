use std::path::PathBuf;
use std::process::ExitCode;

fn main() -> ExitCode {
    let mut args = std::env::args_os().skip(1);
    let usage = || {
        "Usage: halo-app [--smoke [capture-directory] | --shell-smoke [capture-directory]]"
            .to_owned()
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
        Some(flag) if flag == "--smoke-reopen" => match (args.next(), args.next()) {
            (Some(profile), None) => halo_app::run_smoke_reopen(&profile),
            _ => Err(usage()),
        },
        Some(flag) if flag == "--smoke" => {
            let captures = args.next().map(PathBuf::from);
            if args.next().is_some() {
                Err(usage())
            } else {
                halo_app::run_smoke(captures)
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
