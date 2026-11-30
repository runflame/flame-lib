use crate::p2p::{self, Channels};
use crate::scenario::{NODES, PARAMS};
use crate::trace::{Content, Kind, NodeTrace};
use crate::{Context, Digest, PublicKey};
use bitcoin::hashes::Hash as _;
use btc_integration::watcher::BlockId;
use bytes::Bytes;
use commonware_actor::Feedback;
use commonware_codec::{Decode as _, DecodeExt as _};
use commonware_consensus::{
    Automaton, CertifiableAutomaton, Relay, Reporter, Viewable,
    simplex::{
        self, Engine, Floor, ForwardPolicy, Plan, SkipBudget, SkipPolicy,
        elector::RoundRobin,
        types::{Activity, Certificate, Vote},
    },
    types::{Epoch, ViewDelta},
};
use commonware_cryptography::{Sha256, ed25519};
use commonware_p2p::Recipients;
use commonware_parallel::Sequential;
use commonware_runtime::{Handle, Supervisor as _, buffer::paged::CacheRef};
use commonware_utils::{
    NZDuration, NZU16, NZUsize,
    channel::{fallible::FallibleExt, mpsc, oneshot},
    ordered::Set,
};
use std::time::Duration;

pub type Scheme = simplex::scheme::ed25519::Scheme;
type ViewContext = simplex::types::Context<Digest, PublicKey>;

#[derive(Clone, Copy)]
pub struct View {
    pub number: u64,
    pub parent: Digest,
}

impl From<&ViewContext> for View {
    fn from(context: &ViewContext) -> Self {
        View {
            number: context.round.view().get(),
            parent: context.parent.1,
        }
    }
}

pub enum Message {
    Propose {
        view: View,
        response: oneshot::Sender<Digest>,
    },
    Verify {
        view: View,
        block: Digest,
        response: oneshot::Sender<bool>,
    },
    Relay {
        block: Digest,
        to: Recipients<PublicKey>,
    },
    Finalized {
        block: Digest,
    },
}

/// Every message comes with the Bitcoin block of its session.
pub type Mailbox = mpsc::UnboundedSender<(BlockId, Message)>;

#[derive(Clone)]
struct Application {
    session: BlockId,
    node: Mailbox,
}

impl Application {
    fn tell(&self, message: Message) -> bool {
        self.node.send_lossy((self.session, message))
    }
}

impl Automaton for Application {
    type Context = ViewContext;
    type Digest = Digest;

    async fn propose(&mut self, context: ViewContext) -> oneshot::Receiver<Digest> {
        let (response, receiver) = oneshot::channel();
        self.tell(Message::Propose {
            view: View::from(&context),
            response,
        });
        receiver
    }

    async fn verify(&mut self, context: ViewContext, payload: Digest) -> oneshot::Receiver<bool> {
        let (response, receiver) = oneshot::channel();
        self.tell(Message::Verify {
            view: View::from(&context),
            block: payload,
            response,
        });
        receiver
    }
}

impl CertifiableAutomaton for Application {}

impl Relay for Application {
    type Digest = Digest;
    type PublicKey = PublicKey;
    type Plan = Plan<PublicKey>;

    fn broadcast(&mut self, payload: Digest, plan: Plan<PublicKey>) -> Feedback {
        let to = match plan {
            Plan::Forward { recipients, .. } => recipients,
            Plan::Propose { .. } | Plan::Prepare { .. } => Recipients::All,
        };
        if self.tell(Message::Relay { block: payload, to }) {
            Feedback::Ok
        } else {
            Feedback::Closed
        }
    }
}

#[derive(Clone)]
struct Observer {
    application: Application,
    trace: NodeTrace,
}

impl Reporter for Observer {
    type Activity = Activity<Scheme, Digest>;

    fn report(&mut self, activity: Self::Activity) -> Feedback {
        let session = self.application.session;
        let kind = match activity {
            Activity::Nullification(nullification) => Kind::Nullified {
                session,
                view: nullification.view().get(),
            },
            Activity::Finalization(finalization) => {
                let block = finalization.proposal.payload;
                self.application.tell(Message::Finalized { block });
                Kind::Finalized {
                    session,
                    view: finalization.view().get(),
                    block,
                }
            }
            _ => return Feedback::Ok,
        };
        self.trace.record(kind);
        Feedback::Ok
    }
}

fn vote_content(message: Bytes) -> Option<Content> {
    let vote = Vote::<Scheme, Digest>::decode(message).ok()?;
    let view = Some(vote.view().get());
    let (kind, block) = match vote {
        Vote::Notarize(vote) => ("notarize", Some(vote.proposal.payload)),
        Vote::Nullify(_) => ("nullify", None),
        Vote::Finalize(vote) => ("finalize", Some(vote.proposal.payload)),
    };
    Some(Content {
        kind,
        view,
        block,
        bitcoin: None,
    })
}

fn certificate_content(message: Bytes) -> Option<Content> {
    let certificate = Certificate::<Scheme, Digest>::decode_cfg(message, &NODES).ok()?;
    let view = Some(certificate.view().get());
    let (kind, block) = match certificate {
        Certificate::Notarization(proved) => ("notarization", Some(proved.proposal.payload)),
        Certificate::Nullification(_) => ("nullification", None),
        Certificate::Finalization(proved) => ("finalization", Some(proved.proposal.payload)),
    };
    Some(Content {
        kind,
        view,
        block,
        bitcoin: None,
    })
}

fn fetch_content(_: Bytes) -> Option<Content> {
    Some(Content {
        kind: "certificate fetch",
        ..Default::default()
    })
}

pub struct Config {
    pub key: ed25519::PrivateKey,
    pub btc_block: BlockId,
    pub committee: Vec<PublicKey>,
    /// The Flame block the session builds on.
    pub start: Digest,
}

/// The engine writes to `node` and runs until its handle is aborted.
pub async fn start(
    context: Context,
    cfg: Config,
    channels: &mut Channels,
    node: Mailbox,
) -> Handle<()> {
    let (trace, session) = (&channels.trace, cfg.btc_block);
    let votes = p2p::open_session(&mut channels.votes, trace, session, vote_content).await;
    let certificates = &mut channels.certificates;
    let certificates = p2p::open_session(certificates, trace, session, certificate_content).await;
    let resolver = p2p::open_session(&mut channels.resolver, trace, session, fetch_content).await;

    // Two Bitcoin blocks of one height give two sessions: the hash of the
    // block goes into the namespace of the signatures. It also shuffles the
    // order of the leaders.
    let hash = cfg.btc_block.hash.to_byte_array();
    let namespace = [b"flame".as_slice(), &hash].concat();
    let committee = Set::from_iter_dedup(cfg.committee);
    // A node outside the committee follows the session: it checks the
    // certificates and signs nothing.
    let scheme = Scheme::signer(&namespace, committee.clone(), cfg.key)
        .unwrap_or_else(|| Scheme::verifier(&namespace, committee));
    let application = Application {
        session: cfg.btc_block,
        node,
    };
    let observer = Observer {
        application: application.clone(),
        trace: trace.clone(),
    };
    let delta = PARAMS.delta;
    let skip = if PARAMS.skip_inactive_leaders {
        SkipPolicy::Enabled {
            timeout: 4 * delta,
            budget: SkipBudget::Participants,
        }
    } else {
        SkipPolicy::Disabled
    };
    let engine = simplex::Config {
        scheme,
        elector: RoundRobin::<Sha256>::shuffled(&hash),
        blocker: channels.control.clone(),
        automaton: application.clone(),
        relay: application,
        reporter: observer,
        strategy: Sequential,
        partition: format!("validator-{}-{}", trace.node, cfg.btc_block.hash),
        mailbox_size: NZUsize!(1024),
        epoch: Epoch::new(cfg.btc_block.height),
        floor: Floor::Genesis(cfg.start),

        leader_timeout: 2 * delta,
        certification_timeout: 3 * delta,
        timeout_retry: delta,
        skip,
        fetch_timeout: NZDuration!(Duration::from_secs(1)),
        fetch_retry_delay: Duration::from_millis(100),
        forward: ForwardPolicy::SilentVoters,

        view_retention: ViewDelta::new(10),
        track_historical_votes: false,
        replay_buffer: NZUsize!(1024 * 1024),
        write_buffer: NZUsize!(1024 * 1024),
        page_cache: CacheRef::new(NZU16!(1024), NZUsize!(10)),
    };
    Engine::new(context.child("engine"), engine).start(votes, certificates, resolver)
}
