//! A node's own timeout: how long it waits, from when it entered its round, before it votes to skip it.
//!
//! The timeout is no consensus parameter: it only frees a node's vote, so it bears on liveness alone, and when a node
//! times out no one can tell. Each node sets its own from what it saw itself, by a filter it picks from [`FILTERS`].
//!
//! A filter takes a sample per height the node watched live, the time from its tip moving to the height's block
//! moving it again, and keeps the timeout at a margin over the weighted geometric mean of the last samples: an FIR on
//! their logarithms. A height that went empty is a sample censored at the timeout, taken as a multiple of it, even if
//! its leader was never heard of: a silent leader may be lazy, or may still lack its tip's body, as slow as the
//! network, and a node cannot tell which. Taking silence for laziness lets the filter see only the fast heights and
//! spiral down. Lazy minters lengthen the timeout instead, boundedly: with a share `q` of empty heights the fixed
//! point is `margin^(1/(1−q)) · censored^(q/(1−q))` over the geometric mean of the regular ones, 5.6 rather than 2.5
//! at `q = 1/3`. The rules that keep it free of poles:
//!
//! - It never feeds back its output: the window holds samples, not timeouts.
//! - Its weights are not negative and sum to one, so its gain is one. Only censored samples depend on the timeout, so
//!   the loop through the network has the gain of the share of censored heights, under one while any block arrives
//!   in time.
//! - At a collapse every sample is censored and the gain is one, with a drift of `ln(margin · censored)` per window:
//!   the timeout grows geometrically, the backoff, up to [`CEILING`].
//! - A new session brings new minters, at other distances: the node waits for the first round it enters of it
//!   `anticipation` times longer than the filter gives, as it waits for a block by its size. That alters no sample:
//!   a first round skipped is censored at the filter's own timeout.
//!
//! A node keeps two such waits by one filter. The [`Estimator`] times the header of the next block, from [`START`]: a
//! leader that sent none in time is waited for no longer, whatever blocks of other sizes took. The
//! [`SizeEstimator`] times the block once its header told its size, from a line between [`START_EMPTY`] for no size and
//! [`START`] for the largest: a height costs a time of its own and a time per byte, as a block of 4 MiB crosses home
//! uplinks hop by hop and a block of a few kB is all votes.

use std::collections::VecDeque;
use std::time::Duration;

use rand::Rng;
use rand_distr::{Distribution as _, Normal};

/// A node's wall clock as NTP keeps it: off true time by a shift of its own, and each reading off by a jitter more.
/// Its samples are differences of readings, so the shift drops out of them and the jitter stays.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Clock {
    /// How far it is off, in seconds, either way.
    pub shift_secs: f64,
    /// The standard deviation of each reading about the shift, in seconds.
    pub jitter_secs: f64,
}

impl Clock {
    /// True time.
    pub const EXACT: Self = Self {
        shift_secs: 0.0,
        jitter_secs: 0.0,
    };

    /// Its reading at true time `now`, in seconds.
    pub fn read(&self, now: Duration, rng: &mut impl Rng) -> f64 {
        let jitter = Normal::new(0.0, self.jitter_secs)
            .ok()
            .filter(|_| self.jitter_secs > 0.0)
            .map_or(0.0, |normal| normal.sample(rng));
        now.as_secs_f64() + self.shift_secs + jitter
    }
}

/// The timeout every node starts at, for the header of the next block and for a block of the largest size, and the
/// fixed one: short enough that a stalled round costs little, long enough for a height of a large block on home upload
/// links to reach 2/3 of the minters most of the time, its samples tuning it from there. A leader mints once it holds
/// its parent, so its header may come as late as a large block.
pub const START: Duration = Duration::from_secs(20);
/// Where the size estimator's prior line starts, for a block of no size: three times the 4 s least delta of the design
/// doc. It sets the prior cost of a byte, not a wait: before samples the header wait is [`START`], and no less.
pub const START_EMPTY: Duration = Duration::from_secs(12);
/// The size, in bytes, the size estimator's prior reaches [`START`] at: the largest block.
const LARGEST: f64 = 4_194_304.0;
/// The shortest timeout a filter gives.
pub const FLOOR: Duration = Duration::from_millis(500);
/// The longest timeout a filter gives: three times the 512 s most delta of the design doc.
pub const CEILING: Duration = Duration::from_secs(1536);

/// How the weights of the taps fall from the newest sample to the oldest.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shape {
    /// All alike.
    Boxcar,
    /// Falling evenly to the oldest.
    Triangle,
}

/// A filter over the logarithms of the samples.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Fir {
    /// How many samples it keeps.
    pub taps: usize,
    /// How their weights fall.
    pub shape: Shape,
    /// The timeout over the weighted geometric mean of the samples.
    pub margin: f64,
    /// A censored sample over the timeout it was censored at.
    pub censored: f64,
    /// How much longer than its timeout it waits for the first round of a session it entered.
    pub anticipation: f64,
}

/// How a node sets its timeout.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Filter {
    /// Always the same, whatever it sees: a node not yet filtering.
    Fixed(Duration),
    /// From what it sees.
    Fir(Fir),
}

/// The filters a node picks from: the fixed timeout nodes had before filtering, and filters of the stable space.
pub const FILTERS: [(&str, Filter); 7] = [
    ("fixed", Filter::Fixed(START)),
    ("box16", fir(16, Shape::Boxcar, 2.5, 2.0, 1.5)),
    ("box32", fir(32, Shape::Boxcar, 2.5, 2.0, 1.5)),
    ("box64", fir(64, Shape::Boxcar, 2.5, 2.0, 1.5)),
    ("tri32", fir(32, Shape::Triangle, 2.5, 2.0, 1.5)),
    ("lean32", fir(32, Shape::Boxcar, 2.0, 2.0, 2.0)),
    ("patient32", fir(32, Shape::Boxcar, 3.0, 2.0, 1.0)),
];

const fn fir(taps: usize, shape: Shape, margin: f64, censored: f64, anticipation: f64) -> Filter {
    Filter::Fir(Fir {
        taps,
        shape,
        margin,
        censored,
        anticipation,
    })
}

/// The filter of [`FILTERS`] named `name`.
#[must_use]
pub fn named(name: &str) -> Option<Filter> {
    FILTERS
        .iter()
        .find(|(named, _)| *named == name)
        .map(|&(_, filter)| filter)
}

impl Fir {
    /// Whether it is in the stable space: enough taps to smooth, few enough to follow, a margin and a censored multiple
    /// whose product backs off at a collapse, and an anticipation that only lengthens.
    #[must_use]
    pub fn stable(&self) -> bool {
        (8..=128).contains(&self.taps)
            && (1.5..=4.0).contains(&self.margin)
            && (1.5..=4.0).contains(&self.censored)
            && (1.0..=4.0).contains(&self.anticipation)
    }

    /// The weight of tap `k`, the newest sample 0.
    #[expect(clippy::cast_precision_loss, reason = "few taps")]
    fn weight(&self, k: usize) -> f64 {
        let taps = self.taps as f64;
        match self.shape {
            Shape::Boxcar => 1.0 / taps,
            Shape::Triangle => 2.0 * (taps - k as f64) / (taps * (taps + 1.0)),
        }
    }
}

/// A node's timeout, as its filter sets it.
#[derive(Debug, Clone)]
pub struct Estimator {
    filter: Filter,
    /// The logarithms of the samples in seconds, the newest last.
    logs: VecDeque<f64>,
    timeout: Duration,
}

impl Estimator {
    /// An estimator by `filter`, at `start` or the fixed timeout; a filter starts full of samples that give `start`.
    #[must_use]
    pub fn new(filter: Filter, start: Duration) -> Self {
        let mut estimator = Self {
            filter,
            logs: VecDeque::new(),
            timeout: start,
        };
        match filter {
            Filter::Fixed(timeout) => estimator.timeout = timeout,
            Filter::Fir(fir) => {
                let log = (start.as_secs_f64() / fir.margin).ln();
                estimator.logs = std::iter::repeat_n(log, fir.taps).collect();
            }
        }
        estimator
    }

    /// The filter it sets the timeout by.
    #[must_use]
    pub const fn filter(&self) -> Filter {
        self.filter
    }

    /// How long the node waits, from when it entered its round, before it votes to skip it.
    #[must_use]
    pub const fn timeout(&self) -> Duration {
        self.timeout
    }

    /// Takes a height whose block moved the tip `took` after the tip last moved.
    pub fn sample(&mut self, took: Duration) {
        let Filter::Fir(fir) = self.filter else {
            return;
        };
        let secs = took.as_secs_f64().clamp(0.001, CEILING.as_secs_f64());
        self.logs.push_back(secs.ln());
        while self.logs.len() > fir.taps {
            self.logs.pop_front();
        }
        self.set(fir);
    }

    /// Takes a height that went empty: a sample of the censored multiple of the timeout.
    pub fn censored(&mut self) {
        if let Filter::Fir(fir) = self.filter {
            self.sample(self.timeout.mul_f64(fir.censored));
        }
    }

    /// How long the node waits for the first round of a session it entered: the anticipation times the timeout, no
    /// more than [`CEILING`].
    #[must_use]
    pub fn anticipated(&self) -> Duration {
        match self.filter {
            Filter::Fixed(timeout) => timeout,
            Filter::Fir(fir) => self.timeout.mul_f64(fir.anticipation).min(CEILING),
        }
    }

    fn set(&mut self, fir: Fir) {
        let mean: f64 = self
            .logs
            .iter()
            .rev()
            .enumerate()
            .map(|(k, log)| fir.weight(k) * log)
            .sum();
        let secs = (fir.margin * mean.exp()).clamp(FLOOR.as_secs_f64(), CEILING.as_secs_f64());
        self.timeout = Duration::from_secs_f64(secs);
    }
}

/// How much the size estimator holds to its prior cost of a byte, as a share of the spread of a window of blocks from
/// none to the largest: enough to fix the cost when the blocks of the window are all about one size, too little to
/// matter once one block in the window is far larger than the others.
const RIDGE: f64 = 1e-4;

/// A node's timeout for a block whose header it heard, by the block's size: a margin over the time a height takes, by
/// a line through what heights took and their blocks' sizes, `t = cost + size · per_byte`, fit by least squares
/// weighted as the filter weighs its taps.
///
/// The line through the window is linear in the samples, so it keeps the rules of [`Estimator`]: it never feeds back
/// its output, and a censored sample moves the timeout at its size by the sample's leverage, at most one. Until the
/// window holds blocks of different sizes, the cost of a byte holds to its prior, the line from [`START_EMPTY`] for
/// a block of no size to [`START`] for the largest; the cost of a height comes from the samples at once.
#[derive(Debug, Clone)]
pub struct SizeEstimator {
    filter: Filter,
    /// The size in bytes and the time in seconds of each sample, the newest last.
    samples: VecDeque<(f64, f64)>,
    /// The cost of a byte it holds to while its blocks are all about one size, in seconds.
    prior: f64,
    /// The time a height takes, in seconds, before its block's bytes.
    cost: f64,
    /// The time each byte adds, in seconds.
    per_byte: f64,
}

impl SizeEstimator {
    /// An estimator by `filter`; a filter starts full of samples on its prior line, half of no size and half of the
    /// largest.
    #[must_use]
    pub fn new(filter: Filter) -> Self {
        let mut estimator = Self {
            filter,
            samples: VecDeque::new(),
            prior: 0.0,
            cost: 0.0,
            per_byte: 0.0,
        };
        if let Filter::Fir(fir) = filter {
            let empty = START_EMPTY.as_secs_f64() / fir.margin;
            let largest = START.as_secs_f64() / fir.margin;
            estimator.prior = (largest - empty) / LARGEST;
            estimator.samples = (0..fir.taps)
                .map(|k| {
                    if k % 2 == 0 {
                        (0.0, empty)
                    } else {
                        (LARGEST, largest)
                    }
                })
                .collect();
            estimator.set(fir);
        }
        estimator
    }

    /// How long the node waits, from when its tip last moved, for a block of `size` bytes whose header it heard.
    #[must_use]
    pub fn timeout(&self, size: u32) -> Duration {
        match self.filter {
            Filter::Fixed(timeout) => timeout,
            Filter::Fir(fir) => {
                let secs = fir.margin * (self.cost + f64::from(size) * self.per_byte);
                Duration::from_secs_f64(secs.clamp(FLOOR.as_secs_f64(), CEILING.as_secs_f64()))
            }
        }
    }

    /// Takes a height whose block of `size` bytes moved the tip `took` after the tip last moved.
    pub fn sample(&mut self, size: u32, took: Duration) {
        let Filter::Fir(fir) = self.filter else {
            return;
        };
        let secs = took.as_secs_f64().clamp(0.001, CEILING.as_secs_f64());
        self.samples.push_back((f64::from(size), secs));
        while self.samples.len() > fir.taps {
            self.samples.pop_front();
        }
        self.set(fir);
    }

    /// Takes a height that went empty though it heard the header of a block of `size` bytes: a sample of the
    /// censored multiple of the timeout at that size.
    pub fn censored(&mut self, size: u32) {
        if let Filter::Fir(fir) = self.filter {
            self.sample(size, self.timeout(size).mul_f64(fir.censored));
        }
    }

    /// How long the node waits for a block of `size` bytes in the first round of a session it entered: the
    /// anticipation times the timeout at that size, no more than [`CEILING`].
    #[must_use]
    pub fn anticipated(&self, size: u32) -> Duration {
        match self.filter {
            Filter::Fixed(timeout) => timeout,
            Filter::Fir(fir) => self.timeout(size).mul_f64(fir.anticipation).min(CEILING),
        }
    }

    fn set(&mut self, fir: Fir) {
        let weighted = || {
            self.samples
                .iter()
                .rev()
                .enumerate()
                .map(|(k, &sample)| (fir.weight(k), sample))
        };
        let total: f64 = weighted().map(|(weight, _)| weight).sum();
        let size: f64 = weighted().map(|(w, (size, _))| w * size).sum::<f64>() / total;
        let secs: f64 = weighted().map(|(w, (_, secs))| w * secs).sum::<f64>() / total;
        let spread: f64 = weighted().map(|(w, (s, _))| w * (s - size).powi(2)).sum();
        let along: f64 = weighted()
            .map(|(w, (s, t))| w * (s - size) * (t - secs))
            .sum();
        let ridge = RIDGE * total * LARGEST * LARGEST;
        self.per_byte = ((along + ridge * self.prior) / (spread + ridge)).max(0.0);
        self.cost = (secs - self.per_byte * size).max(0.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn secs(secs: u64) -> Duration {
        Duration::from_secs(secs)
    }

    fn named_fir(name: &str) -> Fir {
        let Some(Filter::Fir(fir)) = named(name) else {
            panic!("{name} filters");
        };
        fir
    }

    fn near(a: Duration, b: Duration) -> bool {
        (a.as_secs_f64() / b.as_secs_f64() - 1.0).abs() < 1e-9
    }

    #[test]
    fn every_listed_filter_is_stable_and_named_once() {
        for (i, (name, filter)) in FILTERS.iter().enumerate() {
            if let Filter::Fir(fir) = filter {
                assert!(fir.stable(), "{name}");
            }
            assert!(FILTERS[..i].iter().all(|(other, _)| other != name));
        }
    }

    #[test]
    fn the_stable_space_refuses_filters_that_would_not_smooth_or_back_off() {
        let base = named_fir("box32");
        for unstable in [
            Fir { taps: 2, ..base },
            Fir {
                margin: 1.0,
                ..base
            },
            Fir {
                censored: 1.0,
                ..base
            },
            Fir {
                anticipation: 0.5,
                ..base
            },
        ] {
            assert!(!unstable.stable(), "{unstable:?}");
        }
    }

    #[test]
    fn the_weights_sum_to_one() {
        for shape in [Shape::Boxcar, Shape::Triangle] {
            let fir = Fir {
                shape,
                ..named_fir("box32")
            };
            let sum: f64 = (0..fir.taps).map(|k| fir.weight(k)).sum();
            assert!((sum - 1.0).abs() < 1e-12, "{shape:?}");
        }
    }

    #[test]
    fn a_fixed_filter_keeps_its_timeout_whatever_it_sees() {
        let mut estimator = Estimator::new(Filter::Fixed(secs(7)), START);
        estimator.sample(secs(1));
        estimator.censored();
        assert_eq!(estimator.timeout(), secs(7));
        assert_eq!(estimator.anticipated(), secs(7));
    }

    #[test]
    fn a_filter_starts_at_the_start_timeout() {
        for (_, filter) in FILTERS {
            assert!(near(Estimator::new(filter, START).timeout(), START));
        }
    }

    #[test]
    fn a_filter_settles_at_its_margin_over_the_geometric_mean_of_its_samples() {
        let mut estimator = Estimator::new(named("box16").expect("listed"), START);
        for _ in 0..8 {
            estimator.sample(secs(1));
            estimator.sample(secs(4));
        }
        assert!(near(estimator.timeout(), secs(5)), "2.5 × √(1 × 4)");
    }

    #[test]
    fn a_triangle_follows_a_change_sooner_than_a_boxcar() {
        let mut boxcar = Estimator::new(named("box32").expect("listed"), START);
        let mut triangle = Estimator::new(named("tri32").expect("listed"), START);
        for _ in 0..8 {
            boxcar.sample(secs(1));
            triangle.sample(secs(1));
        }
        assert!(triangle.timeout() < boxcar.timeout());
        assert!(boxcar.timeout() < START);
    }

    #[test]
    fn heights_censored_in_a_row_back_off_to_the_ceiling() {
        let mut estimator = Estimator::new(named("box16").expect("listed"), START);
        let mut last = estimator.timeout();
        for _ in 0..400 {
            estimator.censored();
            assert!(estimator.timeout() >= last);
            last = estimator.timeout();
        }
        assert_eq!(last, CEILING);
    }

    #[test]
    fn samples_far_below_keep_the_timeout_at_the_floor() {
        let mut estimator = Estimator::new(named("box16").expect("listed"), START);
        for _ in 0..16 {
            estimator.sample(Duration::ZERO);
        }
        assert_eq!(estimator.timeout(), FLOOR);
    }

    #[test]
    fn the_anticipated_timeout_is_the_timeout_anticipation_times_longer_and_alters_no_sample() {
        let mut estimator = Estimator::new(named("box16").expect("listed"), START);
        for _ in 0..16 {
            estimator.sample(secs(2));
        }
        assert!(near(estimator.anticipated(), secs(5).mul_f64(1.5)));
        assert!(near(estimator.timeout(), secs(5)));
        estimator.censored();
        let mut unanticipated = Estimator::new(named("box16").expect("listed"), START);
        for _ in 0..16 {
            unanticipated.sample(secs(2));
        }
        unanticipated.sample(secs(10));
        assert!(
            near(estimator.timeout(), unanticipated.timeout()),
            "censored at 2 × 5 s"
        );
    }

    #[test]
    fn the_anticipated_timeout_keeps_to_the_ceiling() {
        let mut estimator = Estimator::new(named("box16").expect("listed"), START);
        for _ in 0..400 {
            estimator.censored();
        }
        assert_eq!(estimator.anticipated(), CEILING);
    }

    const MB: u32 = 1_000_000;

    fn box16() -> Filter {
        named("box16").expect("listed")
    }

    fn close(a: Duration, b: Duration, within: f64) -> bool {
        (a.as_secs_f64() / b.as_secs_f64() - 1.0).abs() < within
    }

    #[test]
    fn a_size_estimator_starts_on_the_line_from_no_size_to_the_start_at_the_largest_block() {
        for (_, filter) in FILTERS.iter().skip(1) {
            let estimator = SizeEstimator::new(*filter);
            assert!(close(estimator.timeout(0), START_EMPTY, 1e-6));
            assert!(close(estimator.timeout(4_194_304), START, 1e-6));
            assert!(close(estimator.timeout(2_097_152), secs(16), 1e-6));
        }
    }

    #[test]
    fn a_fixed_size_estimator_keeps_its_timeout_whatever_the_size() {
        let mut estimator = SizeEstimator::new(Filter::Fixed(secs(7)));
        estimator.sample(MB, secs(1));
        estimator.censored(MB);
        assert_eq!(estimator.timeout(0), secs(7));
        assert_eq!(estimator.timeout(4 * MB), secs(7));
        assert_eq!(estimator.anticipated(4 * MB), secs(7));
    }

    #[test]
    fn a_size_estimator_learns_the_cost_of_a_height_and_of_each_byte() {
        // Heights of 2 s and a second a megabyte, of blocks from none to 3 MB.
        let mut estimator = SizeEstimator::new(box16());
        for _ in 0..4 {
            for size in [0, MB, 2 * MB, 3 * MB] {
                estimator.sample(size, Duration::from_secs_f64(2.0 + f64::from(size) / 1e6));
            }
        }
        for size in [0, MB / 2, 3 * MB, 4 * MB] {
            let expected = Duration::from_secs_f64(2.5 * (2.0 + f64::from(size) / 1e6));
            assert!(close(estimator.timeout(size), expected, 0.02), "{size}");
        }
    }

    #[test]
    fn small_blocks_alone_set_the_cost_of_a_height_and_leave_the_cost_of_a_byte_near_its_prior() {
        let mut estimator = SizeEstimator::new(box16());
        for _ in 0..16 {
            estimator.sample(2000, secs(3));
        }
        assert!(close(
            estimator.timeout(2000),
            Duration::from_secs_f64(7.5),
            0.02
        ));
        // The prior adds 8 s of timeout over 4 MiB: about 2 s a megabyte.
        let big = estimator.timeout(4 * MB);
        assert!(big > secs(12) && big < secs(18), "{big:?}");
    }

    #[test]
    fn a_size_estimator_backs_off_at_the_size_it_keeps_being_censored_at() {
        let mut estimator = SizeEstimator::new(box16());
        let mut last = estimator.timeout(MB);
        for _ in 0..400 {
            estimator.censored(MB);
            assert!(estimator.timeout(MB) >= last);
            last = estimator.timeout(MB);
        }
        assert_eq!(last, CEILING);
    }

    #[test]
    fn a_size_estimator_anticipates_at_every_size_and_censors_without_anticipation() {
        let mut estimator = SizeEstimator::new(box16());
        let mut steady = SizeEstimator::new(box16());
        for size in [0, MB, 4 * MB] {
            assert!(
                close(
                    estimator.anticipated(size),
                    estimator.timeout(size).mul_f64(1.5),
                    1e-6
                ),
                "{size}"
            );
        }
        estimator.censored(MB);
        steady.sample(MB, steady.timeout(MB).mul_f64(2.0));
        for size in [0, MB, 4 * MB] {
            assert!(
                close(estimator.timeout(size), steady.timeout(size), 1e-9),
                "{size}"
            );
        }
    }

    #[test]
    fn a_size_estimator_keeps_within_the_floor_and_the_ceiling() {
        let mut estimator = SizeEstimator::new(box16());
        for _ in 0..16 {
            estimator.sample(0, Duration::ZERO);
        }
        assert_eq!(estimator.timeout(0), FLOOR);
        assert!(estimator.timeout(u32::MAX) <= CEILING);
    }
}
