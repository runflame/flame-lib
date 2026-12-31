# Address formats

This document specifies Flame's human-readable actor, key and payment-address
formats. [Bech32f](bech32f.md) specifies the text codec;
[FlameKD](flamekd.md) specifies key derivation and raw cryptographic tuples.

The words MUST, MUST NOT, SHOULD and MAY specify implementation requirements.

All components use Bech32f's encoding, checksum, case and padding rules. Decoders
MUST enforce the expected type, selected network's HRPs and exact lengths from
the tables below.

## Keys and payment addresses

Encode the raw tuple defined in [FlameKD's key types](flamekd.md#key-types-and-capabilities).
After text decoding, validate it using FlameKD's
[scalar and point rules](flamekd.md#group-and-representations).
Network-specific derivation follows its
[standard wallet paths](flamekd.md#standard-wallet-derivation-paths).

| Type | Mainnet HRP | Testnet HRP | Bytes | Payload symbols | Total characters: mainnet / testnet |
| --- | --- | --- | --- | --- | --- |
| Spend Key | `spend` | `testspend` | 168 | 269 | 281 / 285 |
| View Key | `view` | `testview` | 168 | 269 | 280 / 284 |
| Recv Key | `recv` | `testrecv` | 168 | 269 | 280 / 284 |
| Tracking Address | `f` | `t` | 56 | 90 | 98 / 98 |
| Encryption public key component | `e` | `i` | 56 | 90 | 98 / 98 |
| Receiving Address | `f` + `e` | `t` + `i` | 56 + 56 | 90 + 90 | 196 / 196 |

A Tracking Address encodes the spending public key `S`. A Receiving Address
concatenates that complete Tracking Address with the separately encoded
encryption public key `V`, without a separator or an outer checksum:

```text
mainnet: receiving = Bech32f("f", S) ++ Bech32f("e", V)
testnet: receiving = Bech32f("t", S) ++ Bech32f("i", V)
```

Each component has its own prefix, padding and checksum. On either network,
split at exactly 98 characters, then decode both components for the selected
network. The entire Receiving Address MUST be uniformly lowercase or
uppercase; mixed case between components is also invalid. Encoders emit
lowercase. The raw Receiving Address remains `S || V` as defined in FlameKD.

The literal first component can be compared with the Tracking Address shown by
an explorer. This identifies `S`, but does not authenticate the encryption key
`V`; checksums detect errors, not malicious replacement.

## Actor addresses

Actor identity and invocation rules are specified in [Actors](flamevm.md#actors);
binary routing operands are defined in
[Cell-based encoding](encoding.md#actor-addresses-state-and-messages).

### Human-readable actor identifiers

ActorIDs use [Bech32f](bech32f.md) with these network-specific prefixes:

| Mainnet HRP | Testnet HRP | Bytes | Payload symbols | Total characters: mainnet / testnet |
| --- | --- | --- | --- | --- |
| `a` | `ta` | 32 | 52 | 60 / 61 |

Encode only the 32 raw ActorID bytes in their existing order, without routing
tags, length prefixes or invocation attachments. The network prefix does not
change the ID. Any 32-byte value is valid for formatting, with no scalar or
curve-point validation; actor existence is checked separately. Other prefixes
MUST NOT be accepted as actor prefixes.

This formatting vector uses the bytes `00` through `1f`, without claiming an
existing actor:

```text
actor_id = 000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f
mainnet = a1qqqsyqcyq5rqwzqfpg9scrgwpugpzysnzs23v9ccrydpk8qarc0s4qftyf
testnet = ta1qqqsyqcyq5rqwzqfpg9scrgwpugpzysnzs23v9ccrydpk8qarc0sqnka26
```

## Test vectors

These vectors repeat [FlameKD's raw vectors](flamekd.md#raw-test-vectors) as
Bech32f strings. The seed is 64 zero bytes: public test material, **never use it
for funds**. All four path groups below use mainnet HRPs. Paths are descriptive
derivation tests, not the standard wallet account paths. `m/0'` uses
`0x80000000`; its child `16909060` uses `0x01020304` (LE bytes
`04 03 02 01`).

`spend`, `view` and `recv` are extended keys; `receiving` and `tracking`
are their derived payment addresses. Each value is one unbroken ASCII string.

### m

```text
spend = spend1g6236dq2mhzhcw63tj6sjn6tg4un3mye3r5shjwldp673erl45r49ahy0e3ca32qryvy63fcljy0us3cqjrkmzg6z6e2szhy3pn0jnua6mne0s6qxpnp3z482pycm0djmhsrskpcz4rcaeq7kh2rlru95zplv74r66y9acvv7rq8ahsnwyc673v4mtulkcsqk4cvnyr3r62q45uz4uszmh9frs7t859edml5ywp9y6c36whqym8mgfl2pqt2cpv9sc8a524jtvhj2hax3mf
view = view1736d8k8yhlkkvlfm0flx775ngmahaz20acgdacx0lvy6h8n5zmszmgv4f0lj73tfx2a26kpe39lupkrv2axezs2k0we2szhy3pn0jnua6mne0s6qxpnp3z482pycm0djmhsrskpcz4rcaeq7kh2rlru95zplv74r66y9acvv7rq8ahsnwyc673v4mtulkcsqk4cvnyr3r62q45uz4uszmh9frs7t859edml5ywp9y6c36whqym8mgfl2pqt2cpv9sc8a524jtvhj22c6w8s
recv = recv1736d8k8yhlkkvlfm0flx775ngmahaz20acgdacx0lvy6h8n5zmszmgv4f0lj73tfx2a26kpe39lupkrv2axezs2k0w3p22hk6qyeszyz49ye282nq5akyarqy5p3qshat6w27hn0ejpevkv7lrtkfsu99krz5dzfnk6mcs624tvdsklha95273v4mtulkcsqk4cvnyr3r62q45uz4uszmh9frs7t859edml5ywp9y6c36whqym8mgfl2pqt2cpv9sc8a524jtvhj2ntef0c
receiving = f1736d8k8yhlkkvlfm0flx775ngmahaz20acgdacx0lvy6h8n5zmszmgv4f0lj73tfx2a26kpe39lupkrv2axezs2k0v8nlzf8e15g2j4akspxvq3q4ffx2365c98d38gcp9qvgy9l27njh4um7vswt9n8hc6ajv8pfdsc4rgjvakk7yxj42mrv9halfdqyqf5jp
tracking = f1736d8k8yhlkkvlfm0flx775ngmahaz20acgdacx0lvy6h8n5zmszmgv4f0lj73tfx2a26kpe39lupkrv2axezs2k0v8nlzf8
```

### m/0

```text
spend = spend1ek32dkm2l55zh5j4fhpahq40add35ekrk9g7khvyhzg3jpavkuhe68r569p90f2gu0dypv05wgj9t7r8f367fgu8prt4393v2duxnr4y05aypxpp9qp6are7l3d776l75jx5038vl04rysac83qyw2sj39r4xedasxr6qunmdvpshpszgvytrfu3y9hed76g04f9eesp2ftdxenpvcde4cpe0s77659v773edwv898u0k73z5t2mezhe85mue4umcjxkpupsqrn3kc9h05d
view = view18n6543lelr0e2g68racrmce0p73vytasdqjd75r3eahmll4n2jtdcw05mq06n05jg9g4ueyatmcujx7fcsktwlkcsrt4393v2duxnr4y05aypxpp9qp6are7l3d776l75jx5038vl04rysac83qyw2sj39r4xedasxr6qunmdvpshpszgvytrfu3y9hed76g04f9eesp2ftdxenpvcde4cpe0s77659v773edwv898u0k73z5t2mezhe85mue4umcjxkpupsqrn3kksmdpt
recv = recv18n6543lelr0e2g68racrmce0p73vytasdqjd75r3eahmll4n2jtdcw05mq06n05jg9g4ueyatmcujx7fcsktwlkcszm9hlwlzwa65fpupkuphyw0c73f8qhyg6frfhs8qymm84a6eysva8xugfaf79zr9pav5m4t76yql74g7hslzkykwaytrfu3y9hed76g04f9eesp2ftdxenpvcde4cpe0s77659v773edwv898u0k73z5t2mezhe85mue4umcjxkpupsqrn3kadwl3d
receiving = f18n6543lelr0e2g68racrmce0p73vytasdqjd75r3eahmll4n2jtdcw05mq06n05jg9g4ueyatmcujx7fcsktwlkcsq9uqnpqe1kedlmhcnhw4zg0qdhqdern7852fc9ezxjg6dupcpx7ea0wkfyr8fehzz0203gseg0t9xa2lk3q8l4284u8c439nhfqlfqyyq
tracking = f18n6543lelr0e2g68racrmce0p73vytasdqjd75r3eahmll4n2jtdcw05mq06n05jg9g4ueyatmcujx7fcsktwlkcsq9uqnpq
```

### m/0'

```text
spend = spend16kzfkhnzghez3ymc5atv82qwdrc9ctgp8rvqh9apqt8x5q6p0w37jm63v888d8hru53gfxjvsa7r37ju6udkusszru4y9dfcty2mqs9u5vqacp04x68kepphhv5fkuktsfaq7rhv7je55hpqu5hat9wvtz8xmh6azy93fv9w4f3fpzxurv69xy0sfp84hv9nazkknja66sk9phtucjxmvtry7y4amhtylageqc0w4wmm35ezghx9992669kntdm840k0r0f5z44p6kwjwl4
view = view1lem5f0xuy09zmx7qwqqkxmwmjmwqelkkvpgp5n0hgz9e8stmjmnt3x9jjdkedcxzc044ceyerx0q856sgkse0pxmnq4y9dfcty2mqs9u5vqacp04x68kepphhv5fkuktsfaq7rhv7je55hpqu5hat9wvtz8xmh6azy93fv9w4f3fpzxurv69xy0sfp84hv9nazkknja66sk9phtucjxmvtry7y4amhtylageqc0w4wmm35ezghx9992669kntdm840k0r0f5z44p6kym207
recv = recv1lem5f0xuy09zmx7qwqqkxmwmjmwqelkkvpgp5n0hgz9e8stmjmnt3x9jjdkedcxzc044ceyerx0q856sgkse0pxmnq9ry5k52vwcpenrmdauh86qn5x3tmyxepprye7ase2c2a7389vy4244gmdw8ltd7zgvdn9c98etlyputlypljjgg9x9xy0sfp84hv9nazkknja66sk9phtucjxmvtry7y4amhtylageqc0w4wmm35ezghx9992669kntdm840k0r0f5z44p6e74xun
receiving = f1lem5f0xuy09zmx7qwqqkxmwmjmwqelkkvpgp5n0hgz9e8stmjmnt3x9jjdkedcxzc044ceyerx0q856sgkse0pxmnqmh2lwhe1pge994znrkqwvc7m009e7syap527epkgggex0hvx2kzh05fetp924d2xmt3l6m0sjrrvewpf72leq0zleq0u5jzpfs0srg79
tracking = f1lem5f0xuy09zmx7qwqqkxmwmjmwqelkkvpgp5n0hgz9e8stmjmnt3x9jjdkedcxzc044ceyerx0q856sgkse0pxmnqmh2lwh
```

### m/0'/16909060

```text
spend = spend1jdz04hw2ufdq64zyvt3gx5a8axv0sajdmtvp2xxgawn2qtcuqyc0hhmtz4xd940g9t0am2kqe0ynqqy7klryjkqfykfycjpnufn6v7v4u4mmz3dgk7mr4kuud09m92gseqkszgs3xv5z73r577t38jeze7wfr0k8eglxn6f7d7shdkq605lv302pkt3m7ayh4lplrtvw0qg7pvnp55lhayjjdlpsmf3c6hy9ccghxucsm2aum4gfhkpslnd9t2plzp95lndnue93w7j4uzh
view = view1fg69dyu8w5nlzlu4rahtfcenjzlg30wwwj7gkg6tstx2fllenyp9f92sf5hm5u3rcjeexwlnclj5cyv7mkeuu8c2mxfycjpnufn6v7v4u4mmz3dgk7mr4kuud09m92gseqkszgs3xv5z73r577t38jeze7wfr0k8eglxn6f7d7shdkq605lv302pkt3m7ayh4lplrtvw0qg7pvnp55lhayjjdlpsmf3c6hy9ccghxucsm2aum4gfhkpslnd9t2plzp95lndnue93wuyg2uh
recv = recv1fg69dyu8w5nlzlu4rahtfcenjzlg30wwwj7gkg6tstx2fllenyp9f92sf5hm5u3rcjeexwlnclj5cyv7mkeuu8c2m8c2w5zcxd9j7pcjravpdda0j8wpgvjnk2e3r0g8w4djmyfc9fhfde35qkvt97zzpelk88jzu4m0dd48y00ly9gererv302pkt3m7ayh4lplrtvw0qg7pvnp55lhayjjdlpsmf3c6hy9ccghxucsm2aum4gfhkpslnd9t2plzp95lndnue93wqnk9vp
receiving = f1fg69dyu8w5nlzlu4rahtfcenjzlg30wwwj7gkg6tstx2fllenyp9f92sf5hm5u3rcjeexwlnclj5cyv7mkeuu8c2mymny8dme17zn4qkpnfvhswysltqtt0tu3ms2ry5ajkvgm6pm4tvkezwp2d6twvdq9nze0sssw0a3eush9wmmtdfermlep2xg7gc4jphsl
tracking = f1fg69dyu8w5nlzlu4rahtfcenjzlg30wwwj7gkg6tstx2fllenyp9f92sf5hm5u3rcjeexwlnclj5cyv7mkeuu8c2mymny8dm
```

### Root with testnet HRPs

These encode the same raw root tuple with testnet prefixes to test formatting
and network rejection; they do not derive the standard testnet wallet branch.

```text
spend = testspend1g6236dq2mhzhcw63tj6sjn6tg4un3mye3r5shjwldp673erl45r49ahy0e3ca32qryvy63fcljy0us3cqjrkmzg6z6e2szhy3pn0jnua6mne0s6qxpnp3z482pycm0djmhsrskpcz4rcaeq7kh2rlru95zplv74r66y9acvv7rq8ahsnwyc673v4mtulkcsqk4cvnyr3r62q45uz4uszmh9frs7t859edml5ywp9y6c36whqym8mgfl2pqt2cpv9sc8a524jtvhj2yh2gsz
view = testview1736d8k8yhlkkvlfm0flx775ngmahaz20acgdacx0lvy6h8n5zmszmgv4f0lj73tfx2a26kpe39lupkrv2axezs2k0we2szhy3pn0jnua6mne0s6qxpnp3z482pycm0djmhsrskpcz4rcaeq7kh2rlru95zplv74r66y9acvv7rq8ahsnwyc673v4mtulkcsqk4cvnyr3r62q45uz4uszmh9frs7t859edml5ywp9y6c36whqym8mgfl2pqt2cpv9sc8a524jtvhj2c85vuv
recv = testrecv1736d8k8yhlkkvlfm0flx775ngmahaz20acgdacx0lvy6h8n5zmszmgv4f0lj73tfx2a26kpe39lupkrv2axezs2k0w3p22hk6qyeszyz49ye282nq5akyarqy5p3qshat6w27hn0ejpevkv7lrtkfsu99krz5dzfnk6mcs624tvdsklha95273v4mtulkcsqk4cvnyr3r62q45uz4uszmh9frs7t859edml5ywp9y6c36whqym8mgfl2pqt2cpv9sc8a524jtvhj2p5ht5y
receiving = t1736d8k8yhlkkvlfm0flx775ngmahaz20acgdacx0lvy6h8n5zmszmgv4f0lj73tfx2a26kpe39lupkrv2axezs2k0vdjzf6ji15g2j4akspxvq3q4ffx2365c98d38gcp9qvgy9l27njh4um7vswt9n8hc6ajv8pfdsc4rgjvakk7yxj42mrv9halfdq7njad0
tracking = t1736d8k8yhlkkvlfm0flx775ngmahaz20acgdacx0lvy6h8n5zmszmgv4f0lj73tfx2a26kpe39lupkrv2axezs2k0vdjzf6j
```

