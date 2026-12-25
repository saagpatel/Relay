//! A seed decides every accident of a night: which relay messages are dropped,
//! delayed or repeated, and where the network is cut. Faults are keyed to a
//! direction and a message number, never to the clock, so the same seed on the
//! same transfer shape always gives the same schedule.

/// Which way a relayed message was travelling.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Dir {
    SenderToReceiver,
    ReceiverToSender,
}

impl Dir {
    pub fn label(self) -> &'static str {
        match self {
            Dir::SenderToReceiver => "s2r",
            Dir::ReceiverToSender => "r2s",
        }
    }

    pub fn index(self) -> usize {
        match self {
            Dir::SenderToReceiver => 0,
            Dir::ReceiverToSender => 1,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// The message never arrives.
    Drop,
    /// The message arrives twice.
    Duplicate,
    /// The message (and everything behind it) arrives this many ms late.
    Delay { ms: u32 },
    /// The network is cut as this message would have been sent.
    Cut,
    /// From this message on nothing is delivered either way, but the
    /// connections stay open, and neither side sees the other one close: a
    /// silent network.
    Silence,
}

impl Kind {
    pub fn label(self) -> String {
        match self {
            Kind::Drop => "drop".into(),
            Kind::Duplicate => "dup".into(),
            Kind::Delay { ms } => format!("delay{ms}"),
            Kind::Cut => "cut".into(),
            Kind::Silence => "silence".into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fault {
    pub dir: Dir,
    /// Zero-based number of the binary message in that direction.
    pub msg: u32,
    pub kind: Kind,
}

/// How many relayed messages a clean night sends each way.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Shape {
    pub s2r: u32,
    pub r2s: u32,
}

impl Shape {
    /// One transfer of `files` files of `file_bytes` bytes each, in 256 KiB
    /// chunks: the sender sends the offer, the chunks, one complete per file
    /// and the transfer-complete; the receiver sends the accept and one
    /// verified per file.
    pub fn for_transfer(file_bytes: u64, files: u32) -> Self {
        const CHUNK: u64 = 256 * 1024;
        let chunks = file_bytes.div_ceil(CHUNK) as u32 * files;
        Shape {
            s2r: 1 + chunks + files + 1,
            r2s: 1 + files,
        }
    }

    fn total(self, dir: Dir) -> u32 {
        match dir {
            Dir::SenderToReceiver => self.s2r,
            Dir::ReceiverToSender => self.r2s,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Schedule {
    pub seed: u64,
    /// Sorted by direction then message number; one fault per (direction, message).
    pub faults: Vec<Fault>,
}

/// SplitMix64: tiny, fixed forever, and the same on every machine.
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Rng(seed)
    }

    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// Uniform in `0..n` (n > 0).
    pub fn below(&mut self, n: u32) -> u32 {
        (self.next_u64() % u64::from(n)) as u32
    }
}

impl Schedule {
    pub fn none(seed: u64) -> Self {
        Schedule {
            seed,
            faults: Vec::new(),
        }
    }

    /// Exactly one cut of the data direction. One time in ten it lands at 99
    /// percent, the last place a transfer can break and still look finished.
    pub fn one_cut(seed: u64, shape: Shape) -> Self {
        let mut rng = Rng::new(seed);
        let percent = if rng.below(10) == 0 {
            99
        } else {
            1 + rng.below(98)
        };
        let msg = message_at_percent(shape.s2r, percent);
        Schedule {
            seed,
            faults: vec![Fault {
                dir: Dir::SenderToReceiver,
                msg,
                kind: Kind::Cut,
            }],
        }
    }

    /// The network goes quiet at one message (`percent` of the data direction)
    /// and stays quiet.
    pub fn one_silence(seed: u64, shape: Shape, percent: u32) -> Self {
        Schedule {
            seed,
            faults: vec![Fault {
                dir: Dir::SenderToReceiver,
                msg: message_at_percent(shape.s2r, percent),
                kind: Kind::Silence,
            }],
        }
    }

    /// A night of mixed accidents, all decided by `seed`: 0 to 3 faults, mostly
    /// on the data direction, one in six near the end.
    pub fn from_seed(seed: u64, shape: Shape) -> Self {
        let mut rng = Rng::new(seed);
        let count = match rng.below(100) {
            0..=24 => 0,
            25..=64 => 1,
            65..=89 => 2,
            _ => 3,
        };
        let mut faults: Vec<Fault> = Vec::new();
        for _ in 0..count {
            let dir = if rng.below(100) < 85 {
                Dir::SenderToReceiver
            } else {
                Dir::ReceiverToSender
            };
            let total = shape.total(dir);
            let mut msg = if rng.below(6) == 0 {
                message_at_percent(total, 99)
            } else {
                rng.below(total.max(1))
            };
            let kind = match rng.below(100) {
                0..=34 => Kind::Delay {
                    ms: [50, 200, 1000][rng.below(3) as usize],
                },
                35..=54 => Kind::Drop,
                55..=69 => Kind::Duplicate,
                70..=89 => Kind::Cut,
                _ => Kind::Silence,
            };
            // Every message of this direction already has its fault.
            if faults.iter().filter(|f| f.dir == dir).count() as u32 >= total {
                continue;
            }
            // One fault per message: move along to the next free number.
            while faults.iter().any(|f| f.dir == dir && f.msg == msg) {
                msg = (msg + 1) % total.max(1);
            }
            faults.push(Fault { dir, msg, kind });
        }
        faults.sort_by_key(|f| (f.dir, f.msg));
        Schedule { seed, faults }
    }

    pub fn fault_at(&self, dir: Dir, msg: u32) -> Option<Kind> {
        self.faults
            .iter()
            .find(|f| f.dir == dir && f.msg == msg)
            .map(|f| f.kind)
    }

    /// One line, the same for the same schedule: `seed=7 s2r#12:cut`.
    pub fn describe(&self) -> String {
        let mut out = format!("seed={}", self.seed);
        if self.faults.is_empty() {
            out.push_str(" no-faults");
        }
        for f in &self.faults {
            out.push_str(&format!(" {}#{}:{}", f.dir.label(), f.msg, f.kind.label()));
        }
        out
    }
}

/// The message number a cut at `percent` percent of `total` messages lands on.
pub fn message_at_percent(total: u32, percent: u32) -> u32 {
    if total == 0 {
        return 0;
    }
    ((u64::from(total) * u64::from(percent)) / 100).min(u64::from(total) - 1) as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shape() -> Shape {
        Shape::for_transfer(4 * 1024 * 1024, 1)
    }

    #[test]
    fn the_same_seed_gives_the_same_schedule() {
        for seed in 0..200 {
            assert_eq!(
                Schedule::from_seed(seed, shape()),
                Schedule::from_seed(seed, shape())
            );
            assert_eq!(
                Schedule::one_cut(seed, shape()).describe(),
                Schedule::one_cut(seed, shape()).describe()
            );
        }
    }

    #[test]
    fn schedules_are_pinned_so_they_never_drift() {
        // If this changes, every recorded seed means something else.
        let first = Rng::new(0).next_u64();
        assert_eq!(first, 0xE220_A839_7B1D_CDAF);
        assert_eq!(
            Schedule::one_cut(1, shape()).describe(),
            "seed=1 s2r#14:cut"
        );
        for pinned in [
            "seed=6 s2r#0:delay1000 s2r#11:delay200 s2r#18:delay50",
            "seed=72 s2r#10:silence",
            "seed=113 s2r#5:dup r2s#0:drop",
        ] {
            let seed = pinned[5..].split(' ').next().unwrap().parse().unwrap();
            assert_eq!(Schedule::from_seed(seed, shape()).describe(), pinned);
        }
    }

    #[test]
    fn different_seeds_differ() {
        let distinct: std::collections::HashSet<String> = (0..200)
            .map(|s| {
                Schedule::from_seed(s, shape())
                    .describe()
                    .replacen(&format!("seed={s}"), "", 1)
            })
            .collect();
        assert!(
            distinct.len() > 50,
            "only {} distinct schedules",
            distinct.len()
        );
    }

    /// Seed 4376 plans three faults for the two messages of the receiver.
    #[test]
    fn a_direction_with_few_messages_never_runs_out_of_places() {
        let small = Shape::for_transfer(2048 * 1024, 1);
        assert_eq!(Schedule::from_seed(4376, small).faults.len(), 2);
        for seed in 0..20_000 {
            Schedule::from_seed(seed, small);
        }
    }

    #[test]
    fn faults_stay_inside_the_transfer_and_are_unique() {
        for seed in 0..2000 {
            let s = Schedule::from_seed(seed, shape());
            for f in &s.faults {
                let total = match f.dir {
                    Dir::SenderToReceiver => shape().s2r,
                    Dir::ReceiverToSender => shape().r2s,
                };
                assert!(f.msg < total, "{}", s.describe());
            }
            let mut keys: Vec<_> = s.faults.iter().map(|f| (f.dir, f.msg)).collect();
            keys.dedup();
            assert_eq!(keys.len(), s.faults.len(), "{}", s.describe());
        }
    }

    #[test]
    fn one_cut_reaches_99_percent_and_the_early_part() {
        let cuts: Vec<u32> = (0..500)
            .map(|s| Schedule::one_cut(s, shape()).faults[0].msg)
            .collect();
        let last = message_at_percent(shape().s2r, 99);
        assert!(cuts.contains(&last), "never cut at 99 percent");
        assert!(cuts.iter().any(|&m| m < shape().s2r / 4));
        assert!(Schedule::one_cut(3, shape())
            .faults
            .iter()
            .all(|f| f.kind == Kind::Cut));
    }

    #[test]
    fn percent_maps_to_a_real_message() {
        assert_eq!(message_at_percent(100, 99), 99);
        assert_eq!(message_at_percent(100, 50), 50);
        assert_eq!(message_at_percent(3, 99), 2);
        assert_eq!(message_at_percent(0, 50), 0);
    }

    #[test]
    fn shape_counts_the_messages_a_clean_night_sends() {
        // offer + 16 chunks + complete + transfer-complete; accept + verified.
        assert_eq!(
            Shape::for_transfer(4 * 1024 * 1024, 1),
            Shape { s2r: 19, r2s: 2 }
        );
        assert_eq!(Shape::for_transfer(0, 1), Shape { s2r: 3, r2s: 2 });
        // Each file has its own last, short chunk.
        assert_eq!(
            Shape::for_transfer(300 * 1024, 3),
            Shape { s2r: 11, r2s: 4 }
        );
    }
}
