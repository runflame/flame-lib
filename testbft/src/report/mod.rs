mod log;
mod tables;

use crate::chain::BlockName;
use crate::miner::Mined;
use crate::scenario::NODES;
use crate::trace::{Delivery, Event, Kind};
use crate::{Digest, Outcome};
use btc_integration::watcher::BlockId;
use comfy_table::{Table, presets::NOTHING};
use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

type Names = BTreeMap<Digest, BlockName>;

/// `TRACE=1` adds a line per message to the log.
pub fn print(outcome: &Outcome) {
    let names = block_names(&outcome.events);
    let sections = sections(outcome);
    println!("LOG: a section per Bitcoin block; #12 h11 is Flame block number 12, of height 11\n");
    log::print(&sections, &names, std::env::var("TRACE").is_ok());
    println!("SESSIONS: one Bitcoin block per row\n");
    tables::sessions(&sections, &names);
    println!("\nVOTES: one Flame height per row\n");
    tables::votes(outcome);
    println!("\nMESSAGES: what the nodes received\n");
    messages("", outcome.events.iter().filter_map(delivery));
    println!("\nSUMMARY\n");
    tables::summary(outcome, &sections);
}

fn name(block: BlockId) -> String {
    let hash = block.hash.to_string();
    format!("{}:{}", block.height, &hash[..4])
}

fn secs(duration: Duration) -> String {
    format!("{:.2}s", duration.as_secs_f64())
}

fn range(min: String, max: String) -> String {
    if min == max {
        min
    } else {
        format!("{min}–{max}")
    }
}

fn sizes(min: usize, max: usize) -> String {
    let (per, unit, digits) = match max {
        0..1024 => (1.0, "B", 0),
        1024..1_048_576 => (1024.0, "KiB", 1),
        _ => (1_048_576.0, "MiB", 1),
    };
    let number = |bytes: usize| format!("{:.digits$}", bytes as f64 / per);
    format!("{} {unit}", range(number(min), number(max)))
}

fn flights(min: Duration, max: Duration) -> String {
    let ms = |flight: Duration| flight.as_millis().to_string();
    format!("{} ms", range(ms(min), ms(max)))
}

fn table<const N: usize>(
    indent: &str,
    header: [&str; N],
    rows: impl IntoIterator<Item = [String; N]>,
) {
    let mut table = Table::new();
    table.load_style(NOTHING).set_header(header).add_rows(rows);
    for column in table.column_iter_mut() {
        column.set_padding((0, 2));
    }
    for line in table.lines() {
        println!("{indent}{}", line.trim_end());
    }
}

fn delivery(event: &Event) -> Option<&Delivery> {
    match &event.kind {
        Kind::Received(delivery) => Some(delivery),
        _ => None,
    }
}

/// A row per kind of message, the kinds in the order they first come.
fn messages<'a>(indent: &str, deliveries: impl Iterator<Item = &'a Delivery>) {
    let mut kinds: Vec<(&str, Vec<&Delivery>)> = Vec::new();
    for delivery in deliveries {
        let kind = delivery.content.kind;
        match kinds.iter_mut().find(|(known, _)| *known == kind) {
            Some((_, group)) => group.push(delivery),
            None => kinds.push((kind, vec![delivery])),
        }
    }
    let rows = kinds.into_iter().map(|(kind, group)| {
        let mut bytes: Vec<usize> = group.iter().map(|delivery| delivery.bytes).collect();
        let mut flew: Vec<Duration> = group.iter().map(|delivery| delivery.flight).collect();
        bytes.sort();
        flew.sort();
        let median = flew[flew.len() / 2];
        [
            kind.to_string(),
            group.len().to_string(),
            sizes(bytes[0], bytes[bytes.len() - 1]),
            flights(flew[0], flew[flew.len() - 1]),
            flights(median, median),
        ]
    });
    let header = ["message", "count", "size", "flight", "median"];
    table(indent, header, rows);
}

fn block_names(events: &[Event]) -> Names {
    let named = events.iter().filter_map(|event| match &event.kind {
        Kind::SessionOpened { start: block, .. }
        | Kind::Trivial(block)
        | Kind::Voted(block)
        | Kind::Proposed { block, .. } => Some((block.digest, *block)),
        _ => None,
    });
    named.collect()
}

/// One Bitcoin block: its session, and what the nodes did while it was their
/// best block.
struct Section<'a> {
    mined: &'a Mined,
    events: Vec<&'a Event>,
    arrived: Vec<Duration>,
    /// `None`: no node had the block as its best one.
    committee: Option<&'a Vec<usize>>,
    starts: BTreeSet<Digest>,
    /// When the first member opened the session.
    opened: Option<Duration>,
    /// When the first block was finalized.
    first: Option<Duration>,
    finalized: BTreeMap<u64, Digest>,
    nullified: BTreeSet<u64>,
    /// The nodes that closed the height of the session with a trivial block.
    trivial: BTreeSet<usize>,
}

fn sections(outcome: &Outcome) -> Vec<Section<'_>> {
    let mut events: BTreeMap<BlockId, Vec<&Event>> = BTreeMap::new();
    let mut trivial: BTreeMap<u64, BTreeSet<usize>> = BTreeMap::new();
    let mut best = [None; NODES];
    for event in &outcome.events {
        let session = match &event.kind {
            Kind::BestBlock(block) => {
                best[event.node] = Some(*block);
                None
            }
            Kind::Trivial(block) => {
                trivial.entry(block.height).or_default().insert(event.node);
                None
            }
            Kind::SessionOpened { session, .. }
            | Kind::Proposed { session, .. }
            | Kind::Nullified { session, .. }
            | Kind::Finalized { session, .. } => Some(*session),
            Kind::Received(delivery) => delivery.content.bitcoin.or(delivery.session),
            _ => None,
        };
        let block = session.or(best[event.node]);
        let block = block.expect("a node starts with a best block");
        events.entry(block).or_default().push(event);
    }
    let sections = outcome.mined.iter().map(|mined| {
        let events = events.remove(&mined.block).unwrap_or_default();
        let trivial = trivial.get(&(mined.block.height + 2));
        Section::new(mined, events, trivial.cloned().unwrap_or_default())
    });
    sections.collect()
}

impl<'a> Section<'a> {
    /// Panics if two nodes saw different blocks finalized at one view.
    fn new(mined: &'a Mined, events: Vec<&'a Event>, trivial: BTreeSet<usize>) -> Self {
        let mut section = Section {
            mined,
            events,
            arrived: Vec::new(),
            committee: None,
            starts: BTreeSet::new(),
            opened: None,
            first: None,
            finalized: BTreeMap::new(),
            nullified: BTreeSet::new(),
            trivial,
        };
        for &event in &section.events {
            match &event.kind {
                Kind::BestBlock(_) => section.arrived.push(event.at),
                Kind::SessionOpened {
                    committee, start, ..
                } => {
                    // Nodes with one best Bitcoin block see one committee.
                    assert_eq!(*section.committee.get_or_insert(committee), committee);
                    if committee.contains(&event.node) {
                        section.starts.insert(start.digest);
                        section.opened.get_or_insert(event.at);
                    }
                }
                Kind::Finalized { view, block, .. } => {
                    let seen = section.finalized.entry(*view).or_insert(*block);
                    let session = name(mined.block);
                    assert_eq!(seen, block, "FORK in session {session} at view {view}");
                    section.first.get_or_insert(event.at);
                }
                Kind::Nullified { view, .. } => {
                    section.nullified.insert(*view);
                }
                _ => {}
            }
        }
        section
    }

    fn committee(&self) -> String {
        match self.committee {
            Some(committee) if committee.is_empty() => "-".into(),
            Some(committee) => {
                let nodes: Vec<String> = committee.iter().map(usize::to_string).collect();
                nodes.join(",")
            }
            None => "no session".into(),
        }
    }

    /// From the first member in the session to the first finalized block.
    fn latency(&self) -> Option<Duration> {
        Some(self.first?.saturating_sub(self.opened?))
    }

    fn finalized_blocks(&self, names: &Names) -> Option<String> {
        let mut blocks = self.finalized.values().filter_map(|block| names.get(block));
        let first = blocks.next()?;
        let last = blocks.next_back().unwrap_or(first);
        Some(range(
            format!("#{}", first.serial),
            format!("#{}", last.serial),
        ))
    }
}
