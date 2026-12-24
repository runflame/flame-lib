# Confidential payments

This document specifies how a wallet pays a Receiving Address with a
confidential token: how the sender builds each output and the encrypted note
that travels with it, where the note sits in the transaction log, how the
recipient finds and opens it, and how the recipient later spends the output.

The words MUST, MUST NOT, SHOULD, and MAY specify implementation requirements
for wallets and nodes that interoperate. None of them is a consensus rule; see
[Scope and trust boundary](#scope-and-trust-boundary).

## Status

Implemented. `flamepayments` sends and receives: `build_transfer` seals a
note for every output it creates, and `open_note` opens one. `flamed` keeps
the note that follows each output and returns it from `scan`, `unspent`
and `history`.

The protocol uses [FlameKD keys](flamekd.md#key-types-and-capabilities);
this document owns the payment-specific cryptography and validation rules.

## Scope and trust boundary

This document specifies what wallets and nodes agree on off chain. Nothing in
it is consensus. The chain validates a payment like any other transaction:
its script, its `mix` range proofs, and its signature. To the chain a note is
an ordinary `Data` entry, and no validator parses, checks, or decrypts one. A
note that is malformed, or that misstates its output, is valid on chain; only
its recipient can tell ([Receiving](#receiving)).

| Party | Holds | Does |
| --- | --- | --- |
| Sender | the recipient's address and `r` | Builds the output and its note. |
| Node | no keys | Keeps history, and returns each output with the entry that follows it, byte for byte. |
| Recipient | `v_n` and `s_n` | Finds, opens, checks, and spends the output. |

A node can withhold an output or its note. A wallet that does not check an
output's membership proof against a chain state it trusts also relies on the
node for the output's existence: a note that opens proves only that its
writer knew `V`, and anyone given the address knows `V`.

## Notation

Group notation, `G` and `enc` follow
[FlameKD's representations](flamekd.md#group-and-representations);
`Transcript`, `append`, `challenge_scalar` and `challenge_bytes` follow its
[transcript conventions](flamekd.md#transcript-conventions).
`++` denotes byte concatenation.

`LE64(q)` applies the [U64 encoding](encoding.md#primitives-and-containers)
to quantity `q`.

Payment address tuples are defined in [FlameKD](flamekd.md#key-types-and-capabilities)
and their human-readable forms in [Address formats](address.md#keys-and-payment-addresses).
An address here is never the FlameVM
`Address` type ([`flamevm.md`](flamevm.md#addresses)), which names a send
target, a predicate or an actor message.

`Com(x, b) = x*G + b*B̃` is a Pedersen commitment over flamevm's generators,
`PedersenGens::default()` from `bulletproofs`: its base point is `G`, and
`B̃` is its blinding generator. The Token layout is defined in
[Cell-based encoding](encoding.md#values-and-contracts).

## Overview

For a [Receiving Address](flamekd.md#key-types-and-capabilities), `S` locks
the payment: it becomes the output's predicate, and only its secret `s` can
authorize a spend. `V` encrypts the payment: the sender runs a
Diffie-Hellman exchange against it, and only its secret `v` recovers the
shared secret.

For each output, the sender draws a fresh scalar `r` and publishes `R = r*G`.
Both sides reach the same point `X`, the sender as `r*V` and the recipient as
`v*R`. Two transcripts over `X`, bound to `R` and to the address, give the
output's two blinding factors and a key for its note. The note carries the
quantity, the flavor, and a memo, encrypted under that key, and is logged
directly after the output:

```text
Header · Input(id)… · Fee(fee)
Output(Contract { enc(S_a), anchor, Token { C_qty, C_flv } })   Data(0x01 ++ enc(R_0) ++ tag_0 ++ ct_0)
Output(Contract { enc(S_b), anchor, Token { C_qty, C_flv } })   Data(0x01 ++ enc(R_1) ++ tag_1 ++ ct_1)
```

The recipient finds its outputs by predicate, computes `X` from `R`, decrypts
the note, rebuilds both commitments from what it read, and compares them with
the published ones. Because every secret of the output derives from `X` and
public values, the recipient never needs the sender to deliver anything out
of band, and a wallet restored from its seed recovers every output it owns,
change included, from any node that has kept the chain's history
([Restoring from a seed](#restoring-from-a-seed)).

## The Receiving Address

The output's predicate is `Predicate::opaque(enc(S))`: the bare public
spending key, with no Taproot tree behind it. A spend authorizes by signing
the transaction with `signtx`
([`flamepayments.md`](../flamepayments/flamepayments.md#an-address-and-a-predicate)).

`S` appears on chain; `V` never does. The predicate is `S` itself, not a
one-time key derived per payment, so a node can index outputs by predicate
and a wallet can ask for its own. The cost is linkability: two payments to
one address show the same predicate, although their amounts stay hidden.
Wallets SHOULD hand out a fresh address for each payment.

[Tracking Addresses](flamekd.md#key-types-and-capabilities) and clear-token
payments carry no note and are outside this document.

## Sender randomness

For each output, the sender MUST draw `r` uniformly at random from the
nonzero scalars. It MUST NOT reuse `r` for another output, including an
output of a transaction that never confirms, and MUST NOT choose `r` with a
known relation to any other `r`, such as `r_i = r_0 + i`. A sender SHOULD
hedge `r` against a weak system random number generator, for example with a
Merlin `TranscriptRng` rekeyed with the transaction's signing keys and
finalized with the system generator.

| Failure | Consequence |
| --- | --- |
| The same `r` for two outputs to one address | The same `X`, so the same blinding factors. `C_1 - C_2 = (q_1 - q_2)*G` shows whether the amounts are equal, and a 64-bit difference falls to a kangaroo search in about 2^32 steps. Disclosing one output discloses the other. |
| A predictable `r` | Anyone computes `X = r*V`: the amount, the flavor, and the memo are public. |
| An `r` with a known relation to another | Anyone holding one `X` computes the other. |

## The shared secret

```text
R = r*G
X = r*V      (sender)
X = v*R      (recipient)
```

`V` must satisfy [FlameKD's key validation](flamekd.md#group-and-representations).
The recipient MUST decode `R` with decaf448 decoding
and MUST reject an encoding that is invalid or decodes to the identity. With
`v` nonzero and a prime-order group, `X` is then never the identity.

## Derivations

Each transcript is named for what it derives.

```text
P = Transcript("flame.blinding")
P.append("R", enc(R))
P.append("S", enc(S))
P.append("V", enc(V))
P.append("X", enc(X))
qty_blinding = P.challenge_scalar("qty")
flv_blinding = P.challenge_scalar("flv")

K = Transcript("flame.notekey.v1")
K.append("R", enc(R))
K.append("S", enc(S))
K.append("V", enc(V))
K.append("X", enc(X))
siv_key = K.challenge_bytes("siv_key", 32)
```

All appends and challenges occur in the stated order on the same transcript.

Both transcripts bind the output and its recipient before the shared secret:
`R` is the output's one-time public key, and `(S, V)` is the Receiving
Address it pays. Both sides hold every input. The sender has `R` from its
`r` and `(S, V)` from the address. The recipient reads `R` from the note,
`S` from the output's predicate, and `V` from its own address.

`flame.blinding` carries no version, on purpose. The blinding factors are
fixed into commitment points on chain the moment an output is created, so
this derivation can never change for an existing output. A different
blinding derivation needs a different label, and wallets keep this one for
as long as any output made with it can be unspent.

`flame.notekey.v1` carries the note version, `0x01`. A note whose version
byte has been changed selects a different key and fails authentication, so
the version needs no other binding.

## Commitments

```text
C_qty = Com(qty, qty_blinding)
C_flv = Com(flv, flv_blinding)
```

These points fill the output's [Token fields](encoding.md#values-and-contracts).
In `flamevm` they are `Commitment::blinded_with_factor(qty, qty_blinding)` and
`Commitment::blinded_with_factor(flv, flv_blinding)`. Native-token flavor and
quantity units are defined in [Tokens](flamevm.md#tokens).

## The note

The plaintext is:

```text
plaintext = LE64(qty) ++ enc(flv) ++ memo
```

The memo is arbitrary bytes. It has no length prefix and no padding.

The note is encrypted with AES-128-SIV
([RFC 5297](https://www.rfc-editor.org/rfc/rfc5297)) under `siv_key`: the
first 16 bytes are the CMAC key and the last 16 bytes the CTR key. There is
no associated data: the SIV is computed over zero header strings and the
plaintext. The output is `tag ++ ciphertext`, the 16-byte synthetic IV
followed by a ciphertext as long as the plaintext. This is what
`aes_siv::siv::Aes128Siv::encrypt` returns in the RustCrypto `aes-siv` crate.

The note is:

| Offset | Size | Field | |
| ---: | ---: | --- | --- |
| 0 | 1 | version, `0x01` | clear |
| 1 | 56 | `enc(R)` | clear |
| 57 | 16 | SIV tag | clear |
| 73 | 8 | `LE64(qty)` | encrypted |
| 81 | 56 | `enc(flv)` | encrypted |
| 137 | N | memo | encrypted |

A note is `137 + N` bytes, and the memo's length is public: `N` is the note's
length minus 137. The memo MUST be at most 3958 bytes, so the note fits the
[TxLog Data blob](encoding.md#txlog) without additional framing.

## Building the transaction

After each confidential `output`, append its note with:

```text
pushcell(note_i)  log
```

This leaves the stack as it found it. The complete transfer-building example
is in the [flamepayments crate guide](../flamepayments/flamepayments.md#a-transfer);
opcode semantics are specified in [FlameVM](flamevm.md#instruction-set).

### Pairing

The note of an output is the `Data` entry immediately following that
`Output` in the same `TxLog`. No other entry is a note.

A sender MUST place a note directly after every output with a `Token`
payload that the payment creates, the change included. Position then says
nothing about which output is the payment: every confidential output has a
note in the same place. If only payments carried notes, the notes would mark
them.

An output whose payload is a `ClearToken` carries no note: its amount and
flavor are already public. The `Data` entry immediately following it, if
any, is its memo as plain bytes, public like the amount; `flamepayments`
always logs one, empty when the sender wrote no memo. Outputs locked by
other predicates, such as actors or script branches, are outside this
document.

### Output order

A sender SHOULD order a payment's outputs by `enc(C_qty)`, compared as bytes.
Under a fresh blinding factor that encoding is uniformly distributed, so the
order says nothing about which output is the change. A recipient never
relies on an output's position.

### On the wire

The transaction layout and IDs are specified in
[Cell-based encoding](encoding.md#transactions-and-execution-witnesses).
The note travels as a program Cell and becomes a `Data` entry on execution.
Both are committed by the signed transaction, so nobody but the signer can
alter it. Logging is charged under [FlameVM's log rules](flamevm.md#log).

## Receiving

A wallet processes each `Output` of a transaction's log as follows:

1. If the predicate point is not `enc(S_n)` of an address the wallet owns,
   skip the output. Otherwise note which `(branch, n)` it is.
2. If the payload is a `ClearToken`, the output is owned and open; it needs
   no note. Its memo is the entry immediately following the `Output` if
   that entry is `Data` of at most 3958 bytes, read as plain bytes, and
   empty otherwise: whoever pays a `ClearToken` chooses that entry, and
   nothing longer is a memo a sender writes. Neither case affects the
   amount. If the
   payload is a `Token`, continue. Any other payload is outside this
   document.
3. Take the entry immediately following the `Output`. If there is none, or
   it is not `Data`, the result is **no note**.
4. If the note is empty, the result is **malformed**. If byte 0 is not
   `0x01`, the result is **unknown version**; a later version may have
   another length. If the note is shorter than 137 bytes, the result is
   **malformed**.
5. Decode `R` from bytes 1..57. If it is invalid or the identity, the result
   is **malformed**.
6. Compute `X = v_n*R`, then `siv_key` from `R`, `S_n` (the output's
   predicate), `V_n`, and `X`. Decrypt bytes 57.. with AES-128-SIV and no
   associated data. If authentication fails, the result is
   **undecryptable**.
7. Read `qty` from plaintext bytes 0..8, `flv` from bytes 8..64, and the memo
   from the rest. If `flv` is not a canonical scalar encoding, the result is
   **malformed**.
8. Compute both blinding factors from the same inputs. If
   `Com(qty, qty_blinding)` is not the published `C_qty`, or
   `Com(flv, flv_blinding)` is not the published `C_flv`, the result is
   **opening mismatch**.
9. Otherwise the output is owned and open. Keep its opening
   `(qty, flv, qty_blinding, flv_blinding)` and its memo.

`flamepayments` makes the check in step 8 by rebuilding the contract with
`Token::from_opening` and comparing contract ids, as
`InputSpec::confidential` does. The two are equivalent: with the predicate
and anchor fixed, a contract's id covers exactly the two commitment points.

| Result | Meaning | Wallet |
| --- | --- | --- |
| open | The note matches the output. | Counts toward the balance. |
| no note, malformed, undecryptable | The output is ours but cannot be read. | Keep and list it; exclude it from the balance. |
| unknown version | A newer format. | Keep and list it; exclude it from the balance. A wallet that knows the version can open it. |
| opening mismatch | The note decrypts but does not describe the output: the sender erred or lied. | Keep and flag it; never count it. |

### Restoring from a seed

Nothing in this procedure depends on state the wallet had to save: every
input is derived from the seed or was published. A wallet restored from its
seed re-derives its addresses, asks a node for their outputs, and recovers
every opening and memo. Two things bound that promise.

**History.** Restoring needs an archival source that retains outputs and their
notes ([The node](#the-node)). From `flamed`, `history` gives a wallet's
outputs and spends in one walk back from the tip, each spend with the note
its output was created with, and `unspent` gives what it can spend now.
Consensus validation alone does not require retaining this history; see [Contracts and Utreexo](blockchain.md#contracts-and-utreexo).

**Lookahead.** A wallet finds only outputs to the addresses it derives. How
far past its last used index a wallet looks is outside this specification,
as it is outside `flamekd.md`'s. A payment to an address beyond that range
stays unfound until the wallet looks further.

## Spending

A spend publishes nothing about the amount it spends. It follows the witness
path described in
[`flamepayments.md`](../flamepayments/flamepayments.md#why-inputs-travel-as-witnesses):

1. Rebuild the contract with open commitments from the opening:
   `Token::from_opening(qty, flv, qty_blinding, flv_blinding)` inside
   `Contract::new(opaque(S_n), anchor, …)`. Its id MUST equal the published
   id.
2. Push it with `push_literal(CellValue::contract(c))`, then `input` and `signtx`.
   Public cells and private annotations follow the VM's
   [Cell witness rules](flamevm.md#cell) and
   [transaction encoding](encoding.md#transactions-and-execution-witnesses);
   openings stay with the prover.
3. Authorize with `s_n`, the spending scalar of the address, through the
   transaction's `signtx` aggregate signature.

Input and membership-proof fields are defined in
[Cell-based encoding](encoding.md#blocks-and-utreexo). A spender MUST NOT open the
token with `decrypt`, which takes the quantity and both blinding factors as
script literals that every verifier re-executes. A sender MAY `decrypt` a
token that `mix` has just created for an output it means to publish as a
`ClearToken`, under blinding factors used for nothing else: that reveals the
output's amount, which the `ClearToken` publishes anyway, and nothing more.

A spend needs neither the note nor `siv_key`: the opening and `s_n` are
enough.

## The node

A node indexes outputs by predicate. For each `Output` it records the entry
immediately following it, if that entry is `Data`, byte for byte, and
returns it with the output: `ScanEntry.note`, `UnspentEntry.note` and
`HistoryContract.note` in `flamed-rpc`, base64 like the contract envelope. A
`history` entry returns a spent output with the note it was created with, so
a wallet can price a spend before it reaches the payment that created the
output ([`flamestore.md`](../flamestore/flamestore.md#history)). The node does not
parse, check, or decrypt notes; it holds no keys.

A node that prunes history and still answers `scan`, `unspent` or
`history` MUST keep, with every unspent output it keeps, the note that
follows it. Without the note the output can be found but not opened, and a
wallet restoring from its seed cannot recover it.

`flamed` rebuilds its indexes from its block archive at startup
([`flamestore.md`](../flamestore/flamestore.md#what-the-node-keeps-that-the-chain-forgets)),
so recording notes needs no migration of existing data directories.

## Privacy

Hidden from everyone but the sender and the recipient:

- the quantity and flavor of every output;
- the memo's contents;
- the quantity and flavor of every spent input.

Visible to everyone:

- the predicate each output pays, and so every pair of payments to one
  address;
- the transaction graph: which contracts a transaction spends and creates;
- the number of outputs;
- the memo's length;
- the fee, which is cleartext.

## Disclosure

A sender or a recipient can show a third party what one output holds.

| Disclosed | Size | The holder can | Beyond this output |
| --- | ---: | --- | --- |
| Opening `(qty, flv, qty_blinding, flv_blinding)` | 104 bytes | Check the quantity and flavor against the published commitments. | Nothing. The memo stays private, and the check needs neither the note nor its version. |
| `siv_key` | 32 bytes | Read the note, including the memo. | Nothing, but the holder cannot check the amount against the commitments. |
| `siv_key` and both blinding factors | 96 bytes | Read the note and check it. | Nothing. |
| `X` | 56 bytes | Everything above. | Every output whose `r` was reused or related, and anything else ever derived from this exchange. A recipient that computes `v*R` on request for any `R` offered to it also answers Diffie-Hellman queries on `v`. |

To prove an amount, disclose the opening; add `siv_key` only when the memo
is part of what is being proved. Disclosure interfaces MUST NOT return `v` or
`X`. None of the permitted disclosure values allows spending, which needs `s_n`.

A sender that may need to prove a payment later must keep what it will
disclose. It cannot recompute any of it: `r` was random, and `X` needs `v`.

## Versioning

Byte 0 of a note is its version, and this document defines `0x01`. A later
version gets a new byte and a new note key label, `flame.notekey.vN`, and MAY
keep `flame.blinding`.

A note never changes version. A `0x01` note stays one until its output is
spent, so wallets MUST keep decoding `0x01` notes while any `0x01` output
can be unspent, which in practice is forever. A wallet that meets a version
it does not know keeps the output as **unknown version**.

## Compliance with flamekd

Key derivation and its compromise boundaries are specified in
[FlameKD](flamekd.md#compromise-boundaries). Payment-specific requirements live
in [Sender randomness](#sender-randomness), [The shared secret](#the-shared-secret),
[Derivations](#derivations) and [Disclosure](#disclosure).

The binding follows
[HPKE](https://www.rfc-editor.org/rfc/rfc9180.html#section-4.1), whose
key schedule takes the sender's ephemeral key and the recipient's public key
alongside the shared secret. In decaf448 no known attack needs it: the
group has prime order and one encoding per point, so `v*R' = v*R` only when
`R' = R`. It is kept because it makes the construction the one HPKE's
analysis covers, and because it keeps keys distinct if a later version
shares one `R` across outputs or one `V` across predicates. It does not
replace the other requirements: an `r` reused toward one address repeats `R`, `S`,
and `V` along with `X`.

An implementation shows compliance with four checks: two outputs to one
address get different `R`; an identity or invalid `R` is malformed; the
[test vectors](#test-vectors), which fix every transcript input and its
order, are reproduced exactly; and no disclosure interface returns `v` or
`X`.

## Prior art

Non-normative. Slingshot's address protocol (`accounts/src/address.rs` in
the Slingshot repository) is the closest predecessor. It runs the same
exchange against an address's encryption key and derives both blinding
factors through one transcript bound to the address, which also yields XOR
pads in place of a cipher. Its 73-byte `data` entry has no
version, no memo, and no MAC; a 1-byte keyed distinguisher filters
candidates, and the commitments are the only integrity check. Only payments
to an address carried an entry: change used receivers whose blinding factors
depend on the amount, so a seed alone could not recover it. The entries were
therefore sorted among all of the transaction's data entries, because an
entry next to its output would have marked the payment.

This document puts a note on every confidential output, change included,
which is what makes both the adjacent placement and restoring from a seed
possible, and it adds a MAC, an encrypted memo, and a version byte.

## Test vectors

These vectors use a binary seed of 64 zero bytes on testnet, account 0. This
is public test material, not a seed to use for funds. `r` is given as its
canonical encoding. Notes are split at 56-byte boundaries; concatenate the
lines without whitespace.

### Payment with a memo

Recipient `m/35263'/1'/0'/0/0`, Receiving Address:

```
t1p33f8237kyaftnka2gg68a5h2fl3rr0wxry09z98zqq3ym709accsehq7n83sshe96k0qt8rs0ktnmds5afxzpkm2crsdxu5i1nfya74ad8w04j70k7wf0vmtjw3wrd6cj0ge9eglhpqz6pqv8d6v4a3ll90erlns5r67y0ycglcpj858t690tgq3xlcay6aka
```

Inputs:

```
v     65263e9e178732d5be15a7e0d9fd2485fb92d3247e88b58643dc66c25c35399c5b5d2b9d803677421e400862ad4d2cfff766046f7727673f
r     0101010101010101010101010101010101010101010101010101010101010101010101010101010101010101010101010101010101010101
qty   40000000000
flv   0100000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000
memo  "invoice 42" (10 bytes)
```

Derived values:

```
S             0c6293aa3eb13a95cedd5211a3f697527f118dee30c8f288a71001126fcf2f718866e0f4cf1842f92eacf02ce383ecb9edb0a7526106db56
V             9a49df57ad3b9f5979f6f392f66d72745c36eb127a325ca3f70805a081876e995ec7ff2bf23fce141ebc479308fe0323d0ebd15eb40226fe
R             e08c7dd15b10c48974de0db7d08e4a8d5420dd71b07724b593b1a25285c38d281e8d7dd36d1c7d571a2893782c0c7a4e17eba6a502ef04f9
X             50de363de1dba6ab3fe4f408ee557b0e0259eb40846df01680020a721041054c2aaf3bde3ee783b19477e45f3bff5cacc8f01de8d168974f
qty_blinding  d3da03bdbe09146a1e801b1c087eea2064ae300cb40a1193c148ba627421067995c866ef4256bb5d6d9ee95808263af1244c1448a2653413
flv_blinding  7193f14d93a776cf4ad48323d4adb24f394bf29074a539a9e1de63ddf22d5ca56204eb1d7d388f9102ec985c64b98115d02b13ce40b48939
siv_key       53fa1e8edf606cae565b3152bf7b04c48a3b2b9e86bd07390e18390173a1874c
C_qty         e0c6cfa43c57bc5797be4dc194dd7be20c102b2c394eab7a6af08e990993e2ad03d163b901c136397b26584c9630c578bce3c7f72589e551
C_flv         fe437411e470b7b096a63c9aea8dd9965b4b542c11bcaa4a964f5f2e0af87ad1be6f1df6dc7854657851796d3863069fc68c962e7c515061
tag           cf7d49bd4436c91ec49c1ba4838e008c
```

Note (147 bytes):

```
01e08c7dd15b10c48974de0db7d08e4a8d5420dd71b07724b593b1a25285c38d281e8d7dd36d1c7d571a2893782c0c7a4e17eba6a502ef04
f9cf7d49bd4436c91ec49c1ba4838e008c53cccf431e3d37e13e9ebfda838b8a7beed8aa24dbff6fd503dced6c0849e1b221d286b9a2254e
19350aaa9c04047094f658c3b4c24d9a623063c52aada5297b3802f2081b1368b96d9c
```

### Change, no memo

Recipient `m/35263'/1'/0'/1/0`, Receiving Address:

```
t1u6svphqwzxstm2f8tj4al7fhg8vjxc45qjpnlgf2u55xmec20x7s0uzfgatmwm6aplf0z8wnr6sgegmh69v9kukxxczg6hjki1ds5m5pkvk24x2mnacg0jxvnaktn2dv3ydv3gt7237l89uksryh7qyn6fsqjpm7246qlprve43pjnlac6gzxzxdmcdv3w0xxl
```

Inputs:

```
v     2459eaa3b838406fd5648a90710fc56d7e5b6af16bb15e468ee2e5203189659ab908d1dfaefd6a87f0c3bb2bdda602574fd625e00cc84a22
r     0202020202020202020202020202020202020202020202020202020202020202020202020202020202020202020202020202020202020200
qty   99000000000
flv   0100000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000
memo  "" (0 bytes)
```

Derived values:

```
S             e6a0c0dc0e11a0bda9275cabdff93741d92362b404833fa12ae5286de70a79bd07f0494757b76f5d0fd2f11dd31ea08ca377d1585b72c636
V             6c29ba06ccb2aa656e7dc21f23327db2e6a6b2246b2285f951f7ce5e5a0325fc024f4980241df955d03e11b33588653ff71a408c2337786b
R             88cc2a57682173123039bf5bf8074cc352830666d8ccb0841060b99d8c05c297dba5984ee7d1008d042c90951994a5c0163ef2ae95e83df1
X             e48b9ed0bbc3cfbc63c362e78a41be71b4840b206486b83ae764518cc4eb0a69b9ec825f5bbd92510156c507aa5774ec527cf2537f0f6919
qty_blinding  3aa3c13b28113b5cc1e96295ba8cf13d199a4bb2bea8fd97d015b7a2b174a1818691c30717ab12725490c27200e76a536c6dc30b27c5fb20
flv_blinding  cf7b698e903eb0b2af5461554c3a561cbdf4059914309c779444536c2af46ef1265fb3d4e0de084d9cc04e5586ec93bf044010c7c1742139
siv_key       d5515977d8e24b7bf53cba21196c77b1a2d8421982862333d0bcc359a8da6fb8
C_qty         74c12b04e26b540f1bb975b6fb4cbf3c0dcb85e932e48c9b5d055540a08c4708a7eec5ba325a9e0a81c62c09b72a6280efa96b4c44a7dbd0
C_flv         1c653ba4e956b5344de277bacee8a89c9640ff30e543cf600454fd84e326b16bbd1e291db7a4d2625e349ff1dc12d51326b912fd78067e8d
tag           290e511edad86ccdb7a3641309f06444
```

Note (137 bytes):

```
0188cc2a57682173123039bf5bf8074cc352830666d8ccb0841060b99d8c05c297dba5984ee7d1008d042c90951994a5c0163ef2ae95e83d
f1290e511edad86ccdb7a3641309f064443aff153a07b59d594e78e7f54f0810b01288e638b62571c71db70cf2e36faa4202b6db73b4a900
6fd18c67512bb434b8ebb5147bccbc63a92106ee3da742a98e
```
