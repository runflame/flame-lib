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
spend = spend1xchpuy549h0v7afp5n0rf8xl3eaay9aq2ymf82u95r24f03a7r5qztcyryzajhek6lw35lat58npgjahu52lx0ktrcglsy79zcpp2xzwngcrnfhj2vfkcet9hgt3v70aknhjyfjkf5p4yrvn4tvuez5rzhkku0uqvshqh36jp04u2jlc7upm43wa50vff8tt0g7rf3glystehqyql0atsrssyx3nhzrew4xq80jpx0e8hd2a5nxm3tlvch24s5k6ue0x4c4x5g4jk79xe3a
view = view1dqxaaevhzmhw86hkmegd4cdsr69vfx3zlv37efrnytvkucgshstednd0w3vfvrz4f9vhtywe0hxy3rhlr3xx4vqml5glsy79zcpp2xzwngcrnfhj2vfkcet9hgt3v70aknhjyfjkf5p4yrvn4tvuez5rzhkku0uqvshqh36jp04u2jlc7upm43wa50vff8tt0g7rf3glystehqyql0atsrssyx3nhzrew4xq80jpx0e8hd2a5nxm3tlvch24s5k6ue0x4c4x5g4jk6uqqh6
recv = recv1dqxaaevhzmhw86hkmegd4cdsr69vfx3zlv37efrnytvkucgshstednd0w3vfvrz4f9vhtywe0hxy3rhlr3xx4vqml4etxxathructk4pnq3dj8uw4szqea7sjrru03rg9zf6urtwt6m577zh9c7e7g07dfjczq6wuf8wfqas77g6uuem2anm43wa50vff8tt0g7rf3glystehqyql0atsrssyx3nhzrew4xq80jpx0e8hd2a5nxm3tlvch24s5k6ue0x4c4x5g4jkal4jw9
receiving = f1dqxaaevhzmhw86hkmegd4cdsr69vfx3zlv37efrnytvkucgshstednd0w3vfvrz4f9vhtywe0hxy3rhlr3xx4vqml55zzwr7e1w2e3h2aclxza4gvcytv3lr4vqsx005ysclrug6pgjwhq6mj7ka8hs4ew8k0jrln2vkqsxnhzfmjg8v8hjxh8xw6hvumvkcnr
tracking = f1dqxaaevhzmhw86hkmegd4cdsr69vfx3zlv37efrnytvkucgshstednd0w3vfvrz4f9vhtywe0hxy3rhlr3xx4vqml55zzwr7
```

### m/0

```text
spend = spend16aahud43pct7znqp06nzvv2jqwdzqmxd2sv3rnt42ps7998nxtqn0zwkwxgldje7qelqse45kfj27wzhjwjea5slr4895ssppgray3lvdrvc4gq6ltvglry9728f3exx8sfvs9gxapv0w7atx90e0xag3dypujxrrf7p67c6k9f6xmvdfcwmxmfrr3z6a7f5xl5rqd5hdpua9ppmtk3j5kkkqvv3txj6kzhw69t22y2eq78xwuvatululgd68eze2c2zelnszdcnjlgpkst
view = view18gpp622mpv03uafqw85aly59wmu9gusuafvgz37h3djl6ze6zs2jaef5e3hugawf5ra8vmlc4mysvxhq2nekc4k7m3895ssppgray3lvdrvc4gq6ltvglry9728f3exx8sfvs9gxapv0w7atx90e0xag3dypujxrrf7p67c6k9f6xmvdfcwmxmfrr3z6a7f5xl5rqd5hdpua9ppmtk3j5kkkqvv3txj6kzhw69t22y2eq78xwuvatululgd68eze2c2zelnszdcnjy5xdvu
recv = recv18gpp622mpv03uafqw85aly59wmu9gusuafvgz37h3djl6ze6zs2jaef5e3hugawf5ra8vmlc4mysvxhq2nekc4k7mnvvvx98t0ee77gmupgndxexuehrmrdp0e3ungn54mzykjpxlkvxym80e4px4canca2x2ngfn9ugp3xzd2f63tvd0pmmxmfrr3z6a7f5xl5rqd5hdpua9ppmtk3j5kkkqvv3txj6kzhw69t22y2eq78xwuvatululgd68eze2c2zelnszdcnjesxwwp
receiving = f18gpp622mpv03uafqw85aly59wmu9gusuafvgz37h3djl6ze6zs2jaef5e3hugawf5ra8vmlc4mysvxhq2nekc4k7mswgx773e1mrrp3f6m7w0hjxlq2ymfkfhxdc7cmgt7v0y6ya9wc395sfhanp3xem7dgf4w8v7823j56zve0zqvfsn2jw52mrtcwur8mv5t
tracking = f18gpp622mpv03uafqw85aly59wmu9gusuafvgz37h3djl6ze6zs2jaef5e3hugawf5ra8vmlc4mysvxhq2nekc4k7mswgx773
```

### m/0'

```text
spend = spend1pq3xwmu3tedngzftgdnl356npa5eu6wjs0fsn9px7xt8ffm52tk82gedry9mul42du0nfjagllxnmlthwv54lh2lxftmwkxztvfze0m4gglsj6ygvef9ztn6lh9yd825zxrg76t2ffk6v8m4hans907ham3q3mxx8wem3gftgc6nhzvjkv9rwlw3997dlc6farl250dllvldaedfv4mg203wcrajuu8fp6vy07w34kvw0zdw02ufnrmpexuje45r6rnhh4yg900rymwfx0l
view = view1j20snsxsmch5ex4gtmsu8qjehlkzn622cr9fn9308krzgrd74fqgylsv6y2q7vg8nxcjs4yegymq5eml6zf5vd940etmwkxztvfze0m4gglsj6ygvef9ztn6lh9yd825zxrg76t2ffk6v8m4hans907ham3q3mxx8wem3gftgc6nhzvjkv9rwlw3997dlc6farl250dllvldaedfv4mg203wcrajuu8fp6vy07w34kvw0zdw02ufnrmpexuje45r6rnhh4yg900ry8a0a3z
recv = recv1j20snsxsmch5ex4gtmsu8qjehlkzn622cr9fn9308krzgrd74fqgylsv6y2q7vg8nxcjs4yegymq5eml6zf5vd940mv8tsd55aznzzevhf35dcfwwg6ckp48uhnf6f9u4qswwrztm2ada93mpuct62qts4mz7mukw9gcp75mmmsl8m9whh5nwlw3997dlc6farl250dllvldaedfv4mg203wcrajuu8fp6vy07w34kvw0zdw02ufnrmpexuje45r6rnhh4yg900rynhlqyj
receiving = f1j20snsxsmch5ex4gtmsu8qjehlkzn622cr9fn9308krzgrd74fqgylsv6y2q7vg8nxcjs4yegymq5eml6zf5vd940ca3kk3ke1mp6urd98g5cskt96vdrwztnjxk9sdfl9u6wjf09gyrnscj76ht0fvwc0xz7jszu9wchkl9n32xq04x77u8e7et4aay3ffwv7
tracking = f1j20snsxsmch5ex4gtmsu8qjehlkzn622cr9fn9308krzgrd74fqgylsv6y2q7vg8nxcjs4yegymq5eml6zf5vd940ca3kk3k
```

### m/0'/16909060

```text
spend = spend1z9k0psf45z2lv3tmcl6x3ewz3rn4cas4agsxv3edv883297gygj4p4zazt9l2exymms44adcz9s28rrs2qp2sjgjp6s5uqt27cm7xjmhp83un85894xykjvffc2vveksjjywa5x7mrswvxhk82j87f8hma87fpmfkka7t6sj5apzmls53c3pxjdrxda6mrsjv9fsk4q9l8azs00z2ujw4qk4h9xvskwr8kwegp3tcachw7xd5wy97cnwkj2ul67mcmn6fa9tdldqzvtk4tn
view = view1yg3vs90h46a9vl4c9ktmzz58alyht3vdqh82vxx6jkdpyjk9036f8j6euf8u648xzxpak898w7xtn9w5suzwm5mdmxs5uqt27cm7xjmhp83un85894xykjvffc2vveksjjywa5x7mrswvxhk82j87f8hma87fpmfkka7t6sj5apzmls53c3pxjdrxda6mrsjv9fsk4q9l8azs00z2ujw4qk4h9xvskwr8kwegp3tcachw7xd5wy97cnwkj2ul67mcmn6fa9tdldqz7p8mr7
recv = recv1yg3vs90h46a9vl4c9ktmzz58alyht3vdqh82vxx6jkdpyjk9036f8j6euf8u648xzxpak898w7xtn9w5suzwm5mdm9nwqhmeuhj3euz8n4j64rs8kq78wh0m4g8e3hawsa7gctuqxg8p694wsa05l2ez7mshw2y0e3s6m2xvh7sg4xpu0j43xjdrxda6mrsjv9fsk4q9l8azs00z2ujw4qk4h9xvskwr8kwegp3tcachw7xd5wy97cnwkj2ul67mcmn6fa9tdldqz6s8xlh
receiving = f1yg3vs90h46a9vl4c9ktmzz58alyht3vdqh82vxx6jkdpyjk9036f8j6euf8u648xzxpak898w7xtn9w5suzwm5mdmysk337ce1vms97709u5w0q3uavk4gupas83m4m7a2p7vdlt580jxzlqpjpcw3dt58ta86kghku9mj3r7vvxk63n9l5z9fs0ru4vh7lkxs
tracking = f1yg3vs90h46a9vl4c9ktmzz58alyht3vdqh82vxx6jkdpyjk9036f8j6euf8u648xzxpak898w7xtn9w5suzwm5mdmysk337c
```

### Root with testnet HRPs

These encode the same raw root tuple with testnet prefixes to test formatting
and network rejection; they do not derive the standard testnet wallet branch.

```text
spend = testspend1xchpuy549h0v7afp5n0rf8xl3eaay9aq2ymf82u95r24f03a7r5qztcyryzajhek6lw35lat58npgjahu52lx0ktrcglsy79zcpp2xzwngcrnfhj2vfkcet9hgt3v70aknhjyfjkf5p4yrvn4tvuez5rzhkku0uqvshqh36jp04u2jlc7upm43wa50vff8tt0g7rf3glystehqyql0atsrssyx3nhzrew4xq80jpx0e8hd2a5nxm3tlvch24s5k6ue0x4c4x5g4jkd02q6k
view = testview1dqxaaevhzmhw86hkmegd4cdsr69vfx3zlv37efrnytvkucgshstednd0w3vfvrz4f9vhtywe0hxy3rhlr3xx4vqml5glsy79zcpp2xzwngcrnfhj2vfkcet9hgt3v70aknhjyfjkf5p4yrvn4tvuez5rzhkku0uqvshqh36jp04u2jlc7upm43wa50vff8tt0g7rf3glystehqyql0atsrssyx3nhzrew4xq80jpx0e8hd2a5nxm3tlvch24s5k6ue0x4c4x5g4jkgrwzvx
recv = testrecv1dqxaaevhzmhw86hkmegd4cdsr69vfx3zlv37efrnytvkucgshstednd0w3vfvrz4f9vhtywe0hxy3rhlr3xx4vqml4etxxathructk4pnq3dj8uw4szqea7sjrru03rg9zf6urtwt6m577zh9c7e7g07dfjczq6wuf8wfqas77g6uuem2anm43wa50vff8tt0g7rf3glystehqyql0atsrssyx3nhzrew4xq80jpx0e8hd2a5nxm3tlvch24s5k6ue0x4c4x5g4jk0qms4e
receiving = t1dqxaaevhzmhw86hkmegd4cdsr69vfx3zlv37efrnytvkucgshstednd0w3vfvrz4f9vhtywe0hxy3rhlr3xx4vqml57rl9sti1w2e3h2aclxza4gvcytv3lr4vqsx005ysclrug6pgjwhq6mj7ka8hs4ew8k0jrln2vkqsxnhzfmjg8v8hjxh8xw6hvupld3vd
tracking = t1dqxaaevhzmhw86hkmegd4cdsr69vfx3zlv37efrnytvkucgshstednd0w3vfvrz4f9vhtywe0hxy3rhlr3xx4vqml57rl9st
```

