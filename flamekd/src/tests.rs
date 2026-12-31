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
            "46951d340addc57c3b515cb5094f4b457938ec9988e90bc9df6875e8e47fad0752f6e47e638ec54019184d4538fc88fe423804876d891a16b2a80ae48866f94f9dd6e797c3403066188aa750498dbdb2dde038583815478ee41eb5d43f8f85a083f67aa3d6885ee18cf0c07ede137131af4595daf9fb6200b570c990711e940ad382af202ddca91c3cb3d0b96eff42382526b11d3ae026cfb427ea0816ac0585860fda2ab25b2f25",
            "f474d3d8e4bfed667d3b7a7e6f7a9346fb7e894fee10dee0cffb09ab9e7416e02da1954bff2f456932baad5839897fc0d86c574d9141567ba2152af6d009980882a949951d53053b62746025031042fd5e9caf5e6fcc8396599ef8d764c3852d862a34499db5bc434aaad8d85bf7e968af4595daf9fb6200b570c990711e940ad382af202ddca91c3cb3d0b96eff42382526b11d3ae026cfb427ea0816ac0585860fda2ab25b2f25",
            "f1736d8k8yhlkkvlfm0flx775ngmahaz20acgdacx0lvy6h8n5zmszmgv4f0lj73tfx2a26kpe39lupkrv2axezs2k0v8nlzf8e15g2j4akspxvq3q4ffx2365c98d38gcp9qvgy9l27njh4um7vswt9n8hc6ajv8pfdsc4rgjvakk7yxj42mrv9halfdqyqf5jp",
        ),
        (
            &[0][..],
            "cda2a6db6afd282bd2554dc3db82afeb5b1a66c3b151eb5d84b8911907acb72f9d1c74d14257a548e3da40b1f4722455f8674c75e4a38708d758962c5378698ea47d3a4098212803ae8f3efc5bef6bfea48d47c4ecfbea3243b83c40472a1289475365bd8187a0727b6b030b86024308b1a791216f96fb487d525ce6015256d36661661b9ae0397c3ded50acf7a396b98729f8fb7a22a2d5bc8af93d37ccd79bc48d60f03000e71b",
            "3cf54ac7f9f8df9523471f703de32f0fa2c22fb06824df5071cf6fbffeb35496dc39f4d81fa9be9241515e649d5ef1c91bc9c42cb77ed880b65bfddf13bbaa243c0db81b91cfc7a29382e4469234de070137b3d7bac920ce9cdc427a9f1443287aca6eabf6880ffaa8f5e1f158967748b1a791216f96fb487d525ce6015256d36661661b9ae0397c3ded50acf7a396b98729f8fb7a22a2d5bc8af93d37ccd79bc48d60f03000e71b",
            "f18n6543lelr0e2g68racrmce0p73vytasdqjd75r3eahmll4n2jtdcw05mq06n05jg9g4ueyatmcujx7fcsktwlkcsq9uqnpqe1kedlmhcnhw4zg0qdhqdern7852fc9ezxjg6dupcpx7ea0wkfyr8fehzz0203gseg0t9xa2lk3q8l4284u8c439nhfqlfqyyq",
        ),
        (
            &[HARDENED][..],
            "d5849b5e6245f2289378a756c3a80e68f05c2d0138d80b97a102ce6a03417ba3e96f5161ce769ee3e522849a4c877c38fa5cd71b6e42021f2a42b5385915b040bca301dc05f5368f6c8437bb289b72cb827a0f0eecf4b34a5c20e52fd595cc588e6ddf5d110b14b0aeaa629088dc1b345311f0484f5bb0b3e8ad69cbbad42c50dd7cc48db62c64f12bdddd64ff519061eeabb7b8d32245cc52955ad16d35b767abecf1bd34156a1d",
            "fe7744bcdc23ca2d9bc07001636ddb96dc0cfed660501a4df7408b93c17b96e6b898b2936d96e0c2c3eb5c6499199e03d35045a19784db980a3252d4531d80e663db7bcb9f409d0d15ec86c8423267dd86558577d139584aaab546dae3fd6df090c6ccb829f2bf903c5fc81fca48414c5311f0484f5bb0b3e8ad69cbbad42c50dd7cc48db62c64f12bdddd64ff519061eeabb7b8d32245cc52955ad16d35b767abecf1bd34156a1d",
            "f1lem5f0xuy09zmx7qwqqkxmwmjmwqelkkvpgp5n0hgz9e8stmjmnt3x9jjdkedcxzc044ceyerx0q856sgkse0pxmnqmh2lwhe1pge994znrkqwvc7m009e7syap527epkgggex0hvx2kzh05fetp924d2xmt3l6m0sjrrvewpf72leq0zleq0u5jzpfs0srg79",
        ),
        (
            &[HARDENED, 0x0102_0304][..],
            "9344faddcae25a0d544462e28353a7e998f8764ddad81518c8eba6a02f1c0130fbdf6b154cd2d5e82adfddaac0cbc930009eb7c649580925924c4833e267a67995e577b145a8b7b63adb9c6bcbb2a910c82d01221133282f4474f79713cb22cf9c91bec7ca3e69e93e6fa176d81a7d3ec8bd41b2e3bf7497afc3f1ad8e7811e0b261a53f7e92526fc30da638d5c85c611737310dabbcdd509bd830fcda55a83f104b4fcdb3e64b17",
            "4a345693877527f17f951f6eb4e33390be88bdce74bc8b234b82cca4fff999025495504d2fba7223c4b3933bf3c7e54c119eddb3ce1f0ad9f0a75058334b2f07121f5816b7af91dc143253b2b311bd07755b2d91382a6e96e6340598b2f8420e7f639e42e576f6b6a723dff215191e46c8bd41b2e3bf7497afc3f1ad8e7811e0b261a53f7e92526fc30da638d5c85c611737310dabbcdd509bd830fcda55a83f104b4fcdb3e64b17",
            "f1fg69dyu8w5nlzlu4rahtfcenjzlg30wwwj7gkg6tstx2fllenyp9f92sf5hm5u3rcjeexwlnclj5cyv7mkeuu8c2mymny8dme17zn4qkpnfvhswysltqtt0tu3ms2ry5ajkvgm6pm4tvkezwp2d6twvdq9nze0sssw0a3eush9wmmtdfermlep2xg7gc4jphsl",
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
        "spend1g6236dq2mhzhcw63tj6sjn6tg4un3mye3r5shjwldp673erl45r49ahy0e3ca32qryvy63fcljy0us3cqjrkmzg6z6e2szhy3pn0jnua6mne0s6qxpnp3z482pycm0djmhsrskpcz4rcaeq7kh2rlru95zplv74r66y9acvv7rq8ahsnwyc673v4mtulkcsqk4cvnyr3r62q45uz4uszmh9frs7t859edml5ywp9y6c36whqym8mgfl2pqt2cpv9sc8a524jtvhj2hax3mf");
    assert_eq!(root.to_view().to_string(),
        "view1736d8k8yhlkkvlfm0flx775ngmahaz20acgdacx0lvy6h8n5zmszmgv4f0lj73tfx2a26kpe39lupkrv2axezs2k0we2szhy3pn0jnua6mne0s6qxpnp3z482pycm0djmhsrskpcz4rcaeq7kh2rlru95zplv74r66y9acvv7rq8ahsnwyc673v4mtulkcsqk4cvnyr3r62q45uz4uszmh9frs7t859edml5ywp9y6c36whqym8mgfl2pqt2cpv9sc8a524jtvhj22c6w8s");
    assert_eq!(root.to_recv().to_string(),
        "recv1736d8k8yhlkkvlfm0flx775ngmahaz20acgdacx0lvy6h8n5zmszmgv4f0lj73tfx2a26kpe39lupkrv2axezs2k0w3p22hk6qyeszyz49ye282nq5akyarqy5p3qshat6w27hn0ejpevkv7lrtkfsu99krz5dzfnk6mcs624tvdsklha95273v4mtulkcsqk4cvnyr3r62q45uz4uszmh9frs7t859edml5ywp9y6c36whqym8mgfl2pqt2cpv9sc8a524jtvhj2ntef0c");
    assert_eq!(
        root.to_recv()
            .to_address()
            .to_tracking_address()
            .to_string(),
        "f1736d8k8yhlkkvlfm0flx775ngmahaz20acgdacx0lvy6h8n5zmszmgv4f0lj73tfx2a26kpe39lupkrv2axezs2k0v8nlzf8"
    );
}
