# flamed

The Flame node, as a daemon. It runs its chain store
([`flamestore`](../flamestore/flamestore.md)) by Simplex BFT over deflagation
links over QUIC. It follows Bitcoin with its own Bitcoin node, because each
Bitcoin block begins the BFT session of the minters its seal chains name. It
serves wallets the store's JSON-RPC.

It is one foreground process with no UI of its own: a terminal or a service
manager runs it, and a CLI or UI would talk to it.

## Running

```console
$ cargo run -p flamed -- genesis --chainparams flamestore/configs/chainparams.toml --out ./genesis.json
$ cargo run -p flamed -- run --config flamed/configs/flamed.toml
flamed: height 0 with 1 unspent contract(s), 0 block(s) archived
flamed: link key 4de7dc2d…@127.0.0.1:7740
flamed: minter key c6b9601b…
flamed: Bitcoin: none, so no BFT sessions
flamed: serving JSON-RPC on http://127.0.0.1:8545
```

`flamed address --chainparams …` prints the first receiving address of the
mnemonic on stdin, for a genesis allocation.

The `link key` line is what another node's `trusted` takes. The `minter key`
is what a seal chain's `ID01` names for this node to mint.

## `flamed.toml`

One file, three parts, each refusing keys it does not know.
[`configs/flamed.toml`](configs/flamed.toml) has them all, with their
defaults.

| Part | Keys |
|---|---|
| top level, the store's | `data_dir`, `genesis`, `rpc_bind`, `minimum_fee`, `indexer_dir`, `checkpoint_blocks` |
| `[links]` | `listen` (required), `advertise`, `trusted`, `filter`, `snapshot_every`, `from_snapshot` |
| `[bitcoin]`, optional | `network`, `peer`: the Bitcoin peer its Bitcoin node follows over P2P |

Without `[bitcoin]` the node has no sessions, so it links and serves, and
makes no blocks. `[bitcoin]` needs the `btc-embedded` feature, which is on by
default.

## Keys

Two secrets live in `data_dir`, each made on first start, written readable by
its owner alone, and kept: `link.key` (32 bytes, the link key) and
`minter.key` (56 bytes, the BFT key). Copying a data directory copies the
node's identity.

## Stopping

SIGINT or SIGTERM stops the node, answers the RPC calls in flight, and exits
once nothing works on the store. A second signal skips the wait for RPC
clients, but still takes the store's lock, so no block append is torn.

## Not there yet

- No control API for a CLI or UI. It will be a separate JSON-RPC port on
  localhost.
- A restart resumes BFT from genesis.
- Bitcoin reorgs leave the sessions already begun.
- A block's Bitcoin anchor is not checked.
- The network's genesis Bitcoin height is not configured: the seal chains count
  from Bitcoin height 0. Each height no block gets a majority of holds the seal
  clock for six Bitcoin blocks, so on a long Bitcoin chain the clock trails far
  behind and no seal comes too late.
- Fork choice (flame-btc's `choice`) does not pick the node's chain; BFT does.
- Peers are not weighed by what BFT sees of them (NW-7).
- The Bitcoin source is the embedded node only.
- On-chain entries are not read: their layout is not settled.
- No image or deployment.
