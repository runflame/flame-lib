# flamed

One archival Flame node. It opens a chain, keeps a current Utreexo proof for
every unspent contract, indexes history by contract and by predicate,
archives every block it accepts, and answers wallets over JSON-RPC 2.0.

It is not a peer. It has no network but its RPC port, no reorganization, no
consensus, and no way of learning about a block someone else made. A devnet
build mints on a timer because one node with a timer is the smallest thing
that produces blocks at all; a build without the `devnet` feature mints
nothing and holds no allocation, which makes it an honest node that can open
and serve a chain and can create neither blocks nor funds.

## What the node keeps that the chain forgets

A `Blockchain` keeps roots and an accumulator. Three things a wallet needs
are not in it:

- **A proof.** The accumulator is a set of merkle roots; a membership proof
  is the holder's to keep. Except that a `Catchup` repairs a proof across
  exactly one block, so a proof two blocks old cannot be repaired at all, and
  a wallet that is not following every block cannot maintain one. The node
  does follow every block, so `UtxoSet` holds one live proof per unspent
  contract and refreshes all of them on every connect. That is the Utreexo
  bridge role, and it is the single reason a wallet can go offline.
- **Which transaction did what.** `connect` reports only
  `ExecutionRecord { kind, txid }`. The node re-executes each transaction to
  recover its effect log and archives the log in `TxIndex`.
- **Which predicate locks which contract.** The chain never knew: an id
  commits the predicate, but nothing indexes the reverse. `OutputIndex` keeps
  that map, which is what makes `scan` possible and what Phase 3's wallet
  discovery will be built on. It also keeps the note that follows each
  output, the `Data` entry right after it in its log, byte for byte and
  never parsed ([Confidential payments](../docs/payments.md#the-node)).

All three live in the node's database, `node.redb` ([redb](https://docs.rs/redb)),
behind a small store trait so another engine can replace it. The unspent set
keeps the Utreexo forests themselves, node by node, and reads a proof off
them when one is asked for. Bulky bytes (effect logs, contracts, notes,
origins) are kept once each, by their SHA-256. Each block is written in one
transaction of the database, with the tip it leads to, so a crash leaves the
database at a block boundary. A block is archived in `blocks.bin` before its
write is committed, so the database is never ahead of the archive; opening
connects any block the archive has beyond it.

The chain's own state (the actors and both accumulators) is checkpointed in
the same write every `checkpoint_blocks` blocks (1000 by default): the last
time and the accumulators whole, and each actor touched since the checkpoint
before, one entry an actor in the `actors` table (an actor gone takes its
entry with it). A node from a snapshot has written none of its actors yet,
so its first checkpoint writes all of them. Opening reads the last
checkpoint and every actor's entry, and replays, through the chain alone,
only the blocks since. Block times are in the block headers ([Times](#times)).

A node can start from a snapshot instead of genesis: a block's header and
the state it commits to (`Node::install_snapshot`, into an empty data
directory). `snapshot.bin` holds both: a `u64` little-endian length, the
header's bytes, then the state. The node checks the state against the
header, opens at that block and connects only the blocks above it. Its
indexes start empty there, because the state keeps the accumulator's roots
and no contracts; it takes the coins below it from a peer, each into its
database as it comes. A node opened at genesis with no block yet may take a
snapshot: its database, then holding genesis alone, is replaced. Each coin
comes with what proves the transaction that created it under its block's
header, and for an internal execution the transaction that sent its
message, so the node keeps the records a replay would have made, the
`transaction` result included; only a failed delivery's error text, which
is not consensus, stays empty. It serves the coins on with the same proofs.
Beyond them it has no proof, record or block below the snapshot, but it
records a spend of an older contract. Nothing links the
header to genesis: the caller must know the block belongs to this chain.

## The three files

**`chainparams.toml`** is the network. Every node on one network reads
exactly these bytes. It carries the protocol version, optional `[storage]`
and `[limits]` overrides — every field falls back to the upstream default —
and, on a devnet, the `[[genesis]]` allocations. Each allocation names its
holder by exactly one of `address` (a bech32f address, read with the file's
`network` HRP) and `predicate` (a hex point, for a holder with no address to
print).

**`genesis.json`** is derived from it once, by `flamed genesis`, and read on
every start. It records the genesis hash, every chain parameter in full, and
each allocation's index, id, anchor, resolved predicate, quantity **and
bytes**.

The bytes are there because a genesis contract appears in no effect log and
the chain keeps only roots: this file is the only place that contract
exists. And because the genesis hash commits the ids through the accumulator
root and nothing else in the file, `Node::open` decodes every contract,
recomputes its id, and refuses to start on a mismatch — then checks the
recorded predicate, anchor and quantity against those same bytes, and that
the token is native Flame. The id check is what stands between a node and an
unspendable allocation; the field checks are what stand between an operator
and a file that lies about who holds the money; the flavor check is what
tells an operator that a `genesis.json` predates a change of `FLAME_FLAVOR`,
since such a file agrees with itself everywhere else.

Two nodes that agree on `genesis_hash` can still disagree on `limits`: a
block header commits the version, the two roots and the storage pool size,
not the limits. Comparing whole `chainparams.toml` files is what makes a
network agree.

**`flamed.toml`** is one node's local policy: where its data lives, where to
listen, how often to mint, the fee it will not go below, and where the mock
core indexer keeps its table (`indexer_dir`, `<data_dir>/indexer` by
default), and how many blocks apart the chain's state is checkpointed
(`checkpoint_blocks`, 1000 by default). None of it is consensus — the block interval only paces this node's own minting,
and a fee floor is an opinion about what is worth relaying.

`blocks.bin` sits beside them in the data directory: one record per block, a
`u64` little-endian length then the block's canonical bytes. A torn trailing
record means the process died mid-append; the node refuses to start and
names the byte offset, and truncating the file there is the recovery.
SIGINT and SIGTERM do not cause one: the node stops minting at the next
tick boundary, finishes a block already under way, answers the RPC calls in
flight, and exits once nothing holds the node. A second signal skips the
wait for RPC clients but still waits for the archive: it takes the node
lock, which no append is ever outside of, and exits holding it. Only
SIGKILL can tear a record.

## The RPC

Methods have no prefix and use positional parameters. Ids and points are
lowercase hex strings; blobs are standard base64.

| Method | Parameters | Answers |
|---|---|---|
| `tip` | — | the tip hash, its height, the contract root |
| `proof` | `id` | `unspent` with a proof, `spent` with where, or `unknown` |
| `proofs` | `ids` | the same, for up to 1024 ids at once |
| `contract` | `id` | the contract as published, with its height and predicate |
| `query_actor` | `id`, `argument`, `gas_limit`, `expected_block?` | read-only result `{block, height, value, gas_used}` at the current tip |
| `submit_tx` | `block_tx` | the txid, once the mempool has taken it |
| `tx_status` | `txid` | `unknown`, `mempool`, or `confirmed` with where |
| `scan` | `predicates`, `since_height` | every contract created under those predicates since that height, each with its note |
| `unspent` | `address`, `with_pending?` | every unspent contract locked to a receiving or tracking address, with its note, block time and a proof at the tip; with `with_pending`, mempool spends are removed and pending outputs are added with `received_at` instead of a height, time or proof |
| `history` | `addresses`, `cursor?`, `limit`, `with_pending?` | the transactions that created or spent contracts of up to 256 addresses, a page at a time from either end; see [History](#history) |

Server-defined error codes, in the JSON-RPC 2.0 server range: `-32001`
`NOT_FOUND`, `-32002` `MEMPOOL_REJECTED`, `-32003` `LIMIT_EXCEEDED`,
`-32004` `INVALID_BYTES`, `-32005` `STALE_BLOCK`, `-32006` `QUERY_FAILED`,
`-32012` `INVALID_ADDRESS`. `-32007` through `-32011` are skipped because
jsonrpsee uses them for its own errors, such as an oversized request.
Anything else is `-32603`, which means the node is
broken rather than the request.

`query_actor` invokes the actor with one data argument, no authenticated
caller, and `readwrite = false`. Its argument and result are base64
`CellEnvelope`s encoding one VM `Value`: Scalar, Point, Cell, or a Dict whose
sticky `copyable` and `portable` flags remain true. Fresh empty and nested Dicts
are accepted; inserting a non-copyable value permanently disqualifies that Dict,
even after removal. Token and runtime values are rejected at any depth. Envelopes
are limited to 64 KiB, typed Dict decoding is bounded, and execution gas must
be 1..=1,000,000. The result's
`gas_used` includes VM work but excludes bounded envelope decoding. No fee
is paid and no effects persist, including on failure. Ordinary writes enter
through messages in transactions submitted with `submit_tx`.

An optional `expected_block` pins the query to that current tip; it returns
`STALE_BLOCK` if the tip has changed. It does not query historical state.
For a multi-hop lookup, reuse the first result's `block` and restart the
lookup if it becomes stale. A block hash labels the answer; it is not a
proof that a remote node executed the getter correctly.

`proofs` answers about the tip it holds at that moment, and a proof survives
exactly one block after the one it was made against. A wallet that fetches
proofs and then takes its time before `submit_tx` will be refused with
`MEMPOOL_REJECTED`; the answer is to fetch, build and submit together, and
to refetch on that code rather than to retry with the same bytes.

The protocol lives in its own crate, `flamed-rpc`, which depends on neither
`flamevm` nor `flamechain` and needs neither: every wire type is a newtype
over bytes with a public field, so a conversion is a one-liner at the call
site. That is what lets an explorer, a monitor or a WASM client speak these
methods without the VM behind them. The crate defines them once with
`#[rpc(server, client)]`, so the node's server and every consumer's client
are generated from the same declaration and cannot drift.

## History

`history` is the log of a wallet: every transaction that created a contract
for one of its addresses or spent one, with those contracts' bytes and notes.
The node cannot see amounts; the wallet opens the notes. A spent contract
comes with the note it was created with, so a wallet restored from its seed
can price a spend before it has paged back to the receipt. An entry never
changes once confirmed: it says what happened, and `unspent` says what is
true now. A transaction that touched several of the addresses, like a
payment that sends change to another address, is one entry. The genesis
allocation is an entry at height 0 with an all-zero txid and no fee.

A wallet holds two cursors around what it has read, and the range only
grows:

| Call | Reads | Returns |
|---|---|---|
| no `cursor` | the newest entries, newest first | `older`, and `newer` at the tip |
| `older` cursor | the entries before it, newest first | the next `older`, null at the beginning |
| `newer` cursor | the entries after it, oldest first | the next `newer`, and `has_newer` when the page was cut short |

`with_pending` adds the mempool's transactions for these addresses to a first
or newer page, as `pending`: a fresh snapshot each time, never part of the
paging, capped at 100 (`pending_truncated`). A pending transaction that
confirms arrives once, through the newer cursor.

A cursor is a position, never an offset: `older:12:3:<block>:<addresses>` is
the 4th execution of block 12. The chain only grows, so the entries on either
side of a position are the same however many blocks come after. The cursor
also names the block at that height and fingerprints the addresses: a cursor
on a block the chain no longer has is `STALE_BLOCK`, and the wallet starts
again without one; a cursor asked with other addresses, or one this node did
not write, is invalid params. The format is for reading in a debugger and is
promised to no one: pass a cursor back as it came, and expect it to change
with any release.

Each address's history is a list in chain order in the database. A page
reads each list whole, then binary-searches it and merges, so its cost grows
with the length of the histories it reads.

## Times

A Flame header carries `time`, Unix milliseconds, stamped by its minter: the
chain checks only that it is never before that of the last block below that
carries one. Genesis carries none, and neither does a trivial closing block. A
transaction has three times, each vouched for by someone different.

| Field | Where | Who vouches for it |
|---|---|---|
| `time` | `BlockSummary`, and `ScanEntry` and `UnspentEntry` for the creating block | the block's minter, in its header |
| `block_time` | `TransactionResult` | the block's minter, through the block |
| `locktime` | `TransactionSummary`, `PendingTransaction` | the sender: signed, never checked |
| `received_at` | `PendingTransaction`, `TransactionResult`, and `UnspentEntry` while pending | this node's clock |

All are Unix seconds. `time` and `block_time` are absent for genesis. `received_at` is absent on a confirmed
transaction this node never held pending. A confirmed transaction's time is
kept in the database; a pending one's is lost with the mempool on a restart.

**The core indexer** is the `CoreIndexer` trait in `src/indexer.rs`: `anchor`
names the core block to commit in the next header and its time, and
`time_of` gives back the time of a core block already anchored to. The
minter calls `anchor` and stamps the block with that time, or the parent's
if that is later, so a block minted again after a failed try carries the
same time. A node reads block times from the headers, its own blocks and
those it received alike.

`MockIndexer` is the only implementation, and it has no Bitcoin behind it.
It anchors height `h` to `core_block_hash(h)`, the same devnet rule as
before, so existing archives replay unchanged. The time is this machine's
clock when the indexer first saw that height. Each one is appended to
`<indexer_dir>/core-times.txt` (`<hex hash> <unix seconds>` per line) and
synced before `anchor` returns, so any time a block was shown with can be
given back. A torn last line is dropped; any other bad line stops the node
from starting. If the table is lost, the node still opens and serves every
block with its time.

A real indexer replaces it through `Node::open_with` and the node stays the
same. Several Flame blocks then anchor to one Bitcoin block and share its
time, which the hash-keyed lookup already allows.

**`locktime`** is documented as Bitcoin's: below `500_000_000` a height,
otherwise Unix seconds before which the transaction is invalid, and `0`
for no lock: include as soon as possible. Nothing enforces it yet, and the
node shows it as signed. A wallet that wants a signing time on record can
set it to the current Unix time, which is already reached and so does not
delay the transaction; it is the sender's claim, covered by the TxID.

## A recorded session

```console
$ cargo run -p flamed --features devnet -- genesis \
      --chainparams flamed/configs/chainparams.toml --out ./genesis.json
genesis 563be4e6c7091c4b559dba0fc2b9ff7848470841843e9fd623f3f0447d7c6eb3 with 1 allocation(s) -> ./genesis.json

$ cargo run -p flamed --features devnet -- run --config flamed/configs/flamed.toml
flamed: height 0 with 1 unspent contract(s), 0 block(s) archived
flamed: serving JSON-RPC on http://127.0.0.1:8545
flamed: minting every 5s
block 1 <hash, new every run: the header carries the time> txs=0 dropped=0
```

Running `genesis` twice on the same network definition gives identical
bytes, which is the property that lets two operators check they are on the
same network by comparing files.

```console
$ curl -s -X POST -H 'content-type: application/json' \
    --data '{"jsonrpc":"2.0","id":1,"method":"tip","params":[]}' \
    http://127.0.0.1:8545
{"jsonrpc":"2.0","id":1,"result":{"hash":"563be4e6…","height":0,"contract_root":"fa4a1dea…"}}

$ curl -s -X POST -H 'content-type: application/json' \
    --data '{"jsonrpc":"2.0","id":2,"method":"proof","params":["373dbd58…"]}' \
    http://127.0.0.1:8545
{"jsonrpc":"2.0","id":2,"result":{"status":"unspent","proof":"AQAAAAAAAAAAAAAAAA=="}}
```

That proof is thirteen bytes because a one-leaf accumulator has nothing to
prove against: a committed proof is a position and a list of neighbors, and
this leaf has no neighbors yet.

```console

$ curl -s -X POST -H 'content-type: application/json' \
    --data '{"jsonrpc":"2.0","id":3,"method":"submit_tx","params":["AAEC"]}' \
    http://127.0.0.1:8545
{"jsonrpc":"2.0","id":3,"error":{"code":-32004,"message":"the submitted bytes do not decode as a transaction under this chain's limits: insufficient payload bytes"}}
```

Submitting a real transaction takes a wallet, and `src/tests/node.rs` is
that recorded session: two accounts from fixed seeds, a payment, a sweep, a
restart, and a spend by the recipient — every transaction built by
`flamepayments`, submitted to the node, and confirmed.

## The image

`flamed/Dockerfile` builds one devnet node as an image, and CI
(`.github/workflows/flamed-image.yml`) pushes it to GHCR as
`ghcr.io/runflame/flamed:<full commit hash>` from every push to `main` that
touches flamed or a crate it is built from, moving `:main` along. A pull
request into `main` runs the same build and smoke test and pushes nothing.
Nothing deploys the image; a host is deployed by naming a commit, never
`:main`. The tag and the `org.opencontainers.image.revision` label are the
same full hash.

| Path | What |
|---|---|
| `/etc/flamed/flamed.toml` | [`configs/flamed.image.toml`](configs/flamed.image.toml): RPC on `0.0.0.0:8545`, data in `/var/lib/flamed` |
| `/etc/flamed/chainparams.toml` | `configs/chainparams.toml` with the genesis holder replaced |
| `/etc/flamed/genesis.json` | derived from it at build time |
| `/var/lib/flamed` | the volume: `blocks.bin`, `node.redb` and the mock indexer's times |

The genesis holder is the first receiving address of a BIP-39 mnemonic with
no passphrase, the address a wallet restored from that phrase shows first.
The build reads the phrase from the build secret `genesis_mnemonic`, turns
it into that address with `flamed address`, and keeps nothing else of it: no
layer of either stage holds the phrase. CI passes the org secret
`FLAMED_GENESIS_MNEMONIC` on `main` and fails without it; a dry run uses
BIP-39's public all-zero phrase (`abandon` ×11, `about`) and checks the
address it gets.

The same mnemonic and the same `chainparams.toml` give the same genesis, so
consecutive images are normally one chain. A run summary names the genesis
hash; an image whose hash differs from the running one is a new chain, and
it will not start on the old `blocks.bin`.

Stopping the container is a kill: `flamed` installs no signal handler, and
as PID 1 it is not killed by SIGTERM or SIGINT, so a stop ends in SIGKILL.
A kill mid-append leaves a torn record, the node refuses to start naming
the byte offset, and truncating `blocks.bin` there is the recovery. The
RPC has no authentication and no rate limit: publish it on loopback and put
a proxy in front.

## The devnet feature

Everything that exists only because minting and consensus are not designed
yet is behind `devnet`: the genesis allocations and the interval minter.
Without it, `flamed` has no `genesis` or `address` subcommand, contains no `Minter`, and
refuses a `genesis.json` that has any allocation, naming the feature in the
refusal.

In the library those items are gated `#[cfg(any(test, feature = "devnet"))]`
rather than on the feature alone, so the crate's own tests compile and run
them under a plain `cargo test` — which is what CI runs. The binary is the
exception and gates on the feature alone: `cargo test` builds the binary's
test harness with `cfg(test)` on but links the library built without it, so
an `any(test, ..)` arm there would name items that library does not have.

## What this node does not do well

Stated plainly, because each of these is a real limit and not a detail:

- **The chain's state is in memory.** The actors live in memory, as the
  chain keeps them; a checkpoint writes only those touched since the one
  before, but opening reads them all back. The actor root is rebuilt from
  every actor at each block. Undo records, a whole `Forest` each, are kept for the newest
  `UNDO_DEPTH` (100) blocks only, so the chain cannot be rewound further than
  that. The indexes, the unspent set and its forests are in the database,
  not in memory.
- **`scan` is bounded in questions, not in work.** At most 1024 predicates
  per call, but each one walks every contract ever created under it with the
  node lock held, and `since_height` filters records it has already walked
  rather than skipping them. An index keyed by `(predicate, height)` is the
  fix, and Phase 5 is where it belongs.
- **`since_height` filters on the creation height alone.** A contract
  created before that height and spent after it is not reported, so a wallet
  resuming from its last sync point learns about new contracts but not about
  the spending of old ones. Until that changes, a resuming wallet has to ask
  `proofs` about the contracts it already knows; `scan` alone is not enough
  to notice a spend.
- **A transaction whose parent confirms in the same block is dropped.** When
  a block cannot hold every candidate, the leftovers are re-admitted while
  the tip is still unchanged, which is what keeps them valid against the
  state they were built for — but a child spending a contract that very
  block creates is refused there, and its sender has to resubmit. Deferring
  it instead would mean admitting against a tip it was not built for.
- **Contracts created by anything other than an external transaction are
  invisible to the indexes, and that is reachable today.** `connect` reports
  only a kind and a txid per execution, so the node re-derives effects by
  re-running the external transactions; internal logs are produced inside
  the chain and never handed out. This is not only an actor problem. A
  `send` in an external transaction finds no actor to receive it, bounces,
  and the bounce mints a refund contract under the sender's refund
  predicate. That contract is real and in the accumulator, and this node can
  serve neither a proof nor a record for it — the money exists and is
  unspendable through this node. The node prints a line naming the count
  whenever a block contains such an execution, so the gap is visible rather
  than silent. What it holds is never *wrong*: an internal log may not carry
  an `Input`, so nothing the node believes unspent can have been spent
  behind its back. Closing the gap needs an upstream change — `connect`
  returning the logs it already has.
- **Block times are only as good as the indexer.** The mock's times are
  this machine's clock and can be lost with its directory. Nothing about
  them is consensus until a real indexer authenticates the core block.
- **The mempool does not survive a restart.** The indexes do: they are in
  the database, and opening replays only the blocks since the last
  checkpoint of the chain's state, through the chain alone.
