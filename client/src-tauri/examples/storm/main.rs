//! The storm: repeatable bad nights for Relay's relay route.
//!
//!   cargo run --example storm -- run --seed 1 --nights 1000 --out storm-out
//!   cargo run --example storm -- report --seed 1 --nights 1000 --out storm-out
//!   cargo run --example storm -- night --seed 7 [--cut|--silence|--no-faults]
//!   cargo run --example storm -- schedule --seed 7
//!
//! A seed decides every accident (schedule.rs), a middleman applies them to
//! whole relay frames (middleman.rs), and each night ends in a verdict
//! (night.rs). With `--resume` the receiver keeps what arrived, and a night that
//! did not end well gets a second try, which must finish it.
//! `run` plays many nights and draws a map (run.rs, map.rs);
//! `report` draws it again from rows collected in one folder.

mod map;
mod middleman;
mod night;
mod run;
mod schedule;
mod server;

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use schedule::{Schedule, Shape};
use server::Server;

const USAGE: &str = "usage: storm run|report|night|schedule
  run, report:     --seed FIRST --nights N --out DIR, and for run --parts P
  night, schedule: --seed N [--cut|--silence|--no-faults] [--files F] [--size-kib K]
  run, night:      [--deadline-secs 60] [--idle-secs 3] [--resume], and for run --cut";

/// The value after `name`, or `default` when it is absent.
fn arg<T: std::str::FromStr>(args: &[String], name: &str, default: T) -> T {
    let Some(at) = args.iter().position(|a| a == name) else {
        return default;
    };
    match args.get(at + 1).and_then(|v| v.parse().ok()) {
        Some(value) => value,
        None => {
            eprintln!("{name} needs a value");
            std::process::exit(2);
        }
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match command(&args).await {
        Ok(text) => {
            print!("{text}");
            ExitCode::SUCCESS
        }
        Err(text) => {
            eprintln!("{text}");
            ExitCode::FAILURE
        }
    }
}

async fn command(args: &[String]) -> Result<String, String> {
    let has = |name: &str| args.iter().any(|a| a == name);
    let seed: u64 = arg(args, "--seed", 1);
    let nights: u64 = arg(args, "--nights", 1000);
    let out: PathBuf = arg(args, "--out", PathBuf::from("storm-out"));
    let deadline = Duration::from_secs(arg(args, "--deadline-secs", 60));
    // Shorter than the app's 30 seconds, so a silent night is over sooner.
    let idle = Duration::from_secs(arg(args, "--idle-secs", 3));
    relay_lib::network::secure::set_idle_limit(idle);

    let one_schedule = || {
        let (files, file_bytes) = run::load(seed);
        let files: u32 = arg(args, "--files", files);
        let file_bytes = arg(args, "--size-kib", file_bytes / 1024) * 1024;
        let shape = Shape::for_transfer(file_bytes as u64, files);
        let schedule = if has("--no-faults") {
            Schedule::none(seed)
        } else if has("--silence") {
            Schedule::one_silence(seed, shape, 50)
        } else if has("--cut") {
            Schedule::one_cut(seed, shape)
        } else {
            Schedule::from_seed(seed, shape)
        };
        (files, file_bytes, schedule)
    };

    match args.first().map(String::as_str) {
        Some("schedule") => Ok(one_schedule().2.describe() + "\n"),
        Some("night") => {
            let (files, file_bytes, schedule) = one_schedule();
            let server = Server::start()?;
            let night = night::run_night(night::NightConfig {
                seed,
                files,
                file_bytes,
                deadline,
                schedule,
                server_url: server.url.clone(),
                resume: has("--resume"),
            })
            .await;
            if night.verdict.is_red() {
                Err(night.report())
            } else {
                Ok(night.report())
            }
        }
        Some("run") => {
            run::new_folder(&out)?;
            let played = run::run_all(&run::RunConfig {
                first_seed: seed,
                nights,
                parts: arg(args, "--parts", 4u64).max(1),
                deadline,
                out: out.clone(),
                resume: has("--resume"),
                cuts: has("--cut"),
            })
            .await;
            // Draw what was recorded, even when the run broke off.
            let report = run::report(&out, seed, nights);
            played?;
            report
        }
        Some("report") => run::report(&out, seed, nights),
        _ => Err(USAGE.into()),
    }
}
