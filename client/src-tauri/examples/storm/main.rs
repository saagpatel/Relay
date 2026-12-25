//! The storm: repeatable bad nights for Relay's relay route.
//!
//!   cargo run --example storm -- schedule --seed 7
//!   cargo run --example storm -- night --seed 7 [--cut|--silence|--no-faults]
//!       [--files 1] [--size-kib 2048] [--deadline-secs 120] [--idle-secs 3]
//!
//! A seed decides every accident (schedule.rs), a middleman applies them to
//! whole relay frames (middleman.rs), and each night ends in a verdict
//! (night.rs).

mod middleman;
mod night;
mod schedule;
mod server;

use std::time::Duration;

use night::{run_night, NightConfig};
use schedule::{Schedule, Shape};
use server::Server;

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
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let has = |name: &str| args.iter().any(|a| a == name);
    let seed: u64 = arg(&args, "--seed", 1);
    let files: u32 = arg(&args, "--files", 1);
    let file_bytes = arg(&args, "--size-kib", 2048usize) * 1024;
    let deadline = Duration::from_secs(arg(&args, "--deadline-secs", 120));
    // Shorter than the app's 30 seconds, so a silent night is over sooner.
    let idle = Duration::from_secs(arg(&args, "--idle-secs", 3));
    relay_lib::network::secure::set_idle_limit(idle);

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
    match args.first().map(String::as_str) {
        Some("schedule") => println!("{}", schedule.describe()),
        Some("night") => {
            let server = Server::start().expect("signaling server");
            let night = run_night(NightConfig {
                seed,
                files,
                file_bytes,
                deadline,
                schedule,
                server_url: server.url.clone(),
            })
            .await;
            print!("{}", night.report());
            if night.verdict.is_red() {
                drop(server);
                std::process::exit(1);
            }
        }
        _ => {
            eprintln!(
                "usage: storm schedule|night --seed N [--cut|--silence|--no-faults] [--files F] [--size-kib K] [--deadline-secs S] [--idle-secs S]"
            );
            std::process::exit(2);
        }
    }
}
