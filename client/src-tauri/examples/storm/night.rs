//! One night: a relayed transfer of a few files through the middleman, ended by
//! identical files, a clear error, or the deadline.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use relay_lib::commands::receive::run_receive_with_route;
use relay_lib::commands::send::run_send_with_route;
use relay_lib::network::lock::KxPolicy;
use relay_lib::network::quic::QuicEndpoint;
use relay_lib::network::signaling::SignalingClient;
use relay_lib::network::transport::Route;
use relay_lib::transfer::code::TransferCode;
use relay_lib::transfer::progress::ProgressEvent;
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

use crate::middleman::{Applied, Middleman};
use crate::schedule::{Kind, Rng, Schedule};

/// Marks an error text that came from a crashed task, not from the transfer.
pub const CRASH: &str = "crashed:";

/// Where the receiver keeps a transfer that broke.
const KEPT: &str = ".relay-unfinished";

/// How a night ended. The first two are fine; "delivered, sender unsure" is its
/// own color; everything else is red. A night that never started, or whose
/// task crashed, is red: it proves nothing, so it must never pass as good.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// Both sides finished and every file is identical.
    Identical,
    /// The network failed, both sides said so, and nothing wrong was left behind.
    ClearError,
    /// The receiver has every file, but the sender never heard so.
    DeliveredSenderUnsure,
    /// A side was still waiting at the deadline.
    Hang,
    /// A file exists with the wrong contents.
    Corrupt,
    /// A half-written file was left behind.
    HalfFile,
    /// A side said "done" but the receiver does not have every file.
    FalseSent,
    /// A side reported a failure that nothing explains: the network did nothing
    /// worse than a delay, or every file is there after all.
    FalseError,
    /// With keeping on: a second try on a good network, into the same folder,
    /// did not end with every file identical, or left something of the first.
    NotResumed,
    /// The night could not be set up (no middleman, no server, no nameplate).
    NeverRan,
    /// A task panicked, or the folder could not be read afterwards.
    Crashed,
}

impl Verdict {
    pub const ALL: [Verdict; 11] = [
        Verdict::Identical,
        Verdict::ClearError,
        Verdict::DeliveredSenderUnsure,
        Verdict::Hang,
        Verdict::Corrupt,
        Verdict::HalfFile,
        Verdict::FalseSent,
        Verdict::FalseError,
        Verdict::NotResumed,
        Verdict::NeverRan,
        Verdict::Crashed,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Verdict::Identical => "identical",
            Verdict::ClearError => "clear-error",
            Verdict::DeliveredSenderUnsure => "delivered-sender-unsure",
            Verdict::Hang => "hang",
            Verdict::Corrupt => "corrupt",
            Verdict::HalfFile => "half-file",
            Verdict::FalseSent => "false-sent",
            Verdict::FalseError => "false-error",
            Verdict::NotResumed => "not-resumed",
            Verdict::NeverRan => "never-ran",
            Verdict::Crashed => "crashed",
        }
    }

    pub fn is_red(self) -> bool {
        !matches!(
            self,
            Verdict::Identical | Verdict::ClearError | Verdict::DeliveredSenderUnsure
        )
    }
}

pub struct NightConfig {
    pub seed: u64,
    pub files: u32,
    /// Size of each file.
    pub file_bytes: usize,
    pub deadline: Duration,
    pub schedule: Schedule,
    /// `ws://host:port` of the real signaling server.
    pub server_url: String,
    /// Keep what arrived when the connection breaks, and try again afterwards.
    pub resume: bool,
}

/// What a night saw, for the report.
#[derive(Clone, Debug)]
pub struct Night {
    pub seed: u64,
    pub files: u32,
    pub file_bytes: usize,
    pub schedule: String,
    pub applied: Vec<Applied>,
    /// Relay frames the middleman saw each way (sender to receiver first).
    pub seen: [u32; 2],
    pub verdict: Verdict,
    pub sender: String,
    pub receiver: String,
    /// How the second try ended, if there was one.
    pub second: String,
    /// For the second try, in percent of all bytes: what the first one had left
    /// that can be gone on with, and what was sent again.
    pub had_and_sent: Option<(u64, u64)>,
    pub elapsed_ms: u64,
}

impl Night {
    pub fn applied_labels(&self) -> Vec<String> {
        self.applied
            .iter()
            .map(|a| format!("{}#{}:{}", a.dir.label(), a.msg, a.kind.label()))
            .collect()
    }

    pub fn report(&self) -> String {
        format!(
            "{}\nfiles    {} of {} KiB\napplied  {}\nframes   {:?}\nverdict  {}{}\nsender   {}\nreceiver {}\nsecond   {}\ntook {} ms\n",
            self.schedule,
            self.files,
            self.file_bytes / 1024,
            self.applied_labels().join(", "),
            self.seen,
            self.verdict.label(),
            if self.verdict.is_red() { " (red)" } else { "" },
            self.sender,
            self.receiver,
            self.second,
            self.elapsed_ms
        )
    }
}

/// Deterministic contents of file `index` of the night with this seed.
pub fn file_contents(seed: u64, index: u32, len: usize) -> Vec<u8> {
    let mut rng = Rng::new(seed ^ 0xF11E_F11E_F11E_F11E ^ (u64::from(index) << 40));
    let mut out = Vec::with_capacity(len + 8);
    while out.len() < len {
        out.extend_from_slice(&rng.next_u64().to_le_bytes());
    }
    out.truncate(len);
    out
}

/// What one side reported: nothing yet, ok, or an error message.
pub type Side = Option<Result<(), String>>;

fn describe(side: &Side) -> String {
    match side {
        None => "still running at the deadline".into(),
        Some(Ok(())) => "ok".into(),
        Some(Err(e)) => format!("error: {e}"),
    }
}

/// What one relayed transfer did. A side that is `None` was still running at
/// the deadline and was stopped.
pub struct Transfer {
    pub sender: Side,
    pub receiver: Side,
    pub mid: Middleman,
}

/// Send `files` through the middleman on the relay route and wait for both
/// sides, or for `limit`. A slow link carries only so many bytes per second. With
/// `keep` the receiver keeps what arrived if the connection breaks.
pub async fn relayed_transfer(
    server_url: &str,
    schedule: Schedule,
    bytes_per_sec: Option<u32>,
    files: Vec<PathBuf>,
    recv_dir: PathBuf,
    limit: Duration,
    keep: bool,
) -> Result<Transfer, String> {
    let mid = Middleman::start(server_url.to_string(), schedule, bytes_per_sec)
        .await
        .map_err(|e| format!("middleman: {e}"))?;

    // Set up the sender as start_send does, through the middleman.
    let setup = async {
        let quic = QuicEndpoint::with_policy(0, KxPolicy::Preferred).await?;
        let nowhere = SocketAddr::from(([127, 0, 0, 1], 1));
        let mut signaling = SignalingClient::allocate(&mid.url()).await?;
        signaling.register("sender", Some(nowhere)).await?;
        let nameplate = signaling.wait_for_allocation().await?;
        Ok::<_, relay_lib::error::AppError>((quic, signaling, nameplate))
    };
    let (quic, signaling, nameplate) = setup.await.map_err(|e| format!("sender setup: {e}"))?;
    let code = TransferCode::generate(nameplate).to_code_string();

    let (send_tx, _send_rx) = mpsc::unbounded_channel::<ProgressEvent>();
    let (recv_tx, _recv_rx) = mpsc::unbounded_channel::<ProgressEvent>();
    let (accept_tx, accept_rx) = oneshot::channel::<bool>();
    let _ = accept_tx.send(true);

    let send_code = code.clone();
    let mut sender = tokio::spawn(async move {
        run_send_with_route(
            files,
            quic,
            &send_code,
            signaling,
            ("night-send".into(), send_tx),
            CancellationToken::new(),
            Route::RelayOnly,
            keep,
        )
        .await
        .map_err(|e| e.to_string())
    });
    let url = mid.url();
    let mut receiver = tokio::spawn(async move {
        run_receive_with_route(
            "night-recv".into(),
            recv_dir,
            &code,
            &url,
            recv_tx,
            accept_rx,
            CancellationToken::new(),
            KxPolicy::Preferred,
            Route::RelayOnly,
            keep,
        )
        .await
        .map_err(|e| e.to_string())
    });

    let deadline = tokio::time::Instant::now() + limit;
    let (mut sent, mut received): (Side, Side) = (None, None);
    while sent.is_none() || received.is_none() {
        tokio::select! {
            r = &mut sender, if sent.is_none() => {
                sent = Some(r.unwrap_or_else(|e| Err(format!("{CRASH} sender task: {e}"))));
            }
            r = &mut receiver, if received.is_none() => {
                received = Some(r.unwrap_or_else(|e| Err(format!("{CRASH} receiver task: {e}"))));
            }
            _ = tokio::time::sleep_until(deadline) => break,
        }
    }
    // Stop a side that hangs, and let it drop its files before anyone looks.
    if sent.is_none() {
        sender.abort();
        let _ = sender.await;
    }
    if received.is_none() {
        receiver.abort();
        let _ = receiver.await;
    }
    Ok(Transfer {
        sender: sent,
        receiver: received,
        mid,
    })
}

pub async fn run_night(cfg: NightConfig) -> Night {
    let started = Instant::now();
    let work = tempfile::tempdir().expect("temp dir");
    let send_dir = work.path().join("send");
    let recv_dir = work.path().join("recv");
    std::fs::create_dir_all(&send_dir).unwrap();
    std::fs::create_dir_all(&recv_dir).unwrap();
    let mut originals = Vec::new();
    let mut paths = Vec::new();
    for i in 0..cfg.files {
        let name = format!("night-{i:04}.bin");
        let contents = file_contents(cfg.seed, i, cfg.file_bytes);
        let path = send_dir.join(&name);
        std::fs::write(&path, &contents).unwrap();
        paths.push(path);
        originals.push((name, contents));
    }

    let mut night = Night {
        seed: cfg.seed,
        files: cfg.files,
        file_bytes: cfg.file_bytes,
        schedule: cfg.schedule.describe(),
        applied: Vec::new(),
        seen: [0, 0],
        verdict: Verdict::NeverRan,
        sender: String::new(),
        receiver: String::new(),
        second: String::new(),
        had_and_sent: None,
        elapsed_ms: 0,
    };
    let play = |schedule: Schedule| {
        relayed_transfer(
            &cfg.server_url,
            schedule,
            None,
            paths.clone(),
            recv_dir.clone(),
            cfg.deadline,
            cfg.resume,
        )
    };
    let verdict_of = |t: &Transfer, kept: bool| {
        let applied = t.mid.applied();
        classify(
            &t.sender,
            &t.receiver,
            &applied,
            &recv_dir,
            &originals,
            kept,
        )
    };
    match play(cfg.schedule.clone()).await {
        Ok(t) => {
            night.applied = t.mid.applied();
            night.verdict = verdict_of(&t, cfg.resume);
            night.seen = t.mid.seen();
            night.sender = describe(&t.sender);
            night.receiver = describe(&t.receiver);
            // Whatever the first try left, the second one must finish, on a
            // network that does nothing, and leave only the files.
            let kept = recv_dir.join(KEPT).exists();
            let again = kept || night.verdict != Verdict::Identical;
            if cfg.resume && again && !night.verdict.is_red() {
                let had = usable(&recv_dir, &originals);
                let good = match play(Schedule::none(cfg.seed)).await {
                    Ok(t) => {
                        let (s, r) = (describe(&t.sender), describe(&t.receiver));
                        night.second = format!("kept {kept}, sender {s}, receiver {r}");
                        let all = u64::from(cfg.files) * cfg.file_bytes as u64;
                        let sent = t.mid.sent();
                        night.had_and_sent = Some((had * 100 / all, sent * 100 / all));
                        // Sending everything again would end well, too. The
                        // messages around the contents take some bytes.
                        let around = 2048 * (u64::from(cfg.files) + 4);
                        let went_on = sent <= all - had + around;
                        went_on && verdict_of(&t, false) == Verdict::Identical
                    }
                    Err(why) => {
                        night.second = why;
                        false
                    }
                };
                if !good {
                    night.verdict = Verdict::NotResumed;
                }
            }
        }
        Err(why) => {
            night.sender = why.clone();
            night.receiver = why;
        }
    }
    night.elapsed_ms = started.elapsed().as_millis() as u64;
    night
}

/// How many bytes in this folder a second try can go on with: finished files
/// and whole chunks of kept parts.
fn usable(recv_dir: &Path, originals: &[(String, Vec<u8>)]) -> u64 {
    const CHUNK: u64 = 256 * 1024;
    let length = |path: PathBuf| std::fs::metadata(path).map_or(0, |m| m.len());
    let folder = std::fs::read_dir(recv_dir.join(KEPT))
        .ok()
        .and_then(|mut folders| folders.next()?.ok());
    let part = |index: usize, whole: u64| {
        let there = folder
            .as_ref()
            .map(|f| f.path().join(format!("{index}.part")));
        let there = there.map_or(0, length);
        if there == whole {
            there
        } else {
            there / CHUNK * CHUNK
        }
    };
    (0..)
        .zip(originals)
        .map(|(index, (name, contents))| {
            length(recv_dir.join(name)).max(part(index, contents.len() as u64))
        })
        .sum()
}

/// Decide how a night ended from what each side said, what the network did to
/// it, and what is on disk. `kept` allows the folder with a kept transfer.
pub fn classify(
    sender: &Side,
    receiver: &Side,
    applied: &[Applied],
    recv_dir: &Path,
    originals: &[(String, Vec<u8>)],
    kept: bool,
) -> Verdict {
    let crashed = |side: &Side| matches!(side, Some(Err(e)) if e.starts_with(CRASH));
    if crashed(sender) || crashed(receiver) {
        return Verdict::Crashed;
    }
    // A folder that cannot be read cannot be judged: that is red, not "nothing
    // left over".
    let Ok(listing) = std::fs::read_dir(recv_dir) else {
        return Verdict::Crashed;
    };
    let mut leftover = false;
    let mut identical = 0;
    for entry in listing {
        let Ok(entry) = entry else {
            return Verdict::Crashed;
        };
        let name = entry.file_name().to_string_lossy().into_owned();
        if kept && name == KEPT {
            continue;
        }
        match originals.iter().find(|(n, _)| *n == name) {
            None => leftover = true,
            Some((_, contents)) => match std::fs::read(entry.path()) {
                Ok(got) if got == *contents => identical += 1,
                Ok(_) => return Verdict::Corrupt,
                Err(_) => return Verdict::Crashed,
            },
        }
    }
    if leftover {
        return Verdict::HalfFile;
    }
    let everything = identical == originals.len();
    // Only these can end a transfer. A delay may not.
    let harmed = applied
        .iter()
        .any(|a| !matches!(a.kind, Kind::Delay { .. }));
    match (sender, receiver) {
        (None, _) | (_, None) => Verdict::Hang,
        (Some(Ok(())), Some(Ok(()))) if everything => Verdict::Identical,
        (Some(Err(_)), Some(Ok(()))) if everything && harmed => Verdict::DeliveredSenderUnsure,
        (Some(Err(_)), Some(Ok(()))) if everything => Verdict::FalseError,
        // Also when every file is there but the receiver reports a failure: one
        // of the two people is told something wrong.
        (Some(Ok(())), _) | (_, Some(Ok(()))) => Verdict::FalseSent,
        (Some(Err(_)), Some(Err(_))) if harmed && !everything => Verdict::ClearError,
        (Some(Err(_)), Some(Err(_))) => Verdict::FalseError,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schedule::{Dir, Fault, Shape};
    use crate::server::Server;

    const SIZE: usize = 300 * 1024;
    const FILES: u32 = 4;

    fn shape() -> Shape {
        Shape::for_transfer(SIZE as u64, FILES)
    }

    async fn night(server: &Server, schedule: Schedule) -> Night {
        relay_lib::network::secure::set_idle_limit(Duration::from_secs(3));
        run_night(NightConfig {
            seed: schedule.seed,
            files: FILES,
            file_bytes: SIZE,
            deadline: Duration::from_secs(40),
            schedule,
            server_url: server.url.clone(),
            resume: false,
        })
        .await
    }

    #[test]
    fn classify_names_each_outcome() {
        let ok: Side = Some(Ok(()));
        let err: Side = Some(Err("a named error".into()));
        let crashed: Side = Some(Err(format!("{CRASH} sender task: panicked")));
        let dir = tempfile::tempdir().unwrap();
        let originals: Vec<(String, Vec<u8>)> = (0..2)
            .map(|i| (format!("{i}.bin"), file_contents(1, i, 1000)))
            .collect();
        let fault = |kind| {
            let dir = Dir::SenderToReceiver;
            vec![Applied { dir, msg: 3, kind }]
        };
        let after = |applied: &[Applied], s: &Side, r: &Side| {
            classify(s, r, applied, dir.path(), &originals, false)
        };
        let judge = |s: &Side, r: &Side| after(&fault(Kind::Cut), s, r);
        let put = |name: &str, bytes: &[u8]| std::fs::write(dir.path().join(name), bytes).unwrap();

        assert_eq!(judge(&err, &err), Verdict::ClearError);
        // A failure that no fault explains is not a clear error.
        assert_eq!(after(&[], &err, &err), Verdict::FalseError);
        let delay = fault(Kind::Delay { ms: 1000 });
        assert_eq!(after(&delay, &err, &err), Verdict::FalseError);
        assert_eq!(judge(&None, &err), Verdict::Hang);
        assert_eq!(judge(&err, &None), Verdict::Hang);
        // One of two files arrived: nobody may call that done.
        put("0.bin", &originals[0].1);
        assert_eq!(judge(&err, &err), Verdict::ClearError);
        assert_eq!(judge(&ok, &err), Verdict::FalseSent);
        assert_eq!(judge(&err, &ok), Verdict::FalseSent);
        assert_eq!(judge(&ok, &ok), Verdict::FalseSent);
        // Both arrived.
        put("1.bin", &originals[1].1);
        assert_eq!(judge(&ok, &ok), Verdict::Identical);
        assert_eq!(judge(&err, &ok), Verdict::DeliveredSenderUnsure);
        assert_eq!(judge(&ok, &err), Verdict::FalseSent);
        assert_eq!(judge(&err, &err), Verdict::FalseError);
        assert_eq!(after(&[], &ok, &ok), Verdict::Identical);
        assert_eq!(after(&[], &err, &ok), Verdict::FalseError);
        assert_eq!(judge(&crashed, &ok), Verdict::Crashed);
        // The folder with a kept transfer is left over, unless keeping is on.
        let kept = dir.path().join(KEPT);
        std::fs::create_dir(&kept).unwrap();
        let keeping = |on| classify(&ok, &ok, &[], dir.path(), &originals, on);
        assert_eq!(keeping(false), Verdict::HalfFile);
        assert_eq!(keeping(true), Verdict::Identical);
        std::fs::remove_dir(&kept).unwrap();
        // A half file, then wrong contents under a real name.
        put(".1.bin.x.part", b"half");
        assert_eq!(judge(&err, &err), Verdict::HalfFile);
        assert_eq!(judge(&ok, &ok), Verdict::HalfFile);
        put("1.bin", b"wrong");
        assert_eq!(judge(&ok, &ok), Verdict::Corrupt);
        // A folder that cannot be read cannot be judged.
        let gone = dir.path().join("missing");
        let unread = classify(&ok, &ok, &[], &gone, &originals, false);
        assert_eq!(unread, Verdict::Crashed);
        assert!(Verdict::FalseError.is_red() && !Verdict::ClearError.is_red());
    }

    #[test]
    fn file_contents_depend_only_on_the_seed_and_the_file() {
        assert_eq!(file_contents(9, 0, 5000), file_contents(9, 0, 5000));
        assert_ne!(file_contents(9, 0, 5000), file_contents(10, 0, 5000));
        assert_ne!(file_contents(9, 0, 5000), file_contents(9, 1, 5000));
    }

    /// A clean night delivers every file untouched, in exactly the messages the
    /// schedule counts on.
    #[tokio::test]
    async fn a_night_without_faults_is_identical() {
        let server = Server::start().unwrap();
        let night = night(&server, Schedule::none(1)).await;
        assert_eq!(night.verdict, Verdict::Identical, "{night:?}");
        assert!(night.applied.is_empty());
        assert_eq!(night.seen, [shape().s2r, shape().r2s], "{night:?}");
    }

    /// The middleman applies exactly the fault the schedule names, twice over.
    #[tokio::test]
    async fn the_same_seed_cuts_at_the_same_message_twice() {
        let server = Server::start().unwrap();
        for _ in 0..2 {
            let schedule = Schedule::one_cut(7, shape());
            let night = night(&server, schedule.clone()).await;
            assert_eq!(night.verdict, Verdict::ClearError, "{night:?}");
            assert_eq!(night.applied.len(), 1, "{night:?}");
            assert_eq!(night.applied[0].dir, Dir::SenderToReceiver);
            assert_eq!(night.applied[0].kind, Kind::Cut);
            assert_eq!(night.applied[0].msg, schedule.faults[0].msg);
        }
    }

    /// A network that goes quiet, but keeps its connections open, ends in a
    /// named error on both sides and leaves no half file.
    #[tokio::test]
    async fn a_silent_network_ends_in_a_named_error_on_both_sides() {
        let server = Server::start().unwrap();
        let night = night(&server, Schedule::one_silence(11, shape(), 50)).await;
        assert_eq!(night.verdict, Verdict::ClearError, "{night:?}");
        assert!(night.elapsed_ms < 40_000, "took {} ms", night.elapsed_ms);
        for said in [&night.sender, &night.receiver] {
            assert!(
                said.contains("went silent") || said.contains("connection was lost"),
                "{night:?}"
            );
        }
    }

    /// The network fails at the sender's very last message, in every way. Every
    /// file is verified and saved by then, and both sides must say so.
    #[tokio::test]
    async fn a_network_that_fails_at_the_goodbye_changes_nothing() {
        let server = Server::start().unwrap();
        for kind in [Kind::Drop, Kind::Duplicate, Kind::Cut, Kind::Silence] {
            let last = Fault {
                dir: Dir::SenderToReceiver,
                msg: shape().s2r - 1,
                kind,
            };
            let schedule = Schedule {
                seed: 12,
                faults: vec![last],
            };
            let night = night(&server, schedule).await;
            assert_eq!(night.applied.len(), 1, "{night:?}");
            assert_eq!(night.verdict, Verdict::Identical, "{night:?}");
        }
    }

    /// The sender hands over its last byte long before a slow link has carried
    /// it. That is not silence, and the transfer must arrive.
    #[tokio::test]
    async fn a_slow_link_is_not_taken_for_a_silent_one() {
        relay_lib::network::secure::set_idle_limit(Duration::from_secs(3));
        let server = Server::start().unwrap();
        let work = tempfile::tempdir().unwrap();
        let out = tempfile::tempdir().unwrap();
        let file = work.path().join("slow.bin");
        std::fs::write(&file, file_contents(1, 0, 2048 * 1024)).unwrap();
        let slow = Some(128 * 1024);
        let started = Instant::now();
        let (files, into) = (vec![file.clone()], out.path().to_path_buf());
        let limit = Duration::from_secs(90);
        let done = relayed_transfer(
            &server.url,
            Schedule::none(1),
            slow,
            files,
            into,
            limit,
            false,
        )
        .await
        .unwrap();
        assert_eq!((done.sender, done.receiver), (Some(Ok(())), Some(Ok(()))));
        assert!(started.elapsed() > Duration::from_secs(12));
        let arrived = std::fs::read(out.path().join("slow.bin")).unwrap();
        assert_eq!(arrived, std::fs::read(&file).unwrap());
    }

    /// The server gives up on a receiver that takes nothing for ten seconds.
    /// Flushing the big file takes 16 here, and 32 MiB wait behind it. Without
    /// the middleman, which would take all of that.
    #[tokio::test]
    async fn a_slow_flush_does_not_end_a_transfer_through_the_relay() {
        relay_lib::protocol::reassembler::set_slow_flush(Duration::from_secs(16));
        let server = Server::start().unwrap();
        let work = tempfile::tempdir().unwrap();
        let out = tempfile::tempdir().unwrap();
        let sizes = [64 << 20, 8 << 20, 8 << 20, 8 << 20, 8 << 20];
        let path = |i: usize| work.path().join(format!("{i}.bin"));
        for (i, size) in sizes.into_iter().enumerate() {
            std::fs::write(path(i), vec![i as u8 + 1; size]).unwrap();
        }
        let (policy, route) = (KxPolicy::Preferred, Route::RelayOnly);
        let quic = QuicEndpoint::with_policy(0, policy).await.unwrap();
        let mut signaling = SignalingClient::allocate(&server.url).await.unwrap();
        let nowhere = SocketAddr::from(([127, 0, 0, 1], 1));
        signaling.register("sender", Some(nowhere)).await.unwrap();
        let nameplate = signaling.wait_for_allocation().await.unwrap();
        let code = TransferCode::generate(nameplate).to_code_string();
        let (events, _shown) = mpsc::unbounded_channel::<ProgressEvent>();
        let (accept, accepted) = oneshot::channel::<bool>();
        accept.send(true).unwrap();
        let (files, screen) = ((0..5).map(path).collect(), ("s".into(), events.clone()));
        let (cancel, into) = (CancellationToken::new(), out.path().to_path_buf());
        let send = run_send_with_route(
            files,
            quic,
            &code,
            signaling,
            screen,
            cancel.clone(),
            route,
            false,
        );
        let (id, url) = ("r".into(), &server.url);
        let receive = run_receive_with_route(
            id, into, &code, url, events, accepted, cancel, policy, route, false,
        );
        let started = Instant::now();
        let both = async { tokio::join!(send, receive) };
        let limit = Duration::from_secs(180);
        let (sent, received) = tokio::time::timeout(limit, both).await.unwrap();
        sent.unwrap();
        received.unwrap();
        assert!(started.elapsed() > Duration::from_secs(16));
        for (i, size) in sizes.into_iter().enumerate() {
            let arrived = std::fs::read(out.path().join(format!("{i}.bin"))).unwrap();
            assert!(arrived == vec![i as u8 + 1; size], "{i}");
        }
    }
}
