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
label. Every label in this specification is an exact, case-sensitive ASCII byte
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
362e1e12952ddecf7521a4de349cdf8e7bd217a0513693ab85a0d554be3df0e8012f041905d95f36d7dd1a7faba1e6144bb7e515f33ecb1e
11f813c5160215184e9a3039a6f253136c6565ba171679fdb4ef2226564d03520d93aad9cc8a8315ed6e3f80642e0bc7520bebc54bf8f703
bac5dda3d8949d6b7a3c34c51f24179b8080fbfab80e1021a33b8879754c03be4133f27bb55da4cdb8afecc5d55852dae65e6ae2a6a22b2b
```

View Key (`enc(S) ++ enc(v) ++ enc(t)`):

```
680ddee59716eee3eaf6de50dae1b01e8ac49a22fb23eca47322d96e6110bc1796cdaf7458960c5549597591d97dcc488eff1c4c6ab01bfd
11f813c5160215184e9a3039a6f253136c6565ba171679fdb4ef2226564d03520d93aad9cc8a8315ed6e3f80642e0bc7520bebc54bf8f703
bac5dda3d8949d6b7a3c34c51f24179b8080fbfab80e1021a33b8879754c03be4133f27bb55da4cdb8afecc5d55852dae65e6ae2a6a22b2b
```

Recv Key (`enc(S) ++ enc(V) ++ enc(t)`):

```
680ddee59716eee3eaf6de50dae1b01e8ac49a22fb23eca47322d96e6110bc1796cdaf7458960c5549597591d97dcc488eff1c4c6ab01bfd
72b31babb8f985daa19822d91f8eac040cf7d090c7c7c4682893ae0d6e5eb74f78572e3d9f21fe6a6581034ee24ee483b0f791ae733b5767
bac5dda3d8949d6b7a3c34c51f24179b8080fbfab80e1021a33b8879754c03be4133f27bb55da4cdb8afecc5d55852dae65e6ae2a6a22b2b
```

Receiving Address (`enc(S) ++ enc(V)`):

```
680ddee59716eee3eaf6de50dae1b01e8ac49a22fb23eca47322d96e6110bc1796cdaf7458960c5549597591d97dcc488eff1c4c6ab01bfd
72b31babb8f985daa19822d91f8eac040cf7d090c7c7c4682893ae0d6e5eb74f78572e3d9f21fe6a6581034ee24ee483b0f791ae733b5767
```

Tracking Address (`enc(S)`):

```
680ddee59716eee3eaf6de50dae1b01e8ac49a22fb23eca47322d96e6110bc1796cdaf7458960c5549597591d97dcc488eff1c4c6ab01bfd
```

### m/0

Spend Key (`enc(s) ++ enc(v) ++ enc(t)`):

```
d77b7e36b10e17e14c017ea6263152039a206ccd541911cd755061e294f332c13789d67191f6cb3e067e0866b4b264af385793a59ed21f1d
4e5a42010a07d247ec68d98aa01afad88f8c85f28e98e4c63c12c81506e858f77bab315f979ba88b481e48c31a7c1d7b1ab153a36d8d4e1d
b36d231c45aef93437e83036976879d2843b5da32a5ad60319159a5ab0aeed156a51159078e67719d5f3fcfa1ba3e45956142cfe70137139
```

View Key (`enc(S) ++ enc(v) ++ enc(t)`):

```
3a021d295b0b1f1e752071e9df928576f854721cea588147d78b65fd0b3a14152ee534cc6fc475c9a0fa766ff8aec9061ae054f36c56dedc
4e5a42010a07d247ec68d98aa01afad88f8c85f28e98e4c63c12c81506e858f77bab315f979ba88b481e48c31a7c1d7b1ab153a36d8d4e1d
b36d231c45aef93437e83036976879d2843b5da32a5ad60319159a5ab0aeed156a51159078e67719d5f3fcfa1ba3e45956142cfe70137139
```

Recv Key (`enc(S) ++ enc(V) ++ enc(t)`):

```
3a021d295b0b1f1e752071e9df928576f854721cea588147d78b65fd0b3a14152ee534cc6fc475c9a0fa766ff8aec9061ae054f36c56dedc
d8c618a75bf39f791be051369b26e66e3d8da17e63c9a274aec44b4826fd98626cefcd426ae3b3c754654d09997880c4c26a93a8ad8d7877
b36d231c45aef93437e83036976879d2843b5da32a5ad60319159a5ab0aeed156a51159078e67719d5f3fcfa1ba3e45956142cfe70137139
```

Receiving Address (`enc(S) ++ enc(V)`):

```
3a021d295b0b1f1e752071e9df928576f854721cea588147d78b65fd0b3a14152ee534cc6fc475c9a0fa766ff8aec9061ae054f36c56dedc
d8c618a75bf39f791be051369b26e66e3d8da17e63c9a274aec44b4826fd98626cefcd426ae3b3c754654d09997880c4c26a93a8ad8d7877
```

Tracking Address (`enc(S)`):

```
3a021d295b0b1f1e752071e9df928576f854721cea588147d78b65fd0b3a14152ee534cc6fc475c9a0fa766ff8aec9061ae054f36c56dedc
```

### m/0'

Spend Key (`enc(s) ++ enc(v) ++ enc(t)`):

```
0822676f915e5b34092b4367f8d3530f699e69d283d3099426f19674a77452ec75232d190bbe7eaa6f1f34cba8ffcd3dfd7773295fdd5f32
57b758c25b122cbf75423f0968886652512e7afdca469d5411868f696a4a6da61f75bf6702bfd7eee208ecc63bb3b8a12b46353b8992b30a
377dd1297cdfe349e8feaa3dbffb3edee5a96576853e2ec0fb2e70e90e9847f9d1ad98e789ae7ab8998f61c9b92cd683d0e77bd4882bde32
```

View Key (`enc(S) ++ enc(v) ++ enc(t)`):

```
929f09c0d0de2f4c9aa85ee1c38259bfec29e94ac0ca99962f3d86240dbeaa40827e0cd1140f310799b128549941360a677fd0934634b57e
57b758c25b122cbf75423f0968886652512e7afdca469d5411868f696a4a6da61f75bf6702bfd7eee208ecc63bb3b8a12b46353b8992b30a
377dd1297cdfe349e8feaa3dbffb3edee5a96576853e2ec0fb2e70e90e9847f9d1ad98e789ae7ab8998f61c9b92cd683d0e77bd4882bde32
```

Recv Key (`enc(S) ++ enc(V) ++ enc(t)`):

```
929f09c0d0de2f4c9aa85ee1c38259bfec29e94ac0ca99962f3d86240dbeaa40827e0cd1140f310799b128549941360a677fd0934634b57e
d875c1b4a745310b2cba6346e12e72358b06a7e5e69d24bca820e70c4bdabade963b0f30bd280b85762f6f96715180fa9bdee1f3ecaebde9
377dd1297cdfe349e8feaa3dbffb3edee5a96576853e2ec0fb2e70e90e9847f9d1ad98e789ae7ab8998f61c9b92cd683d0e77bd4882bde32
```

Receiving Address (`enc(S) ++ enc(V)`):

```
929f09c0d0de2f4c9aa85ee1c38259bfec29e94ac0ca99962f3d86240dbeaa40827e0cd1140f310799b128549941360a677fd0934634b57e
d875c1b4a745310b2cba6346e12e72358b06a7e5e69d24bca820e70c4bdabade963b0f30bd280b85762f6f96715180fa9bdee1f3ecaebde9
```

Tracking Address (`enc(S)`):

```
929f09c0d0de2f4c9aa85ee1c38259bfec29e94ac0ca99962f3d86240dbeaa40827e0cd1140f310799b128549941360a677fd0934634b57e
```

### m/0'/16909060

Spend Key (`enc(s) ++ enc(v) ++ enc(t)`):

```
116cf0c135a095f6457bc7f468e5c288e75c7615ea2066472d61cf1517c8222550d45d12cbf564c4dee15af5b81160a38c705002a849120e
a14e016af637e34b7709e3c99e872d4c4b49894e14c666d09488eed0ded8e0e61af63aa47f24f7df4fe48769b5bbe5ea12a7422dfe148e22
1349a3337bad8e1261530b5405f9fa283de25724ea82d5b94cc859c33d9d94062bc7717778cda3885f626eb495cfebdbc6e7a4f4ab6fda01
```

View Key (`enc(S) ++ enc(v) ++ enc(t)`):

```
2222c815f7aeba567eb82d97b10a87efc975c58d05cea618da959a124ac57c7493cb59e24fcd54e61183db1ca7778cb995d48704edd36dd9
a14e016af637e34b7709e3c99e872d4c4b49894e14c666d09488eed0ded8e0e61af63aa47f24f7df4fe48769b5bbe5ea12a7422dfe148e22
1349a3337bad8e1261530b5405f9fa283de25724ea82d5b94cc859c33d9d94062bc7717778cda3885f626eb495cfebdbc6e7a4f4ab6fda01
```

Recv Key (`enc(S) ++ enc(V) ++ enc(t)`):

```
2222c815f7aeba567eb82d97b10a87efc975c58d05cea618da959a124ac57c7493cb59e24fcd54e61183db1ca7778cb995d48704edd36dd9
66e05f79e5e51cf0479d65aa8e07b03c775dfbaa0f98dfae877c8c2f80320e1d16ae875f4fab22f6e177288fcc61ada8ccbfa08a983c7cab
1349a3337bad8e1261530b5405f9fa283de25724ea82d5b94cc859c33d9d94062bc7717778cda3885f626eb495cfebdbc6e7a4f4ab6fda01
```

Receiving Address (`enc(S) ++ enc(V)`):

```
2222c815f7aeba567eb82d97b10a87efc975c58d05cea618da959a124ac57c7493cb59e24fcd54e61183db1ca7778cb995d48704edd36dd9
66e05f79e5e51cf0479d65aa8e07b03c775dfbaa0f98dfae877c8c2f80320e1d16ae875f4fab22f6e177288fcc61ada8ccbfa08a983c7cab
```

Tracking Address (`enc(S)`):

```
2222c815f7aeba567eb82d97b10a87efc975c58d05cea618da959a124ac57c7493cb59e24fcd54e61183db1ca7778cb995d48704edd36dd9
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
