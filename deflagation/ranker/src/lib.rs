//! Ranks the peers of a [`deflagation`] node by what the operator believes, sans-io like the node.
//!
//! The node asks its ranker whom to dial on at or above its target (AD-4) and how much each peer is worth, which
//! decides whom it drops once it is burdened (NW-8). This ranker:
//!
//! - calls the peers the operator gave [`Weight::Known`];
//! - weighs every other peer as what it is expected to be worth, times the value the caller puts on it;
//! - infers that worth from the operator's [`Strategy`], a set of independent [`Trait`]s;
//! - dials on into the open nodes of its region and the table, the contacts it is given, choosing among them all in
//!   proportion to weight, so the longer a validator goes unheard the more of the dials go to it;
//! - keeps what the node saw of its peers for the caller to take.
//!
//! A trait sorts nodes into classes, such as connected or fringe, honest or bad: each class has the chance that a
//! node never seen is of it, what a node of it is worth, and for each kind of [`Observation`] how likely a node of
//! it is to give it. A likelihood is a chance, or follows the node's links: a node connected like the others brings
//! a message first about one time in as many peers as the node has. At each observation the chances of each class
//! are updated by Bayes; between observations they move back towards those of a node never seen, at the trait's
//! [`Trait::change`] per hour, as a node may turn into any class at any time. So the more a node may change, the
//! less its past says of it now.
//!
//! What a peer is worth is the product, over the traits, of the worth of each class weighed by its chance: a peer
//! never first and never at fault levels off at what a fringe peer is worth, not at nothing.
//!
//! A class may be worth something else to a validator of the current epoch or the next: what is believed of a node
//! stays as it was when it starts or stops being one, and only what that is worth changes.
//! A validator also weighs its share of the minting power, and more the longer nothing it signed was heard: a link
//! to it is worth the most when the node has heard the least of it. That is no judgement of it, as silence is not
//! something the node saw it do.
//!
//! Told its node's burden and limit (NW-8), it keeps the room above the burden for the better: a node not among its
//! peers weighs no more than the lowest of them unless it outranks one of them at the bottom of the burden, and
//! further in a share of them as large as the share of the burden filled below the node's last link.
//!
//! Every observation is first-hand: what the peer itself did over the node's link to it. The ranker takes nothing
//! other nodes tell of a node, and nothing the node did not hear of it; the chain alone is a shared view.
//!
//! The caller tells it the time, the contacts of the table, the validators of the current epoch and the next, its
//! node's burden and limit, what it observed and the value of each peer; how it learns them, from the chain or a
//! tester's world, is its own.

#![no_std]

extern crate alloc;

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::fmt;
use core::time::Duration;

use deflagation::{Contact, LinkKey, Seen, Weight};

/// How likely a node of a class is to give an observation.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Likelihood {
    /// This chance, in (0, 1].
    Chance(f64),
    /// One in as many peers as the node has: how often a peer connected like the others brings a message first.
    Share,
    /// All but one in as many peers as the node has: how often such a peer does not.
    Rest,
}

impl Likelihood {
    /// The chance of the observation, the node having `among` peers.
    #[must_use]
    pub fn chance(self, among: usize) -> f64 {
        #[expect(clippy::cast_precision_loss, reason = "a count of peers is small")]
        let share = 1.0 / among.max(1) as f64;
        match self {
            Self::Chance(chance) => chance,
            Self::Share => share,
            Self::Rest => 1.0 - share,
        }
    }
}

#[cfg(feature = "serde")]
impl<'de> serde::Deserialize<'de> for Likelihood {
    /// A number for a chance, `"share"` or `"rest"`.
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Visitor;
        impl serde::de::Visitor<'_> for Visitor {
            type Value = Likelihood;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a chance, \"share\" or \"rest\"")
            }
            fn visit_f64<E: serde::de::Error>(self, chance: f64) -> Result<Likelihood, E> {
                Ok(Likelihood::Chance(chance))
            }
            #[expect(
                clippy::cast_precision_loss,
                reason = "a chance written as a whole number"
            )]
            fn visit_i64<E: serde::de::Error>(self, chance: i64) -> Result<Likelihood, E> {
                Ok(Likelihood::Chance(chance as f64))
            }
            #[expect(
                clippy::cast_precision_loss,
                reason = "a chance written as a whole number"
            )]
            fn visit_u64<E: serde::de::Error>(self, chance: u64) -> Result<Likelihood, E> {
                Ok(Likelihood::Chance(chance as f64))
            }
            fn visit_str<E: serde::de::Error>(self, name: &str) -> Result<Likelihood, E> {
                match name {
                    "share" => Ok(Likelihood::Share),
                    "rest" => Ok(Likelihood::Rest),
                    _ => Err(E::unknown_variant(name, &["share", "rest"])),
                }
            }
        }
        deserializer.deserialize_any(Visitor)
    }
}

/// What an operator believes of nodes, and how its node dials on.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(default, deny_unknown_fields))]
pub struct Strategy {
    /// A validator weighs one more time for each this many seconds since anything it signed was heard, or since it
    /// became one if later;
    pub quiet_secs: f64,
    /// up to this many times.
    pub quiet_cap: f64,
    /// The traits a node is judged by.
    pub traits: Vec<Trait>,
}

/// A way of sorting nodes into classes.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(deny_unknown_fields))]
pub struct Trait {
    /// Its name.
    pub name: String,
    /// How often, per hour, a node is drawn again into a class by the chances of a node never seen; 0 if a node
    /// never changes.
    #[cfg_attr(feature = "serde", serde(default))]
    pub change: f64,
    /// Its classes.
    pub classes: Vec<Class>,
}

/// A class of a trait.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(deny_unknown_fields))]
pub struct Class {
    /// Its name.
    pub name: String,
    /// The chance that a node never observed is of it.
    pub prior: f64,
    /// What a node of it is worth.
    pub worth: f64,
    /// What a node of it is worth while it is a validator, of the current epoch or the next; [`Class::worth`] if
    /// left out.
    #[cfg_attr(feature = "serde", serde(default))]
    pub validator_worth: Option<f64>,
    /// How likely a node of it is to give each kind of observation; a kind is given for every class of a trait or
    /// for none, and one left out infers nothing.
    #[cfg_attr(feature = "serde", serde(default))]
    pub evidence: Evidence,
}

impl Class {
    /// What a node of it is worth, as a validator or not.
    #[must_use]
    pub fn worth(&self, validator: bool) -> f64 {
        if validator {
            self.validator_worth.unwrap_or(self.worth)
        } else {
            self.worth
        }
    }
}

/// For each kind of [`Observation`], how likely a node of a class is to give it.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(deny_unknown_fields))]
pub struct Evidence {
    /// [`Observation::First`].
    pub first: Option<Likelihood>,
    /// [`Observation::Missed`].
    pub missed: Option<Likelihood>,
    /// [`Observation::FaultyRecord`].
    pub faulty_record: Option<Likelihood>,
    /// [`Observation::ReferredRefused`].
    pub referred_refused: Option<Likelihood>,
    /// [`Observation::Unproven`].
    pub unproven: Option<Likelihood>,
    /// [`Observation::Unserved`].
    pub unserved: Option<Likelihood>,
    /// [`Observation::Withheld`].
    pub withheld: Option<Likelihood>,
    /// [`Observation::Busy`].
    pub busy: Option<Likelihood>,
    /// [`Observation::TxFirst`].
    pub tx_first: Option<Likelihood>,
    /// [`Observation::TxMissed`].
    pub tx_missed: Option<Likelihood>,
}

impl Evidence {
    /// The likelihood of an observation of `kind`, if given.
    #[must_use]
    pub const fn of(&self, kind: Kind) -> Option<Likelihood> {
        match kind {
            Kind::First => self.first,
            Kind::Missed => self.missed,
            Kind::FaultyRecord => self.faulty_record,
            Kind::ReferredRefused => self.referred_refused,
            Kind::Unproven => self.unproven,
            Kind::Unserved => self.unserved,
            Kind::Withheld => self.withheld,
            Kind::Busy => self.busy,
            Kind::TxFirst => self.tx_first,
            Kind::TxMissed => self.tx_missed,
        }
    }
}

/// A kind of [`Observation`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// [`Observation::First`].
    First,
    /// [`Observation::Missed`].
    Missed,
    /// [`Observation::FaultyRecord`].
    FaultyRecord,
    /// [`Observation::ReferredRefused`].
    ReferredRefused,
    /// [`Observation::Unproven`].
    Unproven,
    /// [`Observation::Unserved`].
    Unserved,
    /// [`Observation::Withheld`].
    Withheld,
    /// [`Observation::Busy`].
    Busy,
    /// [`Observation::TxFirst`].
    TxFirst,
    /// [`Observation::TxMissed`].
    TxMissed,
}

impl Kind {
    /// Every kind.
    pub const ALL: [Self; 10] = [
        Self::First,
        Self::Missed,
        Self::FaultyRecord,
        Self::ReferredRefused,
        Self::Unproven,
        Self::Unserved,
        Self::Withheld,
        Self::Busy,
        Self::TxFirst,
        Self::TxMissed,
    ];

    /// Its name, as a strategy writes it.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::First => "first",
            Self::Missed => "missed",
            Self::FaultyRecord => "faulty_record",
            Self::ReferredRefused => "referred_refused",
            Self::Unproven => "unproven",
            Self::Unserved => "unserved",
            Self::Withheld => "withheld",
            Self::Busy => "busy",
            Self::TxFirst => "tx_first",
            Self::TxMissed => "tx_missed",
        }
    }

    /// Whether it is counted among the node's peers, so that a likelihood may follow their number.
    const fn among_peers(self) -> bool {
        matches!(
            self,
            Self::First | Self::Missed | Self::TxFirst | Self::TxMissed
        )
    }
}

/// Why a strategy cannot be used.
#[derive(Debug, Clone, PartialEq)]
pub struct Invalid(String);

impl fmt::Display for Invalid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl Strategy {
    /// Dials on into the table one time in five, and judges a node by two traits.
    ///
    /// Connectivity: a node is connected, near the useful minters, or fringe, never bringing consensus data but
    /// keeping the edge linked; never seen, either alike. A connected one brings a message first one time in as many
    /// peers as the node has, a fringe one time in a hundred. A fringe peer is worth half a connected one.
    ///
    /// Honesty: a node never seen is honest nine times in ten. An honest node fails to prove a tip it told of one
    /// time in a hundred, a bad one every other time; it withholds a block it said it holds one time in twenty, a bad
    /// one two times in five. A bad node is worth nothing; an honest one twice as much while it is a validator, so a
    /// new validator is as good as any proven one, and only its faults bring it down. Nothing else is inferred: a node that cannot serve the
    /// blocks it knows of, never having said it holds them, is as welcome as any, as it keeps the edge linked.
    ///
    /// A node turns into any class about once in fifty hours.
    ///
    /// A validator weighs its share of the minting power, more the longer nothing it signed was heard: one more time
    /// for each minute, at most ten times.
    #[must_use]
    pub fn new() -> Self {
        Self {
            quiet_secs: 60.0,
            quiet_cap: 10.0,
            traits: vec![
                Trait {
                    name: "connectivity".into(),
                    change: 0.02,
                    classes: vec![
                        Class {
                            name: "connected".into(),
                            prior: 0.5,
                            validator_worth: None,
                            worth: 1.0,
                            evidence: Evidence {
                                first: Some(Likelihood::Share),
                                missed: Some(Likelihood::Rest),
                                ..Evidence::default()
                            },
                        },
                        Class {
                            name: "fringe".into(),
                            prior: 0.5,
                            validator_worth: None,
                            worth: 0.5,
                            evidence: Evidence {
                                first: Some(Likelihood::Chance(0.01)),
                                missed: Some(Likelihood::Chance(0.99)),
                                ..Evidence::default()
                            },
                        },
                    ],
                },
                Trait {
                    name: "honesty".into(),
                    change: 0.02,
                    classes: vec![
                        Class {
                            name: "honest".into(),
                            prior: 0.9,
                            validator_worth: Some(2.0),
                            worth: 1.0,
                            evidence: Evidence {
                                unproven: Some(Likelihood::Chance(0.01)),
                                withheld: Some(Likelihood::Chance(0.05)),
                                ..Evidence::default()
                            },
                        },
                        Class {
                            name: "bad".into(),
                            prior: 0.1,
                            validator_worth: None,
                            worth: 0.0,
                            evidence: Evidence {
                                unproven: Some(Likelihood::Chance(0.5)),
                                withheld: Some(Likelihood::Chance(0.4)),
                                ..Evidence::default()
                            },
                        },
                    ],
                },
            ],
        }
    }

    /// Checks that it can be used.
    ///
    /// # Errors
    ///
    /// If the quiet time is not above 0, or its cap is below 1; a trait has no class, a change that is not a rate, or priors that are
    /// not chances above 0 adding to 1; a class has a worth, plain or as a validator, below 0; a likelihood is not a
    /// chance above 0, or follows the peers for a kind not counted among them; or a kind is given for some classes
    /// of a trait and not others.
    pub fn check(&self) -> Result<(), Invalid> {
        use alloc::format;
        if !(self.quiet_secs.is_finite() && self.quiet_secs > 0.0) {
            return Err(Invalid(format!(
                "quiet_secs {} is not a time above 0",
                self.quiet_secs
            )));
        }
        if !(self.quiet_cap.is_finite() && self.quiet_cap >= 1.0) {
            return Err(Invalid(format!("quiet_cap {} is below 1", self.quiet_cap)));
        }
        for t in &self.traits {
            let name = &t.name;
            if t.classes.is_empty() {
                return Err(Invalid(format!("trait {name} has no class")));
            }
            if !(t.change.is_finite() && t.change >= 0.0) {
                return Err(Invalid(format!(
                    "trait {name}: change {} is not a rate",
                    t.change
                )));
            }
            let total: f64 = t.classes.iter().map(|class| class.prior).sum();
            if (total - 1.0).abs() > 1e-9 {
                return Err(Invalid(format!(
                    "trait {name}: priors add to {total}, not 1"
                )));
            }
            for class in &t.classes {
                let class_name = &class.name;
                if !(class.prior > 0.0 && class.prior <= 1.0) {
                    return Err(Invalid(format!(
                        "trait {name}, class {class_name}: prior {} is not a chance above 0",
                        class.prior
                    )));
                }
                for worth in [class.worth(false), class.worth(true)] {
                    if !(worth.is_finite() && worth >= 0.0) {
                        return Err(Invalid(format!(
                            "trait {name}, class {class_name}: worth {worth} is below 0"
                        )));
                    }
                }
                for kind in Kind::ALL {
                    match class.evidence.of(kind) {
                        Some(Likelihood::Chance(chance)) if !(chance > 0.0 && chance <= 1.0) => {
                            return Err(Invalid(format!(
                                "trait {name}, class {class_name}: {} {chance} is not a chance above 0",
                                kind.name()
                            )));
                        }
                        Some(Likelihood::Share | Likelihood::Rest) if !kind.among_peers() => {
                            return Err(Invalid(format!(
                                "trait {name}, class {class_name}: {} is not counted among the peers",
                                kind.name()
                            )));
                        }
                        _ => {}
                    }
                }
            }
            for kind in Kind::ALL {
                let given = t
                    .classes
                    .iter()
                    .filter(|class| class.evidence.of(kind).is_some())
                    .count();
                if given != 0 && given != t.classes.len() {
                    return Err(Invalid(format!(
                        "trait {name}: {} is given for some classes and not others",
                        kind.name()
                    )));
                }
            }
        }
        Ok(())
    }
}

impl Default for Strategy {
    /// [`Strategy::new`].
    fn default() -> Self {
        Self::new()
    }
}

/// What the caller observed of a peer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Observation {
    /// It brought a message new to the node first, the node having `among` peers.
    First {
        /// How many peers the node has, this one among them.
        among: usize,
    },
    /// A message new to the node came while it was linked, and it did not bring it first, the node having `among`
    /// peers.
    Missed {
        /// How many peers the node has, this one among them.
        among: usize,
    },
    /// It sent a record of the region that was faulty.
    FaultyRecord,
    /// It referred the node to a node as open, and that node refused the node.
    ReferredRefused,
    /// It told of a tip and, asked, did not show the endorsements of it.
    Unproven,
    /// It answered a request for blocks without one asked for: it knows of more than it holds, or serves less.
    Unserved,
    /// It answered a request for blocks without one it had said it holds.
    Withheld,
    /// It refused a request for blocks, its upload being taken: natural on a home line, so weighed lightly.
    Busy,
    /// It brought a transaction new to the node first, the node having `among` peers: the fees a validator gathers
    /// come in through such peers.
    TxFirst {
        /// How many peers the node has, this one among them.
        among: usize,
    },
    /// A transaction new to the node came while it was linked, and it did not bring it first, the node having
    /// `among` peers.
    TxMissed {
        /// How many peers the node has, this one among them.
        among: usize,
    },
}

impl Observation {
    /// Its kind, and how many peers the node has; 1 for a kind not counted among them.
    const fn kind(self) -> (Kind, usize) {
        match self {
            Self::First { among } => (Kind::First, among),
            Self::Missed { among } => (Kind::Missed, among),
            Self::FaultyRecord => (Kind::FaultyRecord, 1),
            Self::ReferredRefused => (Kind::ReferredRefused, 1),
            Self::Unproven => (Kind::Unproven, 1),
            Self::Unserved => (Kind::Unserved, 1),
            Self::Withheld => (Kind::Withheld, 1),
            Self::Busy => (Kind::Busy, 1),
            Self::TxFirst { among } => (Kind::TxFirst, among),
            Self::TxMissed { among } => (Kind::TxMissed, among),
        }
    }
}

/// What a ranker believes of a peer: for each trait, the log-chance of each class, as of a time.
#[derive(Debug, Clone)]
struct Belief {
    log_chances: Vec<Vec<f64>>,
    at: Duration,
}

/// A validator's seat: its share of the minting power, the mean being 1, and since when it is a validator.
#[derive(Debug, Clone, Copy)]
struct Seat {
    share: f64,
    since: Duration,
}

/// A node's burden and limit (NW-8).
#[derive(Debug, Clone, Copy)]
struct Room {
    burdened_above: usize,
    max_links: usize,
}

/// What a unit of value counts in a weight, for a peer worth 1.
const SCALE: f64 = 1e9;

/// Ranks peers by a [`Strategy`].
#[derive(Debug)]
pub struct Ranker {
    strategy: Strategy,
    now: Duration,
    known: BTreeSet<LinkKey>,
    table: Vec<Contact>,
    beliefs: BTreeMap<LinkKey, Belief>,
    /// The validators of the current epoch and the next.
    validators: BTreeMap<LinkKey, Seat>,
    /// When anything each node signed was last heard.
    heard: BTreeMap<LinkKey, Duration>,
    /// Its node's peers, as it saw them come and go.
    peers: BTreeSet<LinkKey>,
    /// Its node's burden and limit, if told.
    room: Option<Room>,
    values: BTreeMap<LinkKey, f64>,
    seen: Vec<Seen>,
}

impl Ranker {
    /// A ranker by `strategy`, at time zero, knowing of nothing.
    #[must_use]
    pub const fn new(strategy: Strategy) -> Self {
        Self {
            strategy,
            now: Duration::ZERO,
            known: BTreeSet::new(),
            table: Vec::new(),
            beliefs: BTreeMap::new(),
            validators: BTreeMap::new(),
            heard: BTreeMap::new(),
            peers: BTreeSet::new(),
            room: None,
            values: BTreeMap::new(),
            seen: Vec::new(),
        }
    }

    /// Its strategy.
    #[must_use]
    pub const fn strategy(&self) -> &Strategy {
        &self.strategy
    }

    /// Takes the time.
    pub fn tick(&mut self, now: Duration) {
        self.now = self.now.max(now);
    }

    /// Calls the peer of `key` known, as the operator gave it (AD-4).
    pub fn know(&mut self, key: LinkKey) {
        self.known.insert(key);
    }

    /// Puts `table` in place of the contacts of the table (AD-2).
    pub fn set_table(&mut self, table: Vec<Contact>) {
        self.table = table;
    }

    /// Puts `value` in place of what the caller values the peer of `key` at; 1 until it does.
    pub fn set_value(&mut self, key: LinkKey, value: f64) {
        self.values.insert(key, value);
    }

    /// What the caller values the peer of `key` at.
    #[must_use]
    pub fn value(&self, key: &LinkKey) -> f64 {
        self.values.get(key).copied().unwrap_or(1.0)
    }

    /// Puts `powers` in place of the validators of the current epoch and the next, each with its minting power: they
    /// are worth what their classes are worth to a validator while they are ones, and weigh their share of the power
    /// and how long nothing they signed was heard (see [`Strategy::quiet_secs`]). One that stays keeps the time it
    /// became one.
    pub fn set_validators(&mut self, powers: impl IntoIterator<Item = (LinkKey, f64)>) {
        let powers: Vec<(LinkKey, f64)> = powers.into_iter().collect();
        #[expect(clippy::cast_precision_loss, reason = "a count of validators is small")]
        let mean = powers.iter().map(|&(_, power)| power).sum::<f64>() / powers.len().max(1) as f64;
        self.validators = powers
            .into_iter()
            .map(|(key, power)| {
                let since = self
                    .validators
                    .get(&key)
                    .map_or(self.now, |seat| seat.since);
                let share = if mean > 0.0 { power / mean } else { 1.0 };
                (key, Seat { share, since })
            })
            .collect();
    }

    /// Takes it that something the node of `key` signed was heard, now: an endorsement or a block of its, by any
    /// path, as a signature is its own whoever passed it on.
    pub fn heard(&mut self, key: LinkKey) {
        self.heard.insert(key, self.now);
    }

    /// Tells it its node's burden and limit (NW-8), so that a node not among its peers must outrank more of them
    /// the further its node is into its burden; see [`Ranker::weight`](deflagation::Ranker::weight).
    pub const fn set_room(&mut self, burdened_above: usize, max_links: usize) {
        self.room = Some(Room {
            burdened_above,
            max_links,
        });
    }

    /// Takes `observation` of the peer of `key`, now.
    pub fn see(&mut self, key: LinkKey, observation: Observation) {
        let (kind, among) = observation.kind();
        // The only peer cannot have missed what came: there was none to bring it first.
        if kind == Kind::Missed && among < 2 {
            return;
        }
        let now = self.now;
        let traits = &self.strategy.traits;
        let belief = self.beliefs.entry(key).or_insert_with(|| Belief {
            log_chances: traits
                .iter()
                .map(|t| {
                    t.classes
                        .iter()
                        .map(|class| libm::log(class.prior))
                        .collect()
                })
                .collect(),
            at: now,
        });
        let hours = now.saturating_sub(belief.at).as_secs_f64() / 3600.0;
        belief.at = now;
        for (t, logs) in traits.iter().zip(&mut belief.log_chances) {
            if hours > 0.0 && t.change > 0.0 {
                let kept = libm::exp(-t.change * hours);
                for (class, log) in t.classes.iter().zip(logs.iter_mut()) {
                    *log = libm::log(class.prior + (libm::exp(*log) - class.prior) * kept);
                }
            }
            let chance = |class: &Class| class.evidence.of(kind).map(|l| l.chance(among));
            // A kind not given says nothing, and what no class could give says nothing of the classes.
            if t.classes
                .iter()
                .all(|class| chance(class).is_none_or(|chance| chance <= 0.0))
            {
                continue;
            }
            for (class, log) in t.classes.iter().zip(logs.iter_mut()) {
                if let Some(chance) = chance(class) {
                    *log += libm::log(chance);
                }
            }
            normalize(logs);
        }
    }

    /// The chance of each class of the trait at `index` that the peer of `key` is of it, now.
    ///
    /// # Panics
    ///
    /// If the strategy has no trait at `index`.
    #[must_use]
    pub fn chances(&self, key: &LinkKey, index: usize) -> Vec<f64> {
        self.log_chances(key)[index]
            .iter()
            .map(|&log| libm::exp(log))
            .collect()
    }

    /// What the peer of `key` is expected to be worth, now, before its value: over the traits, the product of the
    /// worth of each class weighed by its chance.
    #[must_use]
    pub fn worth(&self, key: &LinkKey) -> f64 {
        // As `log_chances`, without gathering them: the node asks this of every peer it ranks.
        let validator = self.validators.contains_key(key);
        let belief = self.beliefs.get(key);
        let hours = belief.map_or(0.0, |belief| {
            self.now.saturating_sub(belief.at).as_secs_f64() / 3600.0
        });
        self.strategy
            .traits
            .iter()
            .enumerate()
            .map(|(index, t)| {
                let kept = if hours > 0.0 && t.change > 0.0 {
                    libm::exp(-t.change * hours)
                } else {
                    1.0
                };
                t.classes
                    .iter()
                    .enumerate()
                    .map(|(at, class)| {
                        let chance = belief.map_or(class.prior, |belief| {
                            let last = libm::exp(belief.log_chances[index][at]);
                            class.prior + (last - class.prior) * kept
                        });
                        class.worth(validator) * chance
                    })
                    .sum::<f64>()
            })
            .product()
    }

    /// What the node saw of its peers since the last take, in order.
    pub fn take_seen(&mut self) -> Vec<Seen> {
        core::mem::take(&mut self.seen)
    }

    /// For each trait, the log-chance of each class that the peer of `key` is of it, now: what was last inferred,
    /// moved towards the priors by the change since.
    fn log_chances(&self, key: &LinkKey) -> Vec<Vec<f64>> {
        let priors = || {
            self.strategy
                .traits
                .iter()
                .map(|t| {
                    t.classes
                        .iter()
                        .map(|class| libm::log(class.prior))
                        .collect()
                })
                .collect()
        };
        let Some(belief) = self.beliefs.get(key) else {
            return priors();
        };
        let hours = self.now.saturating_sub(belief.at).as_secs_f64() / 3600.0;
        self.strategy
            .traits
            .iter()
            .zip(&belief.log_chances)
            .map(|(t, logs)| {
                if hours <= 0.0 || t.change <= 0.0 {
                    return logs.clone();
                }
                let kept = libm::exp(-t.change * hours);
                t.classes
                    .iter()
                    .zip(logs)
                    .map(|(class, &log)| {
                        libm::log(class.prior + (libm::exp(log) - class.prior) * kept)
                    })
                    .collect()
            })
            .collect()
    }

    /// The weight of a node not among its peers, `weight` as measured, under the bar of its node's room.
    fn barred(&self, weight: u64) -> u64 {
        let Some(room) = self.room else {
            return weight;
        };
        let mut peers: Vec<u64> = self
            .peers
            .iter()
            .filter(|key| !self.known.contains(*key))
            .map(|key| self.measured(key))
            .collect();
        let depth = peers.len().saturating_sub(room.burdened_above);
        let burden = room.max_links.saturating_sub(room.burdened_above).max(1);
        let outrank = (peers.len() * depth.saturating_sub(1))
            .div_ceil(burden)
            .clamp(1, peers.len().max(1));
        if outrank == 1 {
            return weight;
        }
        peers.sort_unstable();
        if weight > peers[outrank - 1] {
            weight
        } else {
            weight.min(peers[0])
        }
    }

    /// What a validator's seat counts in its weight: its share of the power, times one more for each quiet time since
    /// anything it signed was heard, or since it became one if later, up to the cap; 1 for any other node.
    fn seat(&self, key: &LinkKey) -> f64 {
        let Some(seat) = self.validators.get(key) else {
            return 1.0;
        };
        let last = self
            .heard
            .get(key)
            .map_or(seat.since, |&heard| heard.max(seat.since));
        let quiet = self.now.saturating_sub(last).as_secs_f64() / self.strategy.quiet_secs;
        seat.share * (1.0 + quiet).min(self.strategy.quiet_cap)
    }

    /// The weight of a peer that is not known: what it is expected to be worth times its value.
    fn measured(&self, key: &LinkKey) -> u64 {
        // A cast saturates, and takes what is not a number to 0.
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "a weight saturates and is at least 0"
        )]
        let weight = libm::round(self.worth(key) * self.value(key) * self.seat(key) * SCALE) as u64;
        weight
    }
}

/// Turns log-weights, not all of them 0 in chance, into log-chances that add to 1.
fn normalize(logs: &mut [f64]) {
    let top = logs.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let total = top + libm::log(logs.iter().map(|&log| libm::exp(log - top)).sum::<f64>());
    for log in logs {
        *log -= total;
    }
}

impl deflagation::Ranker for Ranker {
    fn contacts(&self) -> Vec<Contact> {
        self.table.clone()
    }

    fn observe(&mut self, seen: Seen) {
        match seen {
            Seen::Up(key) => self.peers.insert(key),
            Seen::Down(key) => self.peers.remove(&key),
            Seen::Sent { .. } => false,
        };
        self.seen.push(seen);
    }

    /// [`Weight::Known`] for a peer the operator gave, and otherwise what it is expected to be worth times its value.
    ///
    /// Told its node's room, it raises the bar for a node not among its peers the further its node is into its
    /// burden: such a node must outrank one of its peers at the bottom of the burden, and further in a share of them
    /// as large as the share of the burden filled below its last link; if it does not, it weighs no more than its
    /// lowest peer, which the node does not take it for (NW-8).
    fn weight(&self, key: &LinkKey) -> Weight {
        if self.known.contains(key) {
            return Weight::Known;
        }
        let weight = self.measured(key);
        if self.peers.contains(key) {
            return Weight::Measured(weight);
        }
        Weight::Measured(self.barred(weight))
    }

    fn pick_dial(&mut self, region: &[Contact], table: &[Contact], draw: u64) -> Option<Contact> {
        let candidates = || region.iter().chain(table);
        let weights: Vec<u64> = candidates()
            .map(|contact| self.measured(&contact.key).saturating_add(1))
            .collect();
        let total = weights
            .iter()
            .fold(0u64, |total, &weight| total.saturating_add(weight));
        let mut at = draw.checked_rem(total)?;
        for (contact, weight) in candidates().zip(weights) {
            if at < weight {
                return Some(*contact);
            }
            at -= weight;
        }
        candidates().last().copied()
    }
}

#[cfg(test)]
mod tests {
    use core::net::{Ipv4Addr, SocketAddr};

    use deflagation::Ranker as _;

    use super::*;

    /// A draw out of a counter: splitmix64.
    const fn mix(draw: u64) -> u64 {
        let mut z = draw.wrapping_add(0x9e37_79b9_7f4a_7c15);
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn key(i: u8) -> LinkKey {
        [i; 32]
    }

    fn contact(i: u8) -> Contact {
        Contact {
            addresses: deflagation::Addresses::from(SocketAddr::from((
                Ipv4Addr::LOCALHOST,
                10_000 + u16::from(i),
            ))),
            key: key(i),
        }
    }

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-9
    }

    /// The default strategy, with nodes that never change.
    fn steady() -> Strategy {
        let mut strategy = Strategy::new();
        for t in &mut strategy.traits {
            t.change = 0.0;
        }
        strategy
    }

    /// The default strategy with its trait `name` alone, nodes never changing.
    fn only(name: &str) -> Strategy {
        let mut strategy = steady();
        strategy.traits.retain(|t| t.name == name);
        strategy
    }

    /// The chance after Bayes on `chance` of the first of two classes, with the likelihoods of each.
    fn bayes(chance: f64, first: f64, second: f64) -> f64 {
        chance * first / (chance * first + (1.0 - chance) * second)
    }

    #[test]
    fn the_default_strategy_can_be_used() {
        assert_eq!(Strategy::new().check(), Ok(()));
    }

    #[test]
    fn a_peer_the_operator_gave_is_known() {
        let mut ranker = Ranker::new(Strategy::new());
        ranker.know(key(1));
        assert_eq!(ranker.weight(&key(1)), Weight::Known);
    }

    #[test]
    fn a_node_never_seen_is_worth_what_the_priors_say() {
        let ranker = Ranker::new(Strategy::new());
        // Connected or fringe alike, honest nine times in ten.
        let expected = (0.5 * 1.0 + 0.5 * 0.5) * 0.9;
        assert!(close(ranker.worth(&key(1)), expected));
        assert_eq!(ranker.weight(&key(1)), Weight::Measured(675_000_000));
    }

    #[test]
    fn a_peer_never_first_and_never_at_fault_levels_off_at_the_fringe_worth() {
        let mut ranker = Ranker::new(only("connectivity"));
        for _ in 0..2000 {
            ranker.see(key(1), Observation::Missed { among: 8 });
        }
        assert!(
            close(ranker.worth(&key(1)), 0.5),
            "{}",
            ranker.worth(&key(1))
        );
    }

    #[test]
    fn a_peer_first_one_time_in_as_many_as_the_peers_levels_off_at_the_connected_worth() {
        for among in [3, 8, 20] {
            let mut ranker = Ranker::new(only("connectivity"));
            for _ in 0..200 {
                ranker.see(key(1), Observation::First { among });
                for _ in 1..among {
                    ranker.see(key(1), Observation::Missed { among });
                }
            }
            assert!(close(ranker.worth(&key(1)), 1.0), "among {among}");
        }
    }

    #[test]
    fn with_more_peers_being_first_says_less_and_missing_says_less() {
        let mut ranker = Ranker::new(only("connectivity"));
        ranker.see(key(1), Observation::First { among: 2 });
        ranker.see(key(2), Observation::First { among: 16 });
        ranker.see(key(3), Observation::Missed { among: 2 });
        ranker.see(key(4), Observation::Missed { among: 16 });
        let connected = |i| ranker.chances(&key(i), 0)[0];
        assert!(close(connected(1), bayes(0.5, 0.5, 0.01)));
        assert!(close(connected(2), bayes(0.5, 1.0 / 16.0, 0.01)));
        assert!(close(connected(3), bayes(0.5, 0.5, 0.99)));
        assert!(close(connected(4), bayes(0.5, 15.0 / 16.0, 0.99)));
        assert!(connected(1) > connected(2) && connected(2) > 0.5);
        assert!(connected(3) < connected(4) && connected(4) < 0.5);
    }

    #[test]
    fn a_peer_that_brings_transactions_first_is_worth_more_than_one_that_brings_none() {
        let mut strategy = only("connectivity");
        let supply = &mut strategy.traits[0];
        supply.name = "supply".into();
        for class in &mut supply.classes {
            class.evidence = Evidence {
                tx_first: class.evidence.first,
                tx_missed: class.evidence.missed,
                ..Evidence::default()
            };
        }
        let mut ranker = Ranker::new(strategy);
        for _ in 0..200 {
            ranker.see(key(1), Observation::TxFirst { among: 2 });
            ranker.see(key(2), Observation::TxMissed { among: 2 });
            // News of the chain says nothing of transactions.
            ranker.see(key(2), Observation::First { among: 2 });
        }
        assert!(close(ranker.worth(&key(1)), 1.0));
        assert!(close(ranker.worth(&key(2)), 0.5));
    }

    #[test]
    fn faults_take_a_peer_to_nothing() {
        let mut ranker = Ranker::new(steady());
        for _ in 0..200 {
            ranker.see(key(1), Observation::Unproven);
        }
        assert!(ranker.worth(&key(1)) < 1e-9);
    }

    #[test]
    fn the_worth_is_the_product_over_the_traits() {
        let mut ranker = Ranker::new(steady());
        ranker.see(key(1), Observation::First { among: 4 });
        ranker.see(key(1), Observation::Withheld);
        let connected = bayes(0.5, 0.25, 0.01);
        let honest = bayes(0.9, 0.05, 0.4);
        let expected = (connected + (1.0 - connected) * 0.5) * honest;
        assert!(close(ranker.worth(&key(1)), expected));
    }

    /// The weight of the node of `i` to `ranker`.
    fn weighs(ranker: &Ranker, i: u8) -> f64 {
        #[expect(clippy::cast_precision_loss, reason = "a test's weights are small")]
        let weight = ranker.weight(&key(i)).value().expect("measured") as f64;
        weight / SCALE
    }

    #[test]
    fn a_new_validator_is_as_good_as_a_proven_one_and_only_its_faults_bring_it_down() {
        let mut ranker = Ranker::new(steady());
        ranker.set_validators([(key(1), 1.0), (key(2), 1.0)]);
        // Connected or fringe alike; honest nine times in ten, and then worth twice any other.
        let validator = 0.75 * 0.9 * 2.0;
        assert!(close(ranker.worth(&key(1)), validator));
        for _ in 0..50 {
            ranker.heard(key(2));
        }
        assert_eq!(weighs(&ranker, 1), weighs(&ranker, 2));
        assert!(close(ranker.worth(&key(3)), 0.75 * 0.9));
        ranker.see(key(1), Observation::Unproven);
        let honest = bayes(0.9, 0.01, 0.5);
        assert!(close(ranker.worth(&key(1)), 0.75 * honest * 2.0));
        // No longer a validator, it is worth what any node is, and what was seen of it stays.
        ranker.set_validators([(key(2), 1.0)]);
        assert!(close(ranker.worth(&key(1)), 0.75 * honest));
    }

    #[test]
    fn a_validator_weighs_more_the_longer_nothing_it_signed_was_heard() {
        let mut ranker = Ranker::new(steady());
        ranker.set_validators([(key(1), 1.0)]);
        let fresh = weighs(&ranker, 1);
        ranker.tick(Duration::from_secs(60));
        assert!(close(weighs(&ranker, 1), 2.0 * fresh));
        ranker.heard(key(1));
        assert!(close(weighs(&ranker, 1), fresh));
        ranker.tick(Duration::from_secs(90));
        assert!(close(weighs(&ranker, 1), 1.5 * fresh));
        ranker.tick(Duration::from_secs(3600));
        assert!(close(weighs(&ranker, 1), 10.0 * fresh));
        // Any other node weighs the same however long it was not heard.
        assert!(close(weighs(&ranker, 2), 0.75 * 0.9));
    }

    #[test]
    fn a_validator_weighs_its_share_of_the_power() {
        let mut ranker = Ranker::new(steady());
        ranker.set_validators([(key(1), 3.0), (key(2), 1.0)]);
        let worth = ranker.worth(&key(1));
        assert!(close(weighs(&ranker, 1), 1.5 * worth));
        assert!(close(weighs(&ranker, 2), 0.5 * worth));
    }

    #[test]
    fn a_validator_that_stays_is_quiet_since_it_became_one_and_a_new_one_since_now() {
        let mut ranker = Ranker::new(steady());
        ranker.heard(key(2));
        ranker.set_validators([(key(1), 1.0)]);
        ranker.tick(Duration::from_secs(120));
        ranker.set_validators([(key(1), 1.0), (key(2), 1.0)]);
        let worth = ranker.worth(&key(1));
        assert!(close(weighs(&ranker, 1), 3.0 * worth));
        assert!(close(weighs(&ranker, 2), worth));
    }

    /// A ranker whose node is burdened above six of eight links, with `peers` peers weighing 1 to `peers` in tenths,
    /// and a known peer besides.
    fn roomy(peers: u8) -> Ranker {
        let mut ranker = Ranker::new(only("connectivity"));
        ranker.set_room(6, 8);
        ranker.know(key(100));
        ranker.observe(Seen::Up(key(100)));
        for i in 1..=peers {
            ranker.set_value(key(i), f64::from(i) / 10.0);
            ranker.observe(Seen::Up(key(i)));
        }
        ranker
    }

    /// The weight of node 50 to `ranker` if it is worth `value` tenths, its peers weighing their tenths.
    fn stranger(ranker: &mut Ranker, value: f64) -> u64 {
        ranker.set_value(key(50), value / 10.0);
        ranker.weight(&key(50)).value().expect("measured")
    }

    #[test]
    fn at_the_bottom_of_its_burden_a_node_not_a_peer_weighs_what_it_is_worth() {
        let mut ranker = roomy(7);
        let worth = ranker.worth(&key(50));
        for value in [0.5, 1.5, 4.5, 7.5] {
            #[expect(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                reason = "small"
            )]
            let expected = libm::round(worth * value / 10.0 * SCALE) as u64;
            assert_eq!(stranger(&mut ranker, value), expected);
        }
    }

    #[test]
    fn further_into_its_burden_a_node_not_a_peer_must_outrank_a_share_of_the_peers() {
        let mut ranker = roomy(8);
        let lowest = ranker.weight(&key(1)).value().expect("measured");
        let fourth = ranker.weight(&key(4)).value().expect("measured");
        // Above the lowest but not above four of eight: it weighs no more than the lowest.
        assert_eq!(stranger(&mut ranker, 3.5), lowest);
        assert_eq!(stranger(&mut ranker, 4.0), lowest);
        // Below the lowest it weighs what it is worth.
        assert!(stranger(&mut ranker, 0.5) < lowest);
        // Above four of them it weighs what it is worth.
        assert!(stranger(&mut ranker, 4.5) > fourth);
        // A peer weighs what it is worth.
        assert!(ranker.weight(&key(2)).value() > Some(lowest));
        // Gone, it is a node like any.
        ranker.observe(Seen::Down(key(8)));
        assert!(stranger(&mut ranker, 3.5) > lowest);
    }

    #[test]
    fn a_kind_left_out_infers_nothing() {
        let mut ranker = Ranker::new(Strategy::new());
        let never = ranker.worth(&key(2));
        for observation in [
            Observation::FaultyRecord,
            Observation::ReferredRefused,
            Observation::Unserved,
        ] {
            ranker.see(key(1), observation);
        }
        assert!(close(ranker.worth(&key(1)), never));
    }

    #[test]
    fn without_change_what_was_seen_counts_forever() {
        let mut ranker = Ranker::new(steady());
        ranker.see(key(1), Observation::First { among: 8 });
        let worth = ranker.worth(&key(1));
        ranker.tick(Duration::from_secs(1_000_000));
        assert!(close(ranker.worth(&key(1)), worth));
    }

    #[test]
    fn certain_evidence_does_not_break_the_weight() {
        let mut strategy = Strategy::new();
        let classes = &mut strategy.traits[1].classes;
        classes[0].evidence.unproven = Some(Likelihood::Chance(1e-300));
        classes[1].evidence.unproven = Some(Likelihood::Chance(1.0));
        let mut ranker = Ranker::new(strategy);
        for _ in 0..10 {
            ranker.see(key(1), Observation::Unproven);
        }
        assert_eq!(ranker.weight(&key(1)), Weight::Measured(0));
        ranker.tick(Duration::from_secs(3600));
        let worth = ranker.worth(&key(1));
        assert!(worth > 0.0 && worth.is_finite());
    }

    #[test]
    fn the_only_peer_cannot_miss() {
        let mut ranker = Ranker::new(only("connectivity"));
        ranker.see(key(1), Observation::Missed { among: 1 });
        ranker.see(key(1), Observation::First { among: 1 });
        assert!(close(ranker.chances(&key(1), 0)[0], bayes(0.5, 1.0, 0.01)));
    }

    #[test]
    fn the_weight_scales_with_the_value_the_caller_gives() {
        let mut ranker = Ranker::new(only("connectivity"));
        ranker.set_value(key(1), 3.0);
        ranker.set_value(key(2), 0.0);
        assert_eq!(ranker.weight(&key(1)), Weight::Measured(2_250_000_000));
        assert_eq!(ranker.weight(&key(2)), Weight::Measured(0));
        assert_eq!(ranker.weight(&key(3)), Weight::Measured(750_000_000));
    }

    #[test]
    fn a_strategy_that_is_not_a_belief_is_refused() {
        let broken = |change: fn(&mut Strategy)| {
            let mut strategy = Strategy::new();
            change(&mut strategy);
            strategy.check().is_err()
        };
        assert!(broken(|s| s.traits[0].classes.clear()));
        assert!(broken(|s| s.traits[0].change = -1.0));
        assert!(broken(|s| s.traits[0].classes[0].prior = 0.7));
        assert!(broken(|s| s.traits[0].classes[0].worth = -1.0));
        assert!(broken(|s| {
            s.traits[0].classes[0].evidence.first = Some(Likelihood::Chance(0.0));
        }));
        assert!(broken(|s| {
            s.traits[1].classes[0].evidence.unproven = Some(Likelihood::Share);
        }));
        assert!(broken(|s| s.traits[1].classes[0].evidence.unproven = None));
        assert!(broken(
            |s| s.traits[1].classes[0].validator_worth = Some(-1.0)
        ));
        assert!(broken(|s| s.quiet_secs = 0.0));
        assert!(broken(|s| s.quiet_cap = 0.5));
        assert!(broken(|s| s.traits[0].classes[1].prior = 0.0));
    }

    /// How many of 1000 dials on `ranker` makes from `region` and `table` go to `to`.
    fn dials_to(ranker: &mut Ranker, region: &[Contact], table: &[Contact], to: Contact) -> usize {
        (0..1000u64)
            .filter(|&draw| ranker.pick_dial(region, table, mix(draw + 1000)) == Some(to))
            .count()
    }

    #[test]
    fn dials_on_go_to_the_region_or_the_table_by_weight() {
        let region = [contact(1), contact(2)];
        let table = [contact(3)];
        let mut ranker = Ranker::new(Strategy::new());
        let to_table = dials_to(&mut ranker, &region, &table, contact(3));
        assert!((280..390).contains(&to_table), "{to_table} of 1000");
        ranker.set_value(key(3), 0.0);
        assert_eq!(dials_to(&mut ranker, &region, &table, contact(3)), 0);
        ranker.set_value(key(3), 1.0);
        ranker.set_value(key(1), 0.0);
        ranker.set_value(key(2), 0.0);
        assert_eq!(dials_to(&mut ranker, &region, &table, contact(3)), 1000);
    }

    #[test]
    fn a_validator_long_unheard_draws_most_dials_on_and_once_heard_few() {
        let region: Vec<Contact> = (10..20).map(contact).collect();
        let table = [contact(3)];
        let mut ranker = Ranker::new(Strategy::new());
        ranker.set_validators([(key(3), 1.0)]);
        ranker.tick(Duration::from_secs(600));
        // Ten times what it weighed fresh, twice what ten strangers weigh.
        let quiet = dials_to(&mut ranker, &region, &table, contact(3));
        assert!((610..720).contains(&quiet), "{quiet} of 1000");
        ranker.heard(key(3));
        let heard = dials_to(&mut ranker, &region, &table, contact(3));
        assert!((120..220).contains(&heard), "{heard} of 1000");
    }

    #[test]
    fn with_one_side_empty_dials_on_go_to_the_other_and_with_both_to_none() {
        let mut ranker = Ranker::new(Strategy::new());
        assert_eq!(ranker.pick_dial(&[contact(1)], &[], 0), Some(contact(1)));
        assert_eq!(ranker.pick_dial(&[], &[contact(3)], 0), Some(contact(3)));
        assert_eq!(ranker.pick_dial(&[], &[], 0), None);
    }

    #[test]
    fn the_table_is_dialed_in_proportion_to_weight() {
        let mut ranker = Ranker::new(Strategy::new());
        ranker.set_value(key(4), 99.0);
        let table = [contact(3), contact(4)];
        let heavy = (0..1000u64)
            .filter(|&draw| ranker.pick_dial(&[], &table, mix(draw)) == Some(contact(4)))
            .count();
        assert!((970..1000).contains(&heavy), "{heavy} of 1000");
    }

    #[test]
    fn what_the_node_saw_is_kept_for_the_caller() {
        let mut ranker = Ranker::new(Strategy::new());
        ranker.observe(Seen::Up(key(1)));
        ranker.observe(Seen::Down(key(1)));
        assert_eq!(ranker.take_seen(), [Seen::Up(key(1)), Seen::Down(key(1))]);
        assert_eq!(ranker.take_seen(), []);
    }

    #[test]
    fn the_table_is_what_the_ranker_vouches_for() {
        let mut ranker = Ranker::new(Strategy::new());
        ranker.set_table(alloc::vec![contact(3)]);
        assert_eq!(ranker.contacts(), [contact(3)]);
    }
}
