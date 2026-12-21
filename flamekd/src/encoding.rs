use bech32::{primitives::decode::CheckedHrpstring, Bech32m, ByteIterExt, Fe32IterExt, Hrp};
use zeroize::Zeroizing;

use crate::Error;

fn payload_len(hrp: &str) -> Option<usize> {
    match hrp {
        "spend" | "view" | "recv" | "testspend" | "testview" | "testrecv" => Some(168),
        "f" | "t" | "e" | "i" => Some(56),
        _ => None,
    }
}

pub(crate) fn encode(hrp: &str, bytes: &[u8]) -> String {
    assert_eq!(
        payload_len(hrp),
        Some(bytes.len()),
        "invalid Flame key format"
    );
    let hrp = Hrp::parse(hrp).expect("known Flame HRP");
    let len = bech32::encoded_length::<Bech32m>(hrp, bytes).expect("bounded Flame key length");
    // Write directly into the returned allocation, without temporary secret strings.
    let mut text = String::with_capacity(len);
    text.extend(
        bytes
            .iter()
            .copied()
            .bytes_to_fes()
            .with_checksum::<Bech32m>(&hrp)
            .chars(),
    );
    text
}

pub(crate) fn decode<const N: usize>(hrp: &str, text: &str) -> Result<[u8; N], Error> {
    let expected_len = payload_len(hrp).ok_or(Error::InvalidEncoding)?;
    if text.len() > 285 {
        return Err(Error::InvalidLength);
    }
    let checked = CheckedHrpstring::new::<Bech32m>(text).map_err(|_| Error::InvalidEncoding)?;
    if !checked.hrp().lowercase_byte_iter().eq(hrp.bytes()) {
        return Err(Error::InvalidEncoding);
    }
    // This checks generic 5-to-8-bit padding; Flame has no witness-version character to remove.
    checked
        .validate_segwit_padding()
        .map_err(|_| Error::InvalidEncoding)?;
    if checked.byte_iter().len() != expected_len || N != expected_len {
        return Err(Error::InvalidLength);
    }
    let mut bytes = Zeroizing::new([0u8; N]);
    for (out, byte) in bytes.iter_mut().zip(checked.byte_iter()) {
        *out = byte;
    }
    Ok(*bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use bech32::{Bech32, Fe32};

    fn round_trip<const N: usize>(hrp: &str, length: usize) {
        let bytes = [0x42; N];
        let text = encode(hrp, &bytes);
        assert_eq!(text.len(), length);
        assert_eq!(text, text.to_ascii_lowercase());
        assert_eq!(decode::<N>(hrp, &text), Ok(bytes));
        assert_eq!(decode::<N>(hrp, &text.to_ascii_uppercase()), Ok(bytes));
        let mut mixed = text.clone();
        mixed[..1].make_ascii_uppercase();
        assert_eq!(decode::<N>(hrp, &mixed), Err(Error::InvalidEncoding));
    }

    #[test]
    fn exact_lengths_and_case_rules() {
        round_trip::<168>("spend", 281);
        round_trip::<168>("view", 280);
        round_trip::<168>("recv", 280);
        round_trip::<56>("f", 98);
        round_trip::<56>("e", 98);
        round_trip::<168>("testspend", 285);
        round_trip::<168>("testview", 284);
        round_trip::<168>("testrecv", 284);
        round_trip::<56>("t", 98);
        round_trip::<56>("i", 98);
    }

    #[test]
    fn rejects_wrong_formats_and_lengths() {
        let spend = encode("spend", &[0x42; 168]);
        assert_eq!(decode::<168>("view", &spend), Err(Error::InvalidEncoding));
        assert_eq!(decode::<168>("other", &spend), Err(Error::InvalidEncoding));
        assert_eq!(decode::<56>("spend", &spend), Err(Error::InvalidLength));
        let unknown = bech32::encode::<Bech32m>(Hrp::parse("other").unwrap(), &[0; 168]).unwrap();
        assert_eq!(
            decode::<168>("spend", &unknown),
            Err(Error::InvalidEncoding)
        );
        for length in [0, 55, 57, 100] {
            let wrong =
                bech32::encode::<Bech32m>(Hrp::parse("f").unwrap(), &vec![0; length]).unwrap();
            assert_eq!(decode::<56>("f", &wrong), Err(Error::InvalidLength));
        }
        for malformed in ["", "f", "f1", "f1!", " f1qqqqqq", "f1qqqqqq\n"] {
            assert_eq!(decode::<56>("f", malformed), Err(Error::InvalidEncoding));
        }
        let wrong_checksum = bech32::encode::<Bech32>(Hrp::parse("f").unwrap(), &[0; 56]).unwrap();
        assert_eq!(
            decode::<56>("f", &wrong_checksum),
            Err(Error::InvalidEncoding)
        );
    }

    #[test]
    fn rejects_noncanonical_padding_with_valid_checksums() {
        let encode_symbols = |hrp: &str, symbols: &[Fe32]| -> String {
            symbols
                .iter()
                .copied()
                .with_checksum::<Bech32m>(&Hrp::parse(hrp).unwrap())
                .chars()
                .collect()
        };
        let mut symbols = [Fe32::Q; 90];
        symbols[89] = Fe32::P; // Nonzero padding after 56 bytes.
        let nonzero = encode_symbols("f", &symbols);
        assert!(CheckedHrpstring::new::<Bech32m>(&nonzero).is_ok());
        assert_eq!(decode::<56>("f", &nonzero), Err(Error::InvalidEncoding));
        let excess = encode_symbols("recv", &[Fe32::Q; 270]); // Six padding bits after 168 bytes.
        assert!(CheckedHrpstring::new::<Bech32m>(&excess).is_ok());
        assert_eq!(decode::<168>("recv", &excess), Err(Error::InvalidEncoding));
    }

    #[test]
    fn rejects_single_symbol_changes_throughout_longest_encoding() {
        let text = encode("testspend", &[0x42; 168]);
        for position in 10..text.len() {
            let mut changed = text.clone().into_bytes();
            changed[position] = if changed[position] == b'q' {
                b'p'
            } else {
                b'q'
            };
            assert_eq!(
                decode::<168>("testspend", std::str::from_utf8(&changed).unwrap()),
                Err(Error::InvalidEncoding)
            );
        }
    }
}
