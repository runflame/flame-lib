//! Bitcoin P2P, version 1 (unencrypted), over TCP: the framing of messages, and one outbound peer that drives a
//! [`BtcNode`].
//!
//! The peer shakes hands, asks for headers from the node's locator and again while answers come full, asks for the
//! blocks the node wants, and asks for headers again when the peer announces a block. It answers pings and nothing
//! else: it serves no headers or blocks.

use std::io;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use bitcoin::consensus::{deserialize, serialize};
use bitcoin::hashes::Hash;
use bitcoin::p2p::address::Address;
use bitcoin::p2p::message::{NetworkMessage, RawNetworkMessage};
use bitcoin::p2p::message_blockdata::{GetHeadersMessage, Inventory};
use bitcoin::p2p::message_network::VersionMessage;
use bitcoin::p2p::{Magic, ServiceFlags};
use bitcoin::{BlockHash, Network};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_util::sync::CancellationToken;

use crate::node::BtcNode;

/// The longest payload taken: Bitcoin Core's `MAX_PROTOCOL_MESSAGE_LENGTH`, which is also the largest a serialized
/// block can be.
pub const MAX_PAYLOAD: usize = 4_000_000;

/// A full `headers` answer: a peer that sends this many has more.
const MAX_HEADERS: usize = 2000;

/// Reads one message.
///
/// # Errors
///
/// If the stream fails, or the message is not for `magic`, too long, or malformed.
pub async fn read_message<R: AsyncRead + Unpin>(
    reader: &mut R,
    magic: Magic,
) -> io::Result<NetworkMessage> {
    let mut header = [0; 24];
    reader.read_exact(&mut header).await?;
    if header[..4] != magic.to_bytes() {
        return Err(invalid("wrong network magic"));
    }
    let length = u32::from_le_bytes(header[16..20].try_into().expect("four bytes"));
    let length = usize::try_from(length).map_err(|_| invalid("payload too long"))?;
    if length > MAX_PAYLOAD {
        return Err(invalid("payload too long"));
    }
    let mut bytes = header.to_vec();
    bytes.resize(24 + length, 0);
    reader.read_exact(&mut bytes[24..]).await?;
    let raw: RawNetworkMessage =
        deserialize(&bytes).map_err(|error| invalid(&error.to_string()))?;
    Ok(raw.into_payload())
}

/// Writes one message.
///
/// # Errors
///
/// If the stream fails.
pub async fn write_message<W: AsyncWrite + Unpin>(
    writer: &mut W,
    magic: Magic,
    message: NetworkMessage,
) -> io::Result<()> {
    writer
        .write_all(&serialize(&RawNetworkMessage::new(magic, message)))
        .await
}

/// The `version` a node sends to `peer`: no services, as it serves nothing.
#[must_use]
pub fn version(peer: SocketAddr, start_height: i32) -> NetworkMessage {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| {
            i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX)
        });
    let unspecified = SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0));
    NetworkMessage::Version(VersionMessage::new(
        ServiceFlags::NONE,
        now,
        Address::new(&peer, ServiceFlags::NONE),
        Address::new(&unspecified, ServiceFlags::NONE),
        u64::from_le_bytes(now.to_le_bytes()) ^ 0x666c_616d_6562_7463,
        "/flame-btc:0.1.0/".to_owned(),
        start_height,
    ))
}

/// Follows the peer at `address` until `shutdown`, or until the peer closes or misbehaves.
///
/// # Errors
///
/// If the peer cannot be reached, closes, or sends what the node refuses.
pub async fn follow(
    address: SocketAddr,
    network: Network,
    node: Arc<Mutex<BtcNode>>,
    shutdown: CancellationToken,
) -> io::Result<()> {
    let stream = TcpStream::connect(address).await?;
    let result = drive(stream, address, Magic::from(network), &node, &shutdown).await;
    lock(&node).forget_requests();
    result
}

async fn drive(
    stream: TcpStream,
    address: SocketAddr,
    magic: Magic,
    node: &Mutex<BtcNode>,
    shutdown: &CancellationToken,
) -> io::Result<()> {
    let (mut reader, mut writer) = stream.into_split();
    let height = i32::try_from(lock(node).tip().1).unwrap_or(i32::MAX);
    write_message(&mut writer, magic, version(address, height)).await?;
    loop {
        let message = tokio::select! {
            () = shutdown.cancelled() => return Ok(()),
            message = read_message(&mut reader, magic) => message?,
        };
        let replies = respond(&mut lock(node), message)?;
        for reply in replies {
            write_message(&mut writer, magic, reply).await?;
        }
    }
}

/// What the node says to a message from its peer.
fn respond(node: &mut BtcNode, message: NetworkMessage) -> io::Result<Vec<NetworkMessage>> {
    let get_headers = |node: &BtcNode| {
        NetworkMessage::GetHeaders(GetHeadersMessage::new(
            node.headers().locator(),
            BlockHash::all_zeros(),
        ))
    };
    let mut replies = Vec::new();
    match message {
        NetworkMessage::Version(_) => replies.push(NetworkMessage::Verack),
        NetworkMessage::Verack => {
            replies.push(NetworkMessage::SendHeaders);
            replies.push(get_headers(node));
        }
        NetworkMessage::Ping(nonce) => replies.push(NetworkMessage::Pong(nonce)),
        NetworkMessage::Headers(headers) => {
            node.take_headers(&headers)
                .map_err(|error| invalid(&format!("bad header: {error}")))?;
            if headers.len() >= MAX_HEADERS {
                replies.push(get_headers(node));
            }
        }
        NetworkMessage::Inv(items) => {
            if items
                .iter()
                .any(|item| matches!(item, Inventory::Block(_) | Inventory::WitnessBlock(_)))
            {
                replies.push(get_headers(node));
            }
        }
        NetworkMessage::Block(block) => node.take_block(block),
        _ => {}
    }
    let wanted: Vec<Inventory> = node
        .wanted()
        .into_iter()
        .map(Inventory::WitnessBlock)
        .collect();
    if !wanted.is_empty() {
        replies.push(NetworkMessage::GetData(wanted));
    }
    Ok(replies)
}

fn lock(node: &Mutex<BtcNode>) -> MutexGuard<'_, BtcNode> {
    node.lock().unwrap_or_else(PoisonError::into_inner)
}

fn invalid(why: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, why.to_owned())
}
