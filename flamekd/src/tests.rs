use super::*;

fn root() -> SpendKey {
    SpendKey::from_seed(&[0x42; 64]).unwrap()
}

#[test]
fn bip39_seed_matches_bitcoin_and_normalizes_unicode() {
    let mnemonic = Mnemonic::from_entropy(&[0; 16]).unwrap();
    assert_eq!(mnemonic.to_string(), "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about");
    assert_eq!(
        hex::encode(mnemonic.to_seed("TREZOR")),
        concat!(
            "c55257c360c07c72029aebc1b53c05ed0362ada38ead3e3e9efa3708e53495531f",
            "09a6987599d18264c1e1c92f2cf141630c7a3c4ab7c81b2f001698e7463b04"
        )
    );
    assert_eq!(
        hex::encode(mnemonic.to_seed("")),
        concat!(
            "5eb00bbddcf069084889a8ab9155568165f5c453ccb85e70811aaed6f6da5fc1",
            "9a5ac40b389cd370d086206dec8aa6c43daea6690f20ad3d8d48b2d2ce9e38e4"
        )
    );
    assert_eq!(mnemonic.to_seed("\u{e9}"), mnemonic.to_seed("e\u{301}"));
    assert_ne!(mnemonic.to_seed("pass"), mnemonic.to_seed("pass "));
    assert_ne!(mnemonic.to_seed("pass"), mnemonic.to_seed("PASS"));
    assert_eq!(
        SpendKey::from_mnemonic(&mnemonic, "TREZOR").unwrap(),
        SpendKey::from_seed(&mnemonic.to_seed("TREZOR")).unwrap()
    );
    let japanese = Mnemonic::from_entropy_in(Language::Japanese, &[0; 16]).unwrap();
    assert_eq!(
        Mnemonic::parse_in(
            Language::Japanese,
            japanese.to_string().replace(' ', "\u{3000}")
        )
        .unwrap(),
        japanese
    );
    assert!(Mnemonic::parse("abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon").is_err());
    let unchecked = Mnemonic::parse_in_normalized_without_checksum_check(
        Language::English,
        "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon",
    ).unwrap();
    assert_eq!(
        SpendKey::from_mnemonic(&unchecked, ""),
        Err(Error::InvalidMnemonic)
    );
}

#[test]
fn normal_derivation_commutes_at_every_depth_and_after_hardening() {
    for starting_key in [root(), root().derive_child(HARDENED).unwrap()] {
        let mut spend = starting_key;
        let mut view = spend.to_view();
        let mut recv = view.to_recv();
        for index in [0, 1, HARDENED - 1, 256, 0x0102_0304] {
            spend = spend.derive_child(index).unwrap();
            view = view.derive_child(index).unwrap();
            recv = recv.derive_child(index).unwrap();
            assert_eq!(spend.to_view(), view);
            assert_eq!(view.to_recv(), recv);
            let address = recv.to_address();
            assert_eq!(*address.spending_key(), spend.spending_key() * G);
            assert_eq!(*address.viewing_key(), view.viewing_key() * G);
            assert_eq!(
                *address.to_tracking_address().spending_key(),
                *address.spending_key()
            );
        }
    }
}

#[test]
fn hardened_boundaries_and_full_parent_binding() {
    let parent = root();
    for index in [HARDENED, HARDENED + 1, u32::MAX] {
        assert!(parent.derive_child(index).is_ok());
        assert_eq!(
            parent.to_view().derive_child(index),
            Err(Error::HardenedDerivation)
        );
        assert_eq!(
            parent.to_recv().derive_child(index),
            Err(Error::HardenedDerivation)
        );
    }
    assert_ne!(
        parent.derive_child(HARDENED - 1).unwrap(),
        parent.derive_child(HARDENED).unwrap()
    );
    let changed_view = SpendKey::from_parts(parent.s, parent.v + Scalar::ONE, parent.t).unwrap();
    let changed_tracking =
        SpendKey::from_parts(parent.s, parent.v, parent.t + Scalar::ONE).unwrap();
    for index in [0, HARDENED] {
        let child = parent.derive_child(index).unwrap();
        assert_ne!(
            child.spending_key(),
            changed_view.derive_child(index).unwrap().spending_key()
        );
        assert_ne!(
            child.spending_key(),
            changed_tracking.derive_child(index).unwrap().spending_key()
        );
    }
}

#[test]
fn typed_encodings_round_trip_and_reject_other_capabilities() {
    let spend = root();
    let view = spend.to_view();
    let recv = view.to_recv();
    let address = recv.to_address();
    let tracking = address.to_tracking_address();
    macro_rules! round_trip {
        ($value:expr, $type:ty, $len:expr) => {{
            let text = $value.to_string();
            assert_eq!(text.len(), $len);
            assert_eq!(text.parse::<$type>().unwrap(), $value);
            assert_eq!(text.to_ascii_uppercase().parse::<$type>().unwrap(), $value);
            assert_eq!(<$type>::from_bytes(&$value.to_bytes()).unwrap(), $value);
        }};
    }
    round_trip!(spend, SpendKey, 281);
    round_trip!(view, ViewKey, 280);
    round_trip!(recv, RecvKey, 280);
    round_trip!(address, ReceivingAddress, 196);
    round_trip!(tracking, TrackingAddress, 98);
    assert_eq!(
        recv.to_string().parse::<SpendKey>(),
        Err(Error::InvalidEncoding)
    );
    assert_eq!(
        view.to_string().parse::<RecvKey>(),
        Err(Error::InvalidEncoding)
    );
    assert_eq!(
        address.to_string().parse::<TrackingAddress>(),
        Err(Error::InvalidEncoding)
    );
    assert_eq!(format!("{spend:?}"), "SpendKey([REDACTED])");
    assert_eq!(format!("{view:?}"), "ViewKey([REDACTED])");
    assert_eq!(format!("{recv:?}"), "RecvKey([REDACTED])");
}

#[test]
fn testnet_encodings_bind_and_check_the_network() {
    let spend = root();
    let view = spend.to_view();
    let recv = view.to_recv();
    let address = recv.to_address();
    let tracking = address.to_tracking_address();
    macro_rules! round_trip {
        ($value:expr, $type:ty, $hrp:literal, $len:literal) => {{
            let mainnet = $value.to_bech32(Network::Mainnet);
            let testnet = $value.to_bech32(Network::Testnet);
            assert_eq!(mainnet, $value.to_string());
            assert!(testnet.starts_with(concat!($hrp, "1")));
            assert_eq!(testnet.len(), $len);
            assert_eq!(
                <$type>::from_bech32(&mainnet, Network::Mainnet).unwrap(),
                $value
            );
            assert_eq!(
                <$type>::from_bech32(&testnet, Network::Testnet).unwrap(),
                $value
            );
            assert_eq!(
                <$type>::from_bech32(&testnet.to_ascii_uppercase(), Network::Testnet).unwrap(),
                $value
            );
            assert!(<$type>::from_bech32(&mainnet, Network::Testnet).is_err());
            assert!(<$type>::from_bech32(&testnet, Network::Mainnet).is_err());
            assert!(testnet.parse::<$type>().is_err());
            let (_, symbols) = mainnet.split_once('1').unwrap();
            let replaced_prefix = format!("{}1{symbols}", $hrp);
            assert!(<$type>::from_bech32(&replaced_prefix, Network::Testnet).is_err());
        }};
    }
    round_trip!(spend, SpendKey, "testspend", 285);
    round_trip!(view, ViewKey, "testview", 284);
    round_trip!(recv, RecvKey, "testrecv", 284);
    round_trip!(address, ReceivingAddress, "t", 196);
    round_trip!(tracking, TrackingAddress, "t", 98);
    assert_eq!(
        SpendKey::from_bech32(&view.to_bech32(Network::Testnet), Network::Testnet),
        Err(Error::InvalidEncoding)
    );
}

#[test]
fn receiving_address_starts_with_the_complete_tracking_address() {
    let address = root().to_recv().to_address();
    for (network, tracking_hrp, encryption_hrp, length) in [
        (Network::Mainnet, "f", "e", 98),
        (Network::Testnet, "t", "i", 98),
    ] {
        let text = address.to_bech32(network);
        let tracking = address.to_tracking_address().to_bech32(network);
        assert_eq!(text.len(), length * 2);
        assert_eq!(&text[..length], tracking);
        assert_eq!(
            encoding::decode::<56>(tracking_hrp, &text[..length]).unwrap(),
            address.spending.compress().to_bytes()
        );
        assert_eq!(
            encoding::decode::<56>(encryption_hrp, &text[length..]).unwrap(),
            address.viewing.compress().to_bytes()
        );
        assert_eq!(ReceivingAddress::from_bech32(&text, network), Ok(address));
        assert_eq!(
            ReceivingAddress::from_bech32(&text.to_ascii_uppercase(), network),
            Ok(address)
        );
        for mixed in [
            format!("{}{}", text[..length].to_ascii_uppercase(), &text[length..]),
            format!("{}{}", &text[..length], text[length..].to_ascii_uppercase()),
        ] {
            assert_eq!(
                ReceivingAddress::from_bech32(&mixed, network),
                Err(Error::InvalidEncoding)
            );
        }
        // Both independently checksummed components bind every symbol.
        for index in 0..text.len() {
            let mut changed = text.as_bytes().to_vec();
            changed[index] = if changed[index] == b'q' { b'p' } else { b'q' };
            assert!(
                ReceivingAddress::from_bech32(std::str::from_utf8(&changed).unwrap(), network)
                    .is_err()
            );
        }
    }
}

#[test]
fn receiving_address_rejects_mismatched_components_and_old_formats() {
    use bech32::{Bech32m, Hrp};

    let address = root().to_recv().to_address();
    let spending = address.spending.compress().to_bytes();
    let viewing = address.viewing.compress().to_bytes();
    let f = encoding::encode("f", &spending);
    let e = encoding::encode("e", &viewing);
    let t = encoding::encode("t", &spending);
    let i = encoding::encode("i", &viewing);
    for text in [
        format!("{e}{f}"),
        format!("{f}{f}"),
        format!("{e}{e}"),
        format!("{f}{i}"),
        format!("{t}{e}"),
        format!("{t}{i}"),
        format!("{f} {e}"),
        format!("{f}\n{e}"),
        bech32::encode::<Bech32m>(Hrp::parse("f").unwrap(), &address.to_bytes()).unwrap(),
        bech32::encode::<Bech32m>(Hrp::parse("t").unwrap(), &address.to_bytes()).unwrap(),
        format!("{f}{}", encoding::encode("f", &viewing)),
    ] {
        assert!(text.parse::<ReceivingAddress>().is_err(), "{text}");
    }
    for old_hrp in ["c", "tc", "tf"] {
        let old = bech32::encode::<Bech32m>(Hrp::parse(old_hrp).unwrap(), &spending).unwrap();
        assert!(TrackingAddress::from_bech32(&old, Network::Mainnet).is_err());
        assert!(TrackingAddress::from_bech32(&old, Network::Testnet).is_err());
    }
    let old_testnet = format!(
        "{}{}",
        bech32::encode::<Bech32m>(Hrp::parse("tf").unwrap(), &spending).unwrap(),
        bech32::encode::<Bech32m>(Hrp::parse("te").unwrap(), &viewing).unwrap()
    );
    assert!(ReceivingAddress::from_bech32(&old_testnet, Network::Testnet).is_err());
    // Equal-length components must still belong to the same network.
    for text in [format!("{t}{e}"), format!("{f}{i}")] {
        for network in [Network::Mainnet, Network::Testnet] {
            assert!(ReceivingAddress::from_bech32(&text, network).is_err());
        }
    }
    assert!(e.parse::<TrackingAddress>().is_err());
    for (hrp, data) in [("f", spending), ("e", viewing)] {
        for length in [0, 55, 57, 112] {
            let wrong = bech32::encode::<Bech32m>(
                Hrp::parse(hrp).unwrap(),
                &data.into_iter().cycle().take(length).collect::<Vec<_>>(),
            )
            .unwrap();
            let text = if hrp == "f" {
                format!("{wrong}{e}")
            } else {
                format!("{f}{wrong}")
            };
            assert!(text.parse::<ReceivingAddress>().is_err());
        }
    }
}

#[test]
fn receiving_address_rejects_malformed_unicode_padding_and_points() {
    use bech32::{Bech32m, Fe32, Fe32IterExt, Hrp};

    let address = root().to_recv().to_address();
    let f = address.to_tracking_address().to_string();
    let e = encoding::encode("e", address.viewing.compress().as_bytes());
    for malformed in [
        String::new(),
        "q".repeat(195),
        "q".repeat(197),
        "q".repeat(286),
        format!("{}é{}", "q".repeat(97), "q".repeat(97)),
        format!("{}\0{e}", &f[..97]),
    ] {
        assert!(malformed.parse::<ReceivingAddress>().is_err());
    }
    for (hrp, first) in [("f", true), ("e", false)] {
        let mut symbols = [Fe32::Q; 90];
        symbols[89] = Fe32::P; // Nonzero padding after 56 bytes.
        let bad_padding: String = symbols
            .into_iter()
            .with_checksum::<Bech32m>(&Hrp::parse(hrp).unwrap())
            .chars()
            .collect();
        let text = if first {
            format!("{bad_padding}{e}")
        } else {
            format!("{f}{bad_padding}")
        };
        assert_eq!(
            text.parse::<ReceivingAddress>(),
            Err(Error::InvalidEncoding)
        );
        for (bytes, error) in [([0; 56], Error::ZeroKey), ([0xff; 56], Error::InvalidPoint)] {
            let component = encoding::encode(hrp, &bytes);
            let text = if first {
                format!("{component}{e}")
            } else {
                format!("{f}{component}")
            };
            assert_eq!(text.parse::<ReceivingAddress>(), Err(error));
        }
    }
}

#[test]
fn rejects_noncanonical_scalars_invalid_points_and_zero_keys() {
    let parent = root();
    for offset in [0, 56, 112] {
        let mut bytes = parent.to_bytes();
        bytes[offset..offset + 56].fill(0xff);
        assert_eq!(SpendKey::from_bytes(&bytes), Err(Error::InvalidScalar));
        assert_eq!(
            encoding::encode("spend", &bytes).parse::<SpendKey>(),
            Err(Error::InvalidScalar)
        );
    }
    for offset in [0, 56] {
        let mut bytes = parent.to_bytes();
        bytes[offset..offset + 56].fill(0);
        assert_eq!(SpendKey::from_bytes(&bytes), Err(Error::ZeroKey));
        let mut bytes = parent.to_recv().to_bytes();
        bytes[offset..offset + 56].fill(0);
        assert_eq!(RecvKey::from_bytes(&bytes), Err(Error::ZeroKey));
        bytes[offset..offset + 56].fill(0xff);
        assert_eq!(RecvKey::from_bytes(&bytes), Err(Error::InvalidPoint));
    }
    let mut bytes = parent.to_view().to_bytes();
    bytes[56..112].fill(0);
    assert_eq!(ViewKey::from_bytes(&bytes), Err(Error::ZeroKey));
    for bytes in [[0; 168], [0xff; 168]] {
        assert!(ViewKey::from_bytes(&bytes).is_err());
        assert!(ReceivingAddress::from_bytes(&bytes[..112]).is_err());
        assert!(TrackingAddress::from_bytes(&bytes[..56]).is_err());
    }
    let mut bytes = parent.to_bytes();
    bytes[112..].fill(0); // The derivation scalar may be zero.
    assert!(SpendKey::from_bytes(&bytes).is_ok());
    assert_eq!(
        SpendKey::from_bytes(&bytes[..167]),
        Err(Error::InvalidLength)
    );
    assert_eq!(ViewKey::from_bytes(&[]), Err(Error::InvalidLength));
    assert_eq!(
        RecvKey::from_bytes(&bytes[..112]),
        Err(Error::InvalidLength)
    );
    assert_eq!(
        ReceivingAddress::from_bytes(&bytes),
        Err(Error::InvalidLength)
    );
    assert_eq!(
        TrackingAddress::from_bytes(&bytes[..55]),
        Err(Error::InvalidLength)
    );
}

#[test]
fn normal_child_scalar_disclosure_has_the_documented_scope() {
    let parent = root();
    let (ds, dv, _) = normal_derivation(&parent.to_recv(), 42).unwrap();
    let child = parent.derive_child(42).unwrap();
    assert_eq!(child.s - ds, parent.s);
    assert_eq!(child.v - dv, parent.v);
}

#[test]
fn reference_vectors() {
    let root = SpendKey::from_seed(&[0; 64]).unwrap();
    for (path, spend_hex, recv_hex, address) in [
        (
            &[][..],
            "362e1e12952ddecf7521a4de349cdf8e7bd217a0513693ab85a0d554be3df0e8012f041905d95f36d7dd1a7faba1e6144bb7e515f33ecb1e11f813c5160215184e9a3039a6f253136c6565ba171679fdb4ef2226564d03520d93aad9cc8a8315ed6e3f80642e0bc7520bebc54bf8f703bac5dda3d8949d6b7a3c34c51f24179b8080fbfab80e1021a33b8879754c03be4133f27bb55da4cdb8afecc5d55852dae65e6ae2a6a22b2b",
            "680ddee59716eee3eaf6de50dae1b01e8ac49a22fb23eca47322d96e6110bc1796cdaf7458960c5549597591d97dcc488eff1c4c6ab01bfd72b31babb8f985daa19822d91f8eac040cf7d090c7c7c4682893ae0d6e5eb74f78572e3d9f21fe6a6581034ee24ee483b0f791ae733b5767bac5dda3d8949d6b7a3c34c51f24179b8080fbfab80e1021a33b8879754c03be4133f27bb55da4cdb8afecc5d55852dae65e6ae2a6a22b2b",
            "f1dqxaaevhzmhw86hkmegd4cdsr69vfx3zlv37efrnytvkucgshstednd0w3vfvrz4f9vhtywe0hxy3rhlr3xx4vqml55zzwr7e1w2e3h2aclxza4gvcytv3lr4vqsx005ysclrug6pgjwhq6mj7ka8hs4ew8k0jrln2vkqsxnhzfmjg8v8hjxh8xw6hvumvkcnr",
        ),
        (
            &[0][..],
            "d77b7e36b10e17e14c017ea6263152039a206ccd541911cd755061e294f332c13789d67191f6cb3e067e0866b4b264af385793a59ed21f1d4e5a42010a07d247ec68d98aa01afad88f8c85f28e98e4c63c12c81506e858f77bab315f979ba88b481e48c31a7c1d7b1ab153a36d8d4e1db36d231c45aef93437e83036976879d2843b5da32a5ad60319159a5ab0aeed156a51159078e67719d5f3fcfa1ba3e45956142cfe70137139",
            "3a021d295b0b1f1e752071e9df928576f854721cea588147d78b65fd0b3a14152ee534cc6fc475c9a0fa766ff8aec9061ae054f36c56dedcd8c618a75bf39f791be051369b26e66e3d8da17e63c9a274aec44b4826fd98626cefcd426ae3b3c754654d09997880c4c26a93a8ad8d7877b36d231c45aef93437e83036976879d2843b5da32a5ad60319159a5ab0aeed156a51159078e67719d5f3fcfa1ba3e45956142cfe70137139",
            "f18gpp622mpv03uafqw85aly59wmu9gusuafvgz37h3djl6ze6zs2jaef5e3hugawf5ra8vmlc4mysvxhq2nekc4k7mswgx773e1mrrp3f6m7w0hjxlq2ymfkfhxdc7cmgt7v0y6ya9wc395sfhanp3xem7dgf4w8v7823j56zve0zqvfsn2jw52mrtcwur8mv5t",
        ),
        (
            &[HARDENED][..],
            "0822676f915e5b34092b4367f8d3530f699e69d283d3099426f19674a77452ec75232d190bbe7eaa6f1f34cba8ffcd3dfd7773295fdd5f3257b758c25b122cbf75423f0968886652512e7afdca469d5411868f696a4a6da61f75bf6702bfd7eee208ecc63bb3b8a12b46353b8992b30a377dd1297cdfe349e8feaa3dbffb3edee5a96576853e2ec0fb2e70e90e9847f9d1ad98e789ae7ab8998f61c9b92cd683d0e77bd4882bde32",
            "929f09c0d0de2f4c9aa85ee1c38259bfec29e94ac0ca99962f3d86240dbeaa40827e0cd1140f310799b128549941360a677fd0934634b57ed875c1b4a745310b2cba6346e12e72358b06a7e5e69d24bca820e70c4bdabade963b0f30bd280b85762f6f96715180fa9bdee1f3ecaebde9377dd1297cdfe349e8feaa3dbffb3edee5a96576853e2ec0fb2e70e90e9847f9d1ad98e789ae7ab8998f61c9b92cd683d0e77bd4882bde32",
            "f1j20snsxsmch5ex4gtmsu8qjehlkzn622cr9fn9308krzgrd74fqgylsv6y2q7vg8nxcjs4yegymq5eml6zf5vd940ca3kk3ke1mp6urd98g5cskt96vdrwztnjxk9sdfl9u6wjf09gyrnscj76ht0fvwc0xz7jszu9wchkl9n32xq04x77u8e7et4aay3ffwv7",
        ),
        (
            &[HARDENED, 0x0102_0304][..],
            "116cf0c135a095f6457bc7f468e5c288e75c7615ea2066472d61cf1517c8222550d45d12cbf564c4dee15af5b81160a38c705002a849120ea14e016af637e34b7709e3c99e872d4c4b49894e14c666d09488eed0ded8e0e61af63aa47f24f7df4fe48769b5bbe5ea12a7422dfe148e221349a3337bad8e1261530b5405f9fa283de25724ea82d5b94cc859c33d9d94062bc7717778cda3885f626eb495cfebdbc6e7a4f4ab6fda01",
            "2222c815f7aeba567eb82d97b10a87efc975c58d05cea618da959a124ac57c7493cb59e24fcd54e61183db1ca7778cb995d48704edd36dd966e05f79e5e51cf0479d65aa8e07b03c775dfbaa0f98dfae877c8c2f80320e1d16ae875f4fab22f6e177288fcc61ada8ccbfa08a983c7cab1349a3337bad8e1261530b5405f9fa283de25724ea82d5b94cc859c33d9d94062bc7717778cda3885f626eb495cfebdbc6e7a4f4ab6fda01",
            "f1yg3vs90h46a9vl4c9ktmzz58alyht3vdqh82vxx6jkdpyjk9036f8j6euf8u648xzxpak898w7xtn9w5suzwm5mdmysk337ce1vms97709u5w0q3uavk4gupas83m4m7a2p7vdlt580jxzlqpjpcw3dt58ta86kghku9mj3r7vvxk63n9l5z9fs0ru4vh7lkxs",
        ),
    ] {
        let mut key = root.clone();
        for &index in path {
            key = key.derive_child(index).unwrap();
        }
        assert_eq!(hex::encode(key.to_bytes()), spend_hex);
        assert_eq!(hex::encode(key.to_recv().to_bytes()), recv_hex);
        let view_hex = format!("{}{}", &recv_hex[..112], &spend_hex[112..]);
        assert_eq!(hex::encode(key.to_view().to_bytes()), view_hex);
        let address_bytes = key.to_recv().to_address();
        assert_eq!(hex::encode(address_bytes.to_bytes()), &recv_hex[..224]);
        assert_eq!(
            hex::encode(address_bytes.to_tracking_address().to_bytes()),
            &recv_hex[..112]
        );
        assert_eq!(key.to_recv().to_address().to_string(), address);
    }
    assert_eq!(root.to_string(),
        "spend1xchpuy549h0v7afp5n0rf8xl3eaay9aq2ymf82u95r24f03a7r5qztcyryzajhek6lw35lat58npgjahu52lx0ktrcglsy79zcpp2xzwngcrnfhj2vfkcet9hgt3v70aknhjyfjkf5p4yrvn4tvuez5rzhkku0uqvshqh36jp04u2jlc7upm43wa50vff8tt0g7rf3glystehqyql0atsrssyx3nhzrew4xq80jpx0e8hd2a5nxm3tlvch24s5k6ue0x4c4x5g4jk79xe3a");
    assert_eq!(root.to_view().to_string(),
        "view1dqxaaevhzmhw86hkmegd4cdsr69vfx3zlv37efrnytvkucgshstednd0w3vfvrz4f9vhtywe0hxy3rhlr3xx4vqml5glsy79zcpp2xzwngcrnfhj2vfkcet9hgt3v70aknhjyfjkf5p4yrvn4tvuez5rzhkku0uqvshqh36jp04u2jlc7upm43wa50vff8tt0g7rf3glystehqyql0atsrssyx3nhzrew4xq80jpx0e8hd2a5nxm3tlvch24s5k6ue0x4c4x5g4jk6uqqh6");
    assert_eq!(root.to_recv().to_string(),
        "recv1dqxaaevhzmhw86hkmegd4cdsr69vfx3zlv37efrnytvkucgshstednd0w3vfvrz4f9vhtywe0hxy3rhlr3xx4vqml4etxxathructk4pnq3dj8uw4szqea7sjrru03rg9zf6urtwt6m577zh9c7e7g07dfjczq6wuf8wfqas77g6uuem2anm43wa50vff8tt0g7rf3glystehqyql0atsrssyx3nhzrew4xq80jpx0e8hd2a5nxm3tlvch24s5k6ue0x4c4x5g4jkal4jw9");
    assert_eq!(
        root.to_recv()
            .to_address()
            .to_tracking_address()
            .to_string(),
        "f1dqxaaevhzmhw86hkmegd4cdsr69vfx3zlv37efrnytvkucgshstednd0w3vfvrz4f9vhtywe0hxy3rhlr3xx4vqml55zzwr7"
    );
}
