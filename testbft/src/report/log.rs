use super::{Names, Section, delivery, flights, messages, name, secs, sizes};
use crate::bitcoin_relay::BLOCK_MESSAGE;
use crate::chain::BlockName;
use crate::scenario::NODES;
use crate::trace::{Delivery, Event, Kind};
use std::collections::BTreeMap;
use std::time::Duration;

pub fn print(sections: &[Section], names: &Names, show_messages: bool) {
    for section in sections {
        let mined = section.mined;
        let note = match mined.note {
            "" => String::new(),
            note => format!(" ━━ {note}"),
        };
        println!(
            "━━ bitcoin {} ━━ mined at {}{note}",
            name(mined.block),
            secs(mined.at)
        );
        if section.committee.is_none() {
            println!("   no node had it as its best block\n");
            continue;
        }
        println!(
            "   committee {}, builds Flame height {}",
            section.committee(),
            mined.block.height + 2
        );
        for node in 0..NODES {
            if let Some((arrived, did)) = actions(section, node) {
                line(format!("node {node}"), Some(arrived), &did);
            }
        }
        views(section);

        let received = section.events.iter();
        let received = received.filter_map(|&event| Some((event, delivery(event)?)));
        let received: Vec<(&Event, &Delivery)> = received.collect();
        if !received.is_empty() {
            println!();
            messages("   ", received.iter().map(|(_, delivery)| *delivery));
        }
        if show_messages {
            for (event, delivery) in received {
                println!(
                    "   {:>8}  node {} → node {}  {}, {}",
                    secs(event.at),
                    delivery.from,
                    event.node,
                    label(delivery, names),
                    flights(delivery.flight, delivery.flight),
                );
            }
        }
        println!();
    }
}

fn line(who: String, at: Option<Duration>, what: &str) {
    let at = at.map(secs).unwrap_or_default();
    println!("   {who:<9}{at:>8}  {what}");
}

/// `None`: the block was never the best one of the node.
fn actions(section: &Section, node: usize) -> Option<(Duration, String)> {
    let own = section.events.iter().copied();
    let own: Vec<&Event> = own.filter(|event| event.node == node).collect();
    let arrived = own
        .iter()
        .position(|event| matches!(event.kind, Kind::BestBlock(_)))?;
    // A block that came from a peer after Bitcoin had brought it changed
    // nothing.
    let mut relayed = own[..arrived].iter().filter_map(|event| delivery(event));
    let relayed = relayed.find(|delivery| delivery.content.kind == BLOCK_MESSAGE);
    let source = match relayed {
        Some(delivery) => format!(
            "got it from node {} ({}, {})",
            delivery.from,
            sizes(delivery.bytes, delivery.bytes),
            flights(delivery.flight, delivery.flight)
        ),
        None => "got it from Bitcoin".into(),
    };
    let did = own[arrived..].iter();
    let did = did.filter_map(|event| describe(node, &event.kind));
    let did: Vec<String> = [source].into_iter().chain(did).collect();
    Some((own[arrived].at, did.join(", ")))
}

/// `None` for what the views and the messages show.
fn describe(node: usize, kind: &Kind) -> Option<String> {
    Some(match kind {
        Kind::MovedByVotes { dropped: 0 } => "moved up to the canonical block".into(),
        Kind::MovedByVotes { dropped } => {
            format!("LEFT {dropped} of its blocks for the canonical block")
        }
        Kind::MovedBySession { dropped } => {
            format!("LEFT {dropped} of its blocks for the blocks of the session")
        }
        Kind::Trivial(block) => format!("built trivial {block}"),
        Kind::Voted(block) => format!("voted for {block}"),
        Kind::VoteFailed { height } => format!("could NOT vote at height {height}"),
        Kind::SessionOpened {
            committee, start, ..
        } => {
            let role = if committee.is_empty() {
                "no BFT"
            } else if committee.contains(&node) {
                "signs"
            } else {
                "observes"
            };
            format!("starts on {start}, {role}")
        }
        _ => return None,
    })
}

#[derive(Default)]
struct View {
    /// When, by which node, which block and of what size.
    proposed: Option<(Duration, usize, BlockName, usize)>,
    finalized: Option<Duration>,
    nullified: bool,
}

fn views(section: &Section) {
    let mut views: BTreeMap<u64, View> = BTreeMap::new();
    for event in &section.events {
        match &event.kind {
            Kind::Proposed {
                view, block, bytes, ..
            } => {
                let proposed = (event.at, event.node, *block, *bytes);
                views.entry(*view).or_default().proposed = Some(proposed);
            }
            Kind::Finalized { view, .. } => {
                let view = views.entry(*view).or_default();
                view.finalized.get_or_insert(event.at);
            }
            Kind::Nullified { view, .. } => views.entry(*view).or_default().nullified = true,
            Kind::Received(delivery) => {
                if let Some(view) = delivery.content.view {
                    views.entry(view).or_default();
                }
            }
            _ => {}
        }
    }
    for (number, view) in views {
        let (at, block) = match view.proposed {
            Some((at, node, block, bytes)) => {
                let size = sizes(bytes, bytes);
                (Some(at), format!("node {node} proposed {block} ({size})"))
            }
            None => (None, "no block from its leader".into()),
        };
        let end = match (view.proposed, view.finalized) {
            (Some((at, ..)), Some(finalized)) => {
                format!("finalized in {}", secs(finalized.saturating_sub(at)))
            }
            _ if view.nullified => "skipped".into(),
            _ => "not finalized".into(),
        };
        line(format!("view {number}"), at, &format!("{block}, {end}"));
    }
}

/// "notarize(#12 h11) 101 B", "nullify(view 3) 68 B"
fn label(delivery: &Delivery, names: &Names) -> String {
    let content = &delivery.content;
    let block = content.block.and_then(|block| names.get(&block));
    let about = match (block, content.view, content.bitcoin) {
        (Some(block), ..) => format!("({block})"),
        (None, Some(view), _) => format!("(view {view})"),
        (None, None, Some(block)) => format!("({})", name(block)),
        (None, None, None) => String::new(),
    };
    let size = sizes(delivery.bytes, delivery.bytes);
    format!("{}{about} {size}", content.kind)
}
