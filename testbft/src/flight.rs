use crate::PublicKey;
use crate::trace::{Content, Delivery, Kind, NodeTrace, since_start};
use btc_integration::watcher::BlockId;
use bytes::{Buf as _, Bytes};
use commonware_actor::{Feedback, Unreliable};
use commonware_p2p::{CheckedSender, LimitedSender, Message, Recipients};
use commonware_runtime::{IoBuf, IoBufs};
use std::fmt;
use std::num::NonZeroUsize;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// The bytes a sender adds to every message: the time it was sent.
pub const STAMP: usize = size_of::<u64>();

/// `None`: the message is not one of that channel.
pub type Classify = fn(Bytes) -> Option<Content>;

pub fn wrap<S, R>(
    trace: &NodeTrace,
    (sender, receiver): (S, R),
    session: Option<BlockId>,
    classify: Classify,
) -> (Sender<S>, Receiver<R>) {
    let sender = Sender {
        inner: sender,
        trace: trace.clone(),
    };
    let receiver = Receiver {
        inner: receiver,
        trace: trace.clone(),
        session,
        classify,
    };
    (sender, receiver)
}

#[derive(Clone)]
pub struct Sender<S> {
    inner: S,
    trace: NodeTrace,
}

impl<S: LimitedSender<PublicKey = PublicKey>> LimitedSender for Sender<S> {
    type PublicKey = PublicKey;
    type Checked<'a>
        = Checked<S::Checked<'a>>
    where
        S: 'a;

    fn check(
        &mut self,
        recipients: Recipients<PublicKey>,
    ) -> Result<Self::Checked<'_>, SystemTime> {
        let sent = self.trace.now();
        let inner = self.inner.check(recipients)?;
        Ok(Checked { inner, sent })
    }
}

pub struct Checked<C> {
    inner: C,
    sent: SystemTime,
}

impl<C: CheckedSender> CheckedSender for Checked<C> {
    type PublicKey = C::PublicKey;

    fn recipients(&self) -> Vec<Self::PublicKey> {
        self.inner.recipients()
    }

    fn send(self, message: impl Into<IoBufs> + Send, priority: bool) -> Unreliable<Feedback> {
        let sent = since_start(self.sent).as_nanos() as u64;
        let mut message = message.into();
        message.prepend(IoBuf::from(sent.to_be_bytes().to_vec()));
        self.inner.send(message, priority)
    }
}

pub struct Receiver<R> {
    inner: R,
    trace: NodeTrace,
    session: Option<BlockId>,
    classify: Classify,
}

impl<R> commonware_p2p::Receiver for Receiver<R>
where
    R: commonware_p2p::Receiver<PublicKey = PublicKey>,
{
    type Error = R::Error;
    type PublicKey = PublicKey;

    async fn recv(&mut self) -> Result<Message<PublicKey>, Self::Error> {
        let (from, mut message) = self.inner.recv().await?;
        // Every peer sends through a `Sender`, so the time is there.
        let sent = UNIX_EPOCH + Duration::from_nanos(message.get_u64());
        let now = self.trace.now();
        let content = (self.classify)(message.clone().into());
        if let (Some(content), Some(from)) = (content, self.trace.node_of(&from)) {
            let delivery = Delivery {
                session: self.session,
                from,
                content,
                bytes: message.len(),
                flight: now.duration_since(sent).expect("sent before it came"),
            };
            self.trace.record(Kind::Received(delivery));
        }
        Ok((from, message))
    }

    fn capacity(&self) -> NonZeroUsize {
        self.inner.capacity()
    }
}

impl<R: fmt::Debug> fmt::Debug for Receiver<R> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.inner.fmt(f)
    }
}
