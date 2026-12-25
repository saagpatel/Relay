//! The storm: repeatable bad nights for Relay's relay route.
//!
//!   cargo run --example storm -- schedule --seed 7
//!       [--cut|--silence|--no-faults] [--files 1] [--size-kib 2048]
//!
//! A seed decides every accident of a night (schedule.rs). This prints it.

mod schedule;
#[allow(dead_code)] // for the nights, which come next
mod server;

use schedule::{Schedule, Shape};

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
        _ => {
            eprintln!(
                "usage: storm schedule --seed N [--cut|--silence|--no-faults] [--files F] [--size-kib K]"
            );
            std::process::exit(2);
        }
    }
}
