//! Many nights: split into parts that run side by side, each with its own
//! signaling server. Every night leaves one JSON line the moment it ends, so a
//! run that is stopped keeps its rows, and runs over different seeds can be
//! put together in one folder.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

use relay_lib::network::secure::idle_limit;
use serde_json::{json, Value};

use crate::night::{run_night, Night, NightConfig, Verdict};
use crate::schedule::{Schedule, Shape};
use crate::server::Server;

#[derive(Clone)]
pub struct RunConfig {
    pub first_seed: u64,
    pub nights: u64,
    pub parts: u64,
    pub deadline: Duration,
    pub out: PathBuf,
    /// Keep broken transfers and try each of them again.
    pub resume: bool,
    /// One cut at a random place instead of the mixed accidents.
    pub cuts: bool,
}

/// What the night with this seed sends, as (files, bytes per file): one big
/// file, a few middling ones, or more tiny ones than the sender keeps in flight.
pub fn load(seed: u64) -> (u32, usize) {
    match seed % 4 {
        1 => (8, 300 * 1024),
        3 => (40, 5 * 1024),
        _ => (1, 2048 * 1024),
    }
}

/// The night with this seed, exactly as every run of this kind plays it.
fn night(seed: u64, cfg: &RunConfig, server: &Server) -> NightConfig {
    let (files, file_bytes) = load(seed);
    let shape = Shape::for_transfer(file_bytes as u64, files);
    NightConfig {
        seed,
        files,
        file_bytes,
        deadline: cfg.deadline,
        schedule: if cfg.cuts {
            Schedule::one_cut(seed, shape)
        } else {
            Schedule::from_seed(seed, shape)
        },
        server_url: server.url.clone(),
        resume: cfg.resume,
    }
}

/// A run needs a folder without rows: old ones beside new ones could hide what
/// this run finds.
pub fn new_folder(out: &Path) -> Result<(), String> {
    std::fs::create_dir_all(out).map_err(|e| e.to_string())?;
    if row_files(out)?.is_empty() {
        return Ok(());
    }
    let out = out.display();
    Err(format!("{out} already holds rows; choose a new folder"))
}

/// Run every night, `parts` at a time. Night `i` has seed `first_seed + i`.
pub async fn run_all(cfg: &RunConfig) -> Result<(), String> {
    let mut parts = Vec::new();
    for part in 0..cfg.parts {
        let name = format!("nights-from-{}-part-{part}.jsonl", cfg.first_seed);
        let mut out = std::fs::File::create(cfg.out.join(name)).map_err(|e| e.to_string())?;
        let seeds =
            (cfg.first_seed + part..cfg.first_seed + cfg.nights).step_by(cfg.parts as usize);
        let cfg = cfg.clone();
        parts.push(tokio::spawn(async move {
            let server = Server::start()?;
            for seed in seeds {
                let night = run_night(night(seed, &cfg, &server)).await;
                writeln!(out, "{}", row(&night)).map_err(|e| e.to_string())?;
            }
            Ok::<(), String>(())
        }));
    }
    for part in parts {
        part.await.map_err(|e| e.to_string())??;
    }
    Ok(())
}

fn row(night: &Night) -> Value {
    json!({
        "seed": night.seed,
        "files": night.files,
        "kib": night.file_bytes / 1024,
        "schedule": night.schedule,
        "applied": night.applied_labels(),
        "verdict": night.verdict.label(),
        "red": night.verdict.is_red(),
        "sender": night.sender,
        "receiver": night.receiver,
        "second": night.second,
        "had_percent": night.had_and_sent.map(|(had, _)| had),
        "sent_again_percent": night.had_and_sent.map(|(_, sent)| sent),
        "ms": night.elapsed_ms,
        "idle": idle_limit().as_secs(),
    })
}

fn row_files(out: &Path) -> Result<Vec<PathBuf>, String> {
    let mut files = Vec::new();
    for entry in std::fs::read_dir(out).map_err(|e| e.to_string())? {
        let path = entry.map_err(|e| e.to_string())?.path();
        if path.extension().is_some_and(|e| e == "jsonl") {
            files.push(path);
        }
    }
    Ok(files)
}

/// The rows of the nights from `first_seed` on in `out`. A seed that is there
/// twice is an error: one of the two nights would be lost.
fn read_rows(out: &Path, first_seed: u64, nights: u64) -> Result<BTreeMap<u64, Value>, String> {
    let mut rows = BTreeMap::new();
    for path in row_files(out)? {
        let text = std::fs::read_to_string(&path).map_err(|e| e.to_string())?;
        // A line cut short by a stopped run is a missing night, never a good one.
        for row in text
            .lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        {
            if let Some(seed) = row["seed"].as_u64() {
                let wanted = (first_seed..first_seed + nights).contains(&seed);
                if wanted && rows.insert(seed, row).is_some() {
                    return Err(format!("seed {seed} is there twice"));
                }
            }
        }
    }
    Ok(rows)
}

/// Write the map page and a short summary next to the rows. Fails, after
/// writing them, when a night is missing or red.
pub fn report(out: &Path, first_seed: u64, nights: u64) -> Result<String, String> {
    let rows = read_rows(out, first_seed, nights)?;
    let last_seed = first_seed + nights.saturating_sub(1);
    let mut summary = format!(
        "{} of {nights} nights ran (seeds {first_seed} to {last_seed})\n",
        rows.len()
    );
    for verdict in Verdict::ALL {
        let label = verdict.label();
        let n = rows.values().filter(|r| r["verdict"] == label).count();
        summary.push_str(&format!("{label}: {n}\n"));
    }
    let again = rows
        .values()
        .filter(|r| r["second"].as_str().is_some_and(|s| !s.is_empty()));
    summary.push_str(&format!("tried a second time: {}\n", again.count()));
    let had = |r: &&Value| r["had_percent"].as_u64().is_some_and(|had| had > 0);
    let went_on = rows.values().filter(had).count();
    summary.push_str(&format!("went on where it broke: {went_on}\n"));
    let red: Vec<&Value> = rows.values().filter(|r| r["red"] != false).collect();
    summary.push_str(&format!("red: {}\n", red.len()));
    for r in &red {
        summary.push_str(&format!("  {} {}\n", r["verdict"], r["schedule"]));
    }
    let page = crate::map::page(&rows, first_seed, nights);
    std::fs::write(out.join("map.html"), page).map_err(|e| e.to_string())?;
    std::fs::write(out.join("summary.txt"), &summary).map_err(|e| e.to_string())?;
    if rows.len() as u64 == nights && red.is_empty() {
        Ok(summary)
    } else {
        Err(summary)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The nights every check runs. None may be red.
    #[tokio::test]
    async fn twenty_five_seeded_nights_have_no_red_one() {
        relay_lib::network::secure::set_idle_limit(Duration::from_secs(3));
        let dir = tempfile::tempdir().unwrap();
        let cfg = RunConfig {
            first_seed: 1,
            nights: 25,
            parts: 2,
            deadline: Duration::from_secs(60),
            out: dir.path().to_path_buf(),
            resume: false,
            cuts: false,
        };
        run_all(&cfg).await.unwrap();
        let summary = report(dir.path(), 1, 25).unwrap();
        assert!(summary.starts_with("25 of 25 nights ran"), "{summary}");
        assert!(dir.path().join("map.html").exists());
        // A missing night fails the report.
        assert!(report(dir.path(), 1, 26).is_err());
        // A second run would mix its nights with these.
        assert!(new_folder(dir.path())
            .unwrap_err()
            .contains("already holds"));
    }

    /// A hundred transfers cut at random places, each tried again with a new
    /// code into the same folder. Every one must end with identical files and
    /// nothing left over.
    #[tokio::test]
    async fn a_hundred_random_cuts_are_all_finished_by_a_second_try() {
        relay_lib::network::secure::set_idle_limit(Duration::from_secs(3));
        let dir = tempfile::tempdir().unwrap();
        let cfg = RunConfig {
            first_seed: 1,
            nights: 100,
            parts: 4,
            deadline: Duration::from_secs(60),
            out: dir.path().to_path_buf(),
            resume: true,
            cuts: true,
        };
        run_all(&cfg).await.unwrap();
        let summary = report(dir.path(), 1, 100).unwrap();
        assert!(summary.contains("tried a second time: 100"), "{summary}");
        // Where something was there, a night is red if it was sent again.
        let went_on = summary.split("where it broke: ").nth(1).unwrap();
        let went_on: u32 = went_on.lines().next().unwrap().parse().unwrap();
        assert!(went_on > 10, "{summary}");
    }

    #[test]
    fn a_red_night_or_a_torn_row_fails_the_report() {
        let dir = tempfile::tempdir().unwrap();
        let write = |text: &str| std::fs::write(dir.path().join("a.jsonl"), text).unwrap();
        let good = r#"{"seed":5,"verdict":"identical","red":false,"schedule":"seed=5"}"#;
        write(good);
        assert!(report(dir.path(), 5, 1).is_ok());
        // The same seed in another file: neither night may hide the other.
        std::fs::write(dir.path().join("b.jsonl"), good).unwrap();
        assert!(report(dir.path(), 5, 1).unwrap_err().contains("twice"));
        std::fs::remove_file(dir.path().join("b.jsonl")).unwrap();
        write(&format!("{good}\n{{\"seed\":6,\"verd"));
        assert!(report(dir.path(), 5, 2).is_err());
        let red = r#"{"seed":6,"verdict":"hang","red":true,"schedule":"seed=6"}"#;
        write(&format!("{good}\n{red}"));
        let summary = report(dir.path(), 5, 2).unwrap_err();
        assert!(
            summary.contains("hang: 1") && summary.contains("seed=6"),
            "{summary}"
        );
    }
}
