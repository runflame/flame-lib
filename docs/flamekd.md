# Flame Key Derivation

FlameKD defines deterministic hierarchies with separate spending, viewing, and
receiving capabilities. It follows the public-child derivation approach of
[BIP 32](https://github.com/bitcoin/bips/blob/master/bip-0032.mediawiki).

The words MUST, MUST NOT, SHOULD, and MAY specify implementation requirements.
This document specifies derivation and raw key tuples. Human-readable formats
are defined in [Addresses](address.md), using [Bech32f](bech32f.md).

## Group and representations

All group operations use
[decaf448](https://www.rfc-editor.org/rfc/rfc9496.html#section-5).
`q` denotes the decaf448 group order, a 446-bit prime; scalars and points
encode as 56 bytes.

Lowercase letters denote scalars modulo `q`; uppercase letters denote points.
Point addition is the group operation, and `x*G` denotes scalar multiplication
by the standard generator.
The canonical compressed encoding of `G` is:

```
6666666666666666666666666666666666666666666666666666666633333333333333333333333333333333333333333333333333333333
```

`enc(x)` and `enc(P)` use the canonical decaf448 scalar and point byte encodings.
Key import MUST reject noncanonical scalars rather than reducing them modulo
`q`, and MUST decaf448-decode points and reject invalid encodings.

Spending and viewing scalars `s` and `v` MUST be nonzero. Their public points
`S = s*G` and `V = v*G` MUST be nonidentity. Derivation material `t` is a scalar;
zero is permitted. No point `t*G` is used by this specification.

## Key types and capabilities

The tuple order below is normative, including for binary serialization.

| Type | Tuple | Capability |
| --- | --- | --- |
| Spend Key | `(s, v, t)` | Spend, view, and generate addresses; derive normal and hardened children. |
| View Key | `(S, v, t)` | View contents and generate addresses; derive normal children. |
| Recv Key | `(S, V, t)` | Generate receiving addresses and track their activity; derive normal children. |
| Receiving Address | `(S, V)` | Receive encrypted funds at this address. |
| Tracking address | `(S)` | Receive clear funds and identify activity at this spending public key. |

A Recv Key cannot decrypt encrypted contents or authorize spending. A
Tracking address does not identify other addresses in the account. Neither
address type can derive children, because neither contains `t`.

Scalar `s` authorizes spending at its own `S`; scalar `v` enables viewing at its
own `V`. Hierarchical access requires the corresponding extended key. Derivation
material `t` alone is not a tracking capability.

View Keys and Recv Keys cover their own node and descendants reached using only
normal edges. They cannot cross a hardened edge, even when exported at the root.
To share access to a hardened account, derive that account using a Spend Key and
then export its View Key or Recv Key. The standard wallet paths are defined
below; address-discovery lookahead rules are outside this specification.

## Conversions

Conversions are deterministic and do not modify the source key.

| Conversion | Input | Output |
| --- | --- | --- |
| Spend → View | `(s, v, t)` | `(s*G, v, t)` |
| View → Recv | `(S, v, t)` | `(S, v*G, t)` |
| Recv → Receiving Address | `(S, V, t)` | `(S, V)` |
| Receiving Address → Tracking Address | `(S, V)` | `(S)` |

Conversions MAY be composed. For example, a Spend Key can produce every public
address type. The reverse conversions are not provided: removing secrets or
derivation material does not make them recoverable from the resulting value.

## Seed input

The root-derivation input is exactly 64 bytes. An already available binary seed
MUST be consumed directly, without interpreting it as text or hashing it first.
Other binary lengths MUST be rejected.

Mnemonic input MUST first be converted to the standard
[BIP 39 seed](https://github.com/bitcoin/bips/blob/master/bip-0039.mediawiki#from-mnemonic-to-seed).
Use the mnemonic sentence and passphrase normalized with Unicode NFKD and
encoded as UTF-8. An omitted passphrase is the empty string. The conversion is:

```
seed = PBKDF2-HMAC-SHA512(
    password = UTF8(NFKD(mnemonic)),
    salt = UTF8("mnemonic" ++ NFKD(passphrase)),
    iterations = 2048,
    output_length = 64
)
```

Mnemonic import MUST validate the BIP 39 wordlist, length, and checksum, then
serialize the mnemonic words separated by single ASCII spaces before the seed
conversion. Passphrases MUST NOT be trimmed or case-folded. Implementations MUST
NOT use mnemonic entropy bytes in place of the 64-byte BIP 39 seed. The same
mnemonic words and passphrase produce the same 64-byte seed supplied to BIP 32.
FlameKD feeds those bytes directly into its own root transcript; it does not
apply BIP 32's master-key HMAC with key `"Bitcoin seed"`.

## Transcript conventions

`Transcript(domain)` creates a fresh
[Merlin transcript](https://merlin.cool/) using the domain as its initialization
label. Merlin here is the variant in
[flame448](https://github.com/runflame/flame448/tree/main/merlin), which runs on
STROBE-256/1600 instead of STROBE-128 and so gives different challenges. Every label in this specification is an exact, case-sensitive ASCII byte
string, without a terminating zero byte.

`P.append(label, bytes)` is Merlin's `append_message` operation. Scalar and point
messages use `enc`; indices use `LE32`, an unsigned four-byte little-endian
encoding. No extra length, type, or tuple encoding is added to these messages;
Merlin supplies its own framing.

`P.challenge_scalar(label)` requests exactly 112 challenge bytes from Merlin,
interprets them as one unsigned 896-bit little-endian integer, and reduces that
integer modulo `q`. It is not a 56-byte challenge or rejection sampling.

`P.challenge_bytes(label, n)` requests exactly `n` bytes from Merlin. The
requested length is bound into the challenge; taking a prefix of a longer
challenge does not produce the same value.

All appends and challenges occur sequentially in the stated order on the same
transcript. Each root or child derivation starts a fresh transcript. Transcript
state is not reused across derivations or cloned separately for each challenge.

## Root derivation

Given the 64-byte seed:

```
P = Transcript("FlameKD.from_seed")
P.append("seed", seed)
s = P.challenge_scalar("s")
v = P.challenge_scalar("v")
t = P.challenge_scalar("t")
return SpendKey(s, v, t)
```

If `s = 0` or `v = 0`, root derivation MUST return an error. It MUST NOT retry
with an altered seed, add a counter, or silently choose another transcript.

## Child indices

An index `i` is an unsigned 32-bit integer, `0 <= i < 2^32`.

* `0 <= i < 2^31` selects normal derivation.
* `2^31 <= i < 2^32` selects hardened derivation.

The entire value, including the hardened bit, is appended as `LE32(i)`.
Indices outside the unsigned 32-bit range MUST be rejected. A View Key or
Recv Key MUST reject hardened indices before attempting child derivation.

## Standard wallet derivation paths

Wallets following the Flame account convention MUST use this path:

```
m / 35263' / network' / account' / change / n
```

`m` is the FlameKD root Spend Key derived from the 64-byte seed. Each path
component applies one child derivation to the preceding node. An apostrophe
means hardened derivation: `x'` selects index `2^31 + x`; a component without
an apostrophe selects index `x` directly.

| Component | Value | Derivation |
| --- | --- | --- |
| Flame identifier | `35263`, spelling `FLAME` on a telephone keypad | Hardened |
| `network` | `0` for mainnet, `1` for testnet | Hardened |
| `account` | Account number, starting at `0` | Hardened |
| `change` | `0` for receiving, `1` for change | Normal |
| `n` | Address index within that branch, starting at `0` | Normal |

`account` and `n` MUST be less than `2^31`. The first path component `35263'`
therefore uses the full child index `0x800089bf`. The Flame identifier is a
private convention, not a registered BIP purpose or coin type. The network
component is scoped to Flame.

For account `0`, the receiving paths are:

| Network | Path |
| --- | --- |
| Mainnet | `m/35263'/0'/0'/0/n` |
| Testnet | `m/35263'/1'/0'/0/n` |

Replacing the penultimate component with `1` selects the change branch.
Both Receiving Addresses and Tracking addresses are conversions of the key
at the selected path.

To delegate an account, derive its Spend Key at
`m/35263'/network'/account'`, then export its View Key or Recv Key. Either can
derive `/0/n` and `/1/n`, but cannot derive sibling accounts or cross the
hardened network boundary. To delegate only receiving addresses, export the
Recv Key at `m/35263'/network'/account'/0` instead.

Network and origin path are wallet context; they cannot be recovered from the
raw key tuple. Selecting a different network requires deriving its hardened
network branch.

## Normal derivation

Every normal derivation uses the same parent public values `(S, V, t)`.
A Spend Key computes `S = s*G` and `V = v*G`; a View Key computes `V = v*G`;
a Recv Key already contains both points.

For a normal index `i`, generate the child adjustments and derivation material:

```
P = Transcript("FlameKD.derivation")
P.append("S", enc(S))
P.append("V", enc(V))
P.append("t", enc(t))
P.append("i", LE32(i))
ds = P.challenge_scalar("ds")
dv = P.challenge_scalar("dv")
t_child = P.challenge_scalar("t")
```

Return the corresponding child type:

```
SpendKey(s, v, t) -> SpendKey(s + ds, v + dv, t_child)
ViewKey(S, v, t)  -> ViewKey(S + ds*G, v + dv, t_child)
RecvKey(S, V, t)  -> RecvKey(S + ds*G, V + dv*G, t_child)
```

`ds`, `dv`, and `t_child` may be zero. The resulting spending and viewing keys
must still be valid: `S + ds*G` and `V + dv*G` MUST both be nonidentity.
Equivalently, any available child secret scalar MUST be nonzero.
If either result is invalid, derivation MUST return an error for that index.
It MUST NOT retry, increment the index, or alter the transcript.

For every successful normal derivation, conversion commutes with derivation:

```
view(derive(spend, i)) = derive(view(spend), i)
recv(derive(view, i))  = derive(recv(view), i)
```

Converting these equal children to either address type also gives equal results.
All three parent types can detect either invalid child public point and MUST
agree on whether a normal derivation succeeds.

## Hardened derivation

Only a Spend Key `(s, v, t)` can derive a hardened child. Both secret scalars are
committed, including the secret `v`, not its public point `V`:

```
P = Transcript("FlameKD.hardened")
P.append("s", enc(s))
P.append("v", enc(v))
P.append("t", enc(t))
P.append("i", LE32(i))
ds = P.challenge_scalar("ds")
dv = P.challenge_scalar("dv")
t_child = P.challenge_scalar("t")
return SpendKey(s + ds, v + dv, t_child)
```

If either child secret is zero, derivation MUST return an error for that index,
without retry or index increment. A successful hardened child can subsequently
be converted to its View Key, Recv Key, and addresses.

## Compromise boundaries

All extended keys contain account-linking material and SHOULD be shared only
with parties authorized for their stated capabilities. Neither the Receiving
nor Tracking Address tuple encodes its derivation index or `t`. This does not
promise anonymity against transaction metadata or other external information.

A parent Recv Key can calculate normal-child `ds` and `dv`. Consequently:

- A disclosed normal child viewing scalar reveals parent `v = v_child - dv`.
- A disclosed normal child spending scalar reveals parent `s = s_child - ds`.
- Both disclosures, even from different normal descendants, reveal the parent
  Spend Key. A parent View Key plus a child spending scalar also suffices.

The same equations apply along a known entirely normal path by accumulating
adjustments. Hardened derivation requires both parent secret scalars: recovering
only `s`, while knowing `S`, `V`, and `t`, does not enable hardened derivation.
Use hardened account boundaries when independently delegated subtrees must not
expose their ancestors through these normal-child disclosure relationships.

## Raw test vectors

These vectors use a binary seed of 64 zero bytes. This is public test material,
not a seed to use for funds. Every value below is raw hexadecimal, split at
56-byte boundaries; concatenate the lines without whitespace. Paths are
descriptive only: `m/0'` uses index `0x80000000`, and `m/0'/16909060` then uses
normal index `0x01020304` (encoded `04 03 02 01`). Corresponding human-readable
vectors are in [Addresses](address.md#test-vectors).

### m

Spend Key (`enc(s) ++ enc(v) ++ enc(t)`):

```
46951d340addc57c3b515cb5094f4b457938ec9988e90bc9df6875e8e47fad0752f6e47e638ec54019184d4538fc88fe423804876d891a16
b2a80ae48866f94f9dd6e797c3403066188aa750498dbdb2dde038583815478ee41eb5d43f8f85a083f67aa3d6885ee18cf0c07ede137131
af4595daf9fb6200b570c990711e940ad382af202ddca91c3cb3d0b96eff42382526b11d3ae026cfb427ea0816ac0585860fda2ab25b2f25
```

View Key (`enc(S) ++ enc(v) ++ enc(t)`):

```
f474d3d8e4bfed667d3b7a7e6f7a9346fb7e894fee10dee0cffb09ab9e7416e02da1954bff2f456932baad5839897fc0d86c574d9141567b
b2a80ae48866f94f9dd6e797c3403066188aa750498dbdb2dde038583815478ee41eb5d43f8f85a083f67aa3d6885ee18cf0c07ede137131
af4595daf9fb6200b570c990711e940ad382af202ddca91c3cb3d0b96eff42382526b11d3ae026cfb427ea0816ac0585860fda2ab25b2f25
```

Recv Key (`enc(S) ++ enc(V) ++ enc(t)`):

```
f474d3d8e4bfed667d3b7a7e6f7a9346fb7e894fee10dee0cffb09ab9e7416e02da1954bff2f456932baad5839897fc0d86c574d9141567b
a2152af6d009980882a949951d53053b62746025031042fd5e9caf5e6fcc8396599ef8d764c3852d862a34499db5bc434aaad8d85bf7e968
af4595daf9fb6200b570c990711e940ad382af202ddca91c3cb3d0b96eff42382526b11d3ae026cfb427ea0816ac0585860fda2ab25b2f25
```

Receiving Address (`enc(S) ++ enc(V)`):

```
f474d3d8e4bfed667d3b7a7e6f7a9346fb7e894fee10dee0cffb09ab9e7416e02da1954bff2f456932baad5839897fc0d86c574d9141567b
a2152af6d009980882a949951d53053b62746025031042fd5e9caf5e6fcc8396599ef8d764c3852d862a34499db5bc434aaad8d85bf7e968
```

Tracking Address (`enc(S)`):

```
f474d3d8e4bfed667d3b7a7e6f7a9346fb7e894fee10dee0cffb09ab9e7416e02da1954bff2f456932baad5839897fc0d86c574d9141567b
```

### m/0

Spend Key (`enc(s) ++ enc(v) ++ enc(t)`):

```
cda2a6db6afd282bd2554dc3db82afeb5b1a66c3b151eb5d84b8911907acb72f9d1c74d14257a548e3da40b1f4722455f8674c75e4a38708
d758962c5378698ea47d3a4098212803ae8f3efc5bef6bfea48d47c4ecfbea3243b83c40472a1289475365bd8187a0727b6b030b86024308
b1a791216f96fb487d525ce6015256d36661661b9ae0397c3ded50acf7a396b98729f8fb7a22a2d5bc8af93d37ccd79bc48d60f03000e71b
```

View Key (`enc(S) ++ enc(v) ++ enc(t)`):

```
3cf54ac7f9f8df9523471f703de32f0fa2c22fb06824df5071cf6fbffeb35496dc39f4d81fa9be9241515e649d5ef1c91bc9c42cb77ed880
d758962c5378698ea47d3a4098212803ae8f3efc5bef6bfea48d47c4ecfbea3243b83c40472a1289475365bd8187a0727b6b030b86024308
b1a791216f96fb487d525ce6015256d36661661b9ae0397c3ded50acf7a396b98729f8fb7a22a2d5bc8af93d37ccd79bc48d60f03000e71b
```

Recv Key (`enc(S) ++ enc(V) ++ enc(t)`):

```
3cf54ac7f9f8df9523471f703de32f0fa2c22fb06824df5071cf6fbffeb35496dc39f4d81fa9be9241515e649d5ef1c91bc9c42cb77ed880
b65bfddf13bbaa243c0db81b91cfc7a29382e4469234de070137b3d7bac920ce9cdc427a9f1443287aca6eabf6880ffaa8f5e1f158967748
b1a791216f96fb487d525ce6015256d36661661b9ae0397c3ded50acf7a396b98729f8fb7a22a2d5bc8af93d37ccd79bc48d60f03000e71b
```

Receiving Address (`enc(S) ++ enc(V)`):

```
3cf54ac7f9f8df9523471f703de32f0fa2c22fb06824df5071cf6fbffeb35496dc39f4d81fa9be9241515e649d5ef1c91bc9c42cb77ed880
b65bfddf13bbaa243c0db81b91cfc7a29382e4469234de070137b3d7bac920ce9cdc427a9f1443287aca6eabf6880ffaa8f5e1f158967748
```

Tracking Address (`enc(S)`):

```
3cf54ac7f9f8df9523471f703de32f0fa2c22fb06824df5071cf6fbffeb35496dc39f4d81fa9be9241515e649d5ef1c91bc9c42cb77ed880
```

### m/0'

Spend Key (`enc(s) ++ enc(v) ++ enc(t)`):

```
d5849b5e6245f2289378a756c3a80e68f05c2d0138d80b97a102ce6a03417ba3e96f5161ce769ee3e522849a4c877c38fa5cd71b6e42021f
2a42b5385915b040bca301dc05f5368f6c8437bb289b72cb827a0f0eecf4b34a5c20e52fd595cc588e6ddf5d110b14b0aeaa629088dc1b34
5311f0484f5bb0b3e8ad69cbbad42c50dd7cc48db62c64f12bdddd64ff519061eeabb7b8d32245cc52955ad16d35b767abecf1bd34156a1d
```

View Key (`enc(S) ++ enc(v) ++ enc(t)`):

```
fe7744bcdc23ca2d9bc07001636ddb96dc0cfed660501a4df7408b93c17b96e6b898b2936d96e0c2c3eb5c6499199e03d35045a19784db98
2a42b5385915b040bca301dc05f5368f6c8437bb289b72cb827a0f0eecf4b34a5c20e52fd595cc588e6ddf5d110b14b0aeaa629088dc1b34
5311f0484f5bb0b3e8ad69cbbad42c50dd7cc48db62c64f12bdddd64ff519061eeabb7b8d32245cc52955ad16d35b767abecf1bd34156a1d
```

Recv Key (`enc(S) ++ enc(V) ++ enc(t)`):

```
fe7744bcdc23ca2d9bc07001636ddb96dc0cfed660501a4df7408b93c17b96e6b898b2936d96e0c2c3eb5c6499199e03d35045a19784db98
0a3252d4531d80e663db7bcb9f409d0d15ec86c8423267dd86558577d139584aaab546dae3fd6df090c6ccb829f2bf903c5fc81fca48414c
5311f0484f5bb0b3e8ad69cbbad42c50dd7cc48db62c64f12bdddd64ff519061eeabb7b8d32245cc52955ad16d35b767abecf1bd34156a1d
```

Receiving Address (`enc(S) ++ enc(V)`):

```
fe7744bcdc23ca2d9bc07001636ddb96dc0cfed660501a4df7408b93c17b96e6b898b2936d96e0c2c3eb5c6499199e03d35045a19784db98
0a3252d4531d80e663db7bcb9f409d0d15ec86c8423267dd86558577d139584aaab546dae3fd6df090c6ccb829f2bf903c5fc81fca48414c
```

Tracking Address (`enc(S)`):

```
fe7744bcdc23ca2d9bc07001636ddb96dc0cfed660501a4df7408b93c17b96e6b898b2936d96e0c2c3eb5c6499199e03d35045a19784db98
```

### m/0'/16909060

Spend Key (`enc(s) ++ enc(v) ++ enc(t)`):

```
9344faddcae25a0d544462e28353a7e998f8764ddad81518c8eba6a02f1c0130fbdf6b154cd2d5e82adfddaac0cbc930009eb7c649580925
924c4833e267a67995e577b145a8b7b63adb9c6bcbb2a910c82d01221133282f4474f79713cb22cf9c91bec7ca3e69e93e6fa176d81a7d3e
c8bd41b2e3bf7497afc3f1ad8e7811e0b261a53f7e92526fc30da638d5c85c611737310dabbcdd509bd830fcda55a83f104b4fcdb3e64b17
```

View Key (`enc(S) ++ enc(v) ++ enc(t)`):

```
4a345693877527f17f951f6eb4e33390be88bdce74bc8b234b82cca4fff999025495504d2fba7223c4b3933bf3c7e54c119eddb3ce1f0ad9
924c4833e267a67995e577b145a8b7b63adb9c6bcbb2a910c82d01221133282f4474f79713cb22cf9c91bec7ca3e69e93e6fa176d81a7d3e
c8bd41b2e3bf7497afc3f1ad8e7811e0b261a53f7e92526fc30da638d5c85c611737310dabbcdd509bd830fcda55a83f104b4fcdb3e64b17
```

Recv Key (`enc(S) ++ enc(V) ++ enc(t)`):

```
4a345693877527f17f951f6eb4e33390be88bdce74bc8b234b82cca4fff999025495504d2fba7223c4b3933bf3c7e54c119eddb3ce1f0ad9
f0a75058334b2f07121f5816b7af91dc143253b2b311bd07755b2d91382a6e96e6340598b2f8420e7f639e42e576f6b6a723dff215191e46
c8bd41b2e3bf7497afc3f1ad8e7811e0b261a53f7e92526fc30da638d5c85c611737310dabbcdd509bd830fcda55a83f104b4fcdb3e64b17
```

Receiving Address (`enc(S) ++ enc(V)`):

```
4a345693877527f17f951f6eb4e33390be88bdce74bc8b234b82cca4fff999025495504d2fba7223c4b3933bf3c7e54c119eddb3ce1f0ad9
f0a75058334b2f07121f5816b7af91dc143253b2b311bd07755b2d91382a6e96e6340598b2f8420e7f639e42e576f6b6a723dff215191e46
```

Tracking Address (`enc(S)`):

```
4a345693877527f17f951f6eb4e33390be88bdce74bc8b234b82cca4fff999025495504d2fba7223c4b3933bf3c7e54c119eddb3ce1f0ad9
```

### BIP 39 compatibility

The English mnemonic `abandon` repeated eleven times followed by `about`, with
passphrase `TREZOR`, MUST produce the following 64-byte intermediate seed:

```
c55257c360c07c72029aebc1b53c05ed0362ada38ead3e3e9efa3708e5349553
1f09a6987599d18264c1e1c92f2cf141630c7a3c4ab7c81b2f001698e7463b04
```

Concatenate these hex lines. This is the BIP 39 reference vector, not the
all-zero seed used for the FlameKD vectors above.
