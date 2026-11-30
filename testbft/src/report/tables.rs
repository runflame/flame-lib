use super::{Names, Section, name, secs, table};
use crate::trace::Kind;
use crate::{Digest, Outcome};
use std::collections::BTreeMap;

pub fn sessions(sections: &[Section], names: &Names) {
    let header = [
        "bitcoin",
        "mined",
        "scenario",
        "spread",
        "committee",
        "starts",
        "first",
        "blocks",
        "serials",
        "skips",
        "height",
        "trivial",
    ];
    let rows = sections.iter().map(|section| {
        let mined = section.mined;
        let arrived = section.arrived.iter();
        let spread = match (arrived.clone().min(), arrived.max()) {
            (Some(first), Some(last)) => format!("{}ms", (*last - *first).as_millis()),
            _ => "-".into(),
        };
        let trivial = match section.trivial.len() {
            0 => "-".into(),
            nodes => format!("{nodes} nodes"),
        };
        [
            name(mined.block),
            secs(mined.at),
            mined.note.into(),
            spread,
            section.committee(),
            section.starts.len().to_string(),
            section.latency().map_or("-".into(), secs),
            section.finalized.len().to_string(),
            section.finalized_blocks(names).unwrap_or("-".into()),
            section.nullified.len().to_string(),
            (mined.block.height + 2).to_string(),
            trivial,
        ]
    });
    table("", header, rows);
}

#[derive(Default)]
struct HeightVotes {
    sent: BTreeMap<(u64, Digest), usize>,
    failed: usize,
    /// The votes the final Bitcoin chain has at the height of their block.
    on_time: usize,
    /// The votes the final Bitcoin chain has above that height.
    late: usize,
}

fn votes_by_height(outcome: &Outcome) -> (BTreeMap<u64, HeightVotes>, BTreeMap<Digest, f64>) {
    let mut by_height: BTreeMap<u64, HeightVotes> = BTreeMap::new();
    let mut heights: BTreeMap<Digest, u64> = BTreeMap::new();
    for event in &outcome.events {
        match event.kind {
            Kind::Voted(block) => {
                let votes = by_height.entry(block.height).or_default();
                *votes.sent.entry((block.serial, block.digest)).or_default() += 1;
                heights.insert(block.digest, block.height);
            }
            Kind::VoteFailed { height } => by_height.entry(height).or_default().failed += 1,
            _ => {}
        }
    }
    for vote in outcome.ledger.votes() {
        let Some(&height) = heights.get(&vote.block) else {
            continue;
        };
        let votes = by_height.entry(height).or_default();
        if vote.included == height {
            votes.on_time += 1;
        } else {
            votes.late += 1;
        }
    }
    (by_height, outcome.ledger.block_weights(&heights))
}

pub fn votes(outcome: &Outcome) {
    let header = [
        "height",
        "sent",
        "failed",
        "on time",
        "late",
        "blocks voted for: #serial, votes sent, block weight",
    ];
    let (by_height, weights) = votes_by_height(outcome);
    let rows = by_height.into_iter().map(|(height, votes)| {
        let blocks = votes.sent.iter().map(|((serial, block), sent)| {
            let weight = weights.get(block).copied().unwrap_or(0.0);
            format!("#{serial} ×{sent} {:.0}%", weight * 100.0)
        });
        let blocks: Vec<String> = blocks.collect();
        [
            height.to_string(),
            votes.sent.values().sum::<usize>().to_string(),
            votes.failed.to_string(),
            votes.on_time.to_string(),
            votes.late.to_string(),
            blocks.join(", "),
        ]
    });
    table("", header, rows);
}

pub fn summary(outcome: &Outcome, sections: &[Section]) {
    let (mut unseen, mut sessions, mut split, mut empty) = (0, 0, 0, 0);
    let (mut finalized, mut skipped) = (0, 0);
    for section in sections {
        if section.committee.is_none() {
            unseen += 1;
        }
        if section.starts.is_empty() {
            continue;
        }
        sessions += 1;
        if section.starts.len() > 1 {
            split += 1;
        }
        if section.finalized.is_empty() {
            empty += 1;
        }
        finalized += section.finalized.len();
        skipped += section.nullified.len();
    }
    let (mut sent, mut failed, mut on_time, mut late) = (0, 0, 0, 0);
    for votes in votes_by_height(outcome).0.values() {
        sent += votes.sent.values().sum::<usize>();
        failed += votes.failed;
        on_time += votes.on_time;
        late += votes.late;
    }
    let left = outcome.events.iter().filter_map(|event| match event.kind {
        Kind::MovedByVotes { dropped } if dropped > 0 => Some((event, dropped, "the votes")),
        Kind::MovedBySession { dropped } => Some((event, dropped, "its session")),
        _ => None,
    });
    let left: Vec<_> = left.collect();

    let rows = [
        ("Bitcoin blocks", outcome.mined.len()),
        ("  the best block of no node", unseen),
        ("Sessions with a committee", sessions),
        ("  finalized nothing", empty),
        ("  signers started from different blocks", split),
        ("Flame blocks finalized", finalized),
        ("Views skipped", skipped),
        ("Votes sent to Bitcoin", sent),
        ("  in Bitcoin at the height of their block", on_time),
        ("  in Bitcoin above that height", late),
        ("  not in Bitcoin when the run ended", sent - on_time - late),
        ("Votes a wallet could not send", failed),
        ("Times a node left blocks of its own", left.len()),
    ];
    let rows = rows.map(|(what, count)| [what.to_string(), count.to_string()]);
    table("", ["what", "count"], rows);
    for (event, dropped, why) in left {
        let (at, node) = (secs(event.at), event.node);
        println!("  {at:>8}  node {node} left {dropped} blocks, moved by {why}");
    }
}
