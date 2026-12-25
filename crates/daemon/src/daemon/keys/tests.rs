//! Support tests: the keys file's text and its parser.

use pods_samples::{IDENTITY_KEY, PAYLOAD_KEY};
use proptest::prelude::*;

use super::*;

/// The length of one pair's file: braces, two names, two quoted keys of 32 digits, a comma and a newline.
const FILE_LEN: usize = 93;

const IDENTITY_HEX: &str = "5ac30f9621e87b44d019a63e82f56cb7";

const PAYLOAD_HEX: &str = "9d0471ea38cf568b12fe67a02db943c8";

fn sample() -> SavedKeys {
    SavedKeys {
        keys: ProximityKeys {
            identity: Key::from_bytes(IDENTITY_KEY),
            payload: Key::from_bytes(PAYLOAD_KEY),
        },
        device: None,
    }
}

/// The identity key's digits without the first `count`.
fn cut_first(count: usize) -> String {
    IDENTITY_HEX.chars().skip(count).collect()
}

fn file(identity: &str, payload: &str) -> String {
    format!("{{\"identity\":\"{identity}\",\"payload\":\"{payload}\"}}\n")
}

#[test]
fn the_text_is_one_line_of_hex_within_its_buffer() {
    let text = render(&[sample()]);
    assert_eq!(*text, file(IDENTITY_HEX, PAYLOAD_HEX));
    assert_eq!(text.len(), FILE_LEN);
    assert_eq!(text.capacity(), TEXT_CAPACITY);
}

#[test]
fn the_text_reads_back_and_either_case_is_taken() {
    assert_eq!(parse(render(&[sample()]).as_bytes()), Ok(vec![sample()]));
    let upper = file(&IDENTITY_HEX.to_uppercase(), &PAYLOAD_HEX.to_uppercase());
    assert_eq!(parse(upper.as_bytes()), Ok(vec![sample()]));
}

#[test]
fn a_cut_file_is_refused() {
    let whole = file(IDENTITY_HEX, PAYLOAD_HEX);
    for len in 0..whole.len() - 1 {
        let cut = &whole.as_bytes()[..len];
        assert_eq!(parse(cut), Err(FileError::NotAnObject), "{len}");
    }
}

#[test]
fn an_oversized_short_or_wrong_key_is_refused() {
    let wrong_identities = [
        format!("{IDENTITY_HEX}0"),
        cut_first(1),
        format!("+{}", cut_first(1)),
        format!("g{}", cut_first(1)),
        format!("\u{e9}{}", cut_first(2)),
    ];
    for identity in wrong_identities {
        let text = file(&identity, PAYLOAD_HEX);
        assert_eq!(parse(text.as_bytes()), Err(FileError::Identity), "{text}");
    }
    let text = file(IDENTITY_HEX, PAYLOAD_HEX.strip_suffix("c8").unwrap());
    assert_eq!(parse(text.as_bytes()), Err(FileError::Payload), "{text}");
    let numbers = format!("{{\"identity\":1,\"payload\":\"{PAYLOAD_HEX}\"}}");
    assert_eq!(parse(numbers.as_bytes()), Err(FileError::Identity));
    let missing = format!("{{\"identity\":\"{IDENTITY_HEX}\"}}");
    assert_eq!(parse(missing.as_bytes()), Err(FileError::Payload));
    for other in ["[]", "\"text\"", "null", ""] {
        assert_eq!(
            parse(other.as_bytes()),
            Err(FileError::NotAnObject),
            "{other}"
        );
    }
}

#[test]
fn an_unreadable_device_keeps_the_keys() {
    for device in ["\"zz\"", "\"0a1b2c3d4e\"", "1"] {
        let text = format!(
            "{{\"identity\":\"{IDENTITY_HEX}\",\"payload\":\"{PAYLOAD_HEX}\",\"device\":{device}}}\n"
        );
        assert_eq!(parse(text.as_bytes()), Ok(vec![sample()]), "{text}");
    }
}

fn pair(last: u8) -> SavedKeys {
    SavedKeys {
        keys: ProximityKeys {
            identity: Key::from_bytes([last; KEY_LEN]),
            payload: Key::from_bytes(PAYLOAD_KEY),
        },
        device: Some(BdAddr::from([0x02, 0, 0, 0, 0, last])),
    }
}

#[test]
fn several_pairs_read_back_in_order_without_growing_the_buffer() {
    let pairs: Vec<SavedKeys> = (1..=16).map(pair).collect();
    let text = render(&pairs);
    assert_eq!(text.capacity(), TEXT_CAPACITY * pairs.len());
    assert_eq!(parse(text.as_bytes()), Ok(pairs));
}

#[test]
fn an_unreadable_other_pair_is_left_out() {
    let text = render(&[pair(1), pair(2), pair(3)]).replace(&"02".repeat(KEY_LEN), "zz");
    assert_eq!(parse(text.as_bytes()), Ok(vec![pair(1), pair(3)]));
}

#[test]
fn newer_keys_replace_the_same_devices_and_go_first() {
    let mut pairs = vec![pair(1), sample(), pair(2)];
    let renewed = SavedKeys {
        device: pair(2).device,
        ..pair(9)
    };
    renewed.clone().keep_first(&mut pairs);
    assert_eq!(pairs, [renewed, pair(1)]);
}

proptest! {
    #[test]
    fn arbitrary_bytes_never_panic(bytes in proptest::collection::vec(any::<u8>(), 0..256)) {
        drop(parse(&bytes));
    }

    #[test]
    fn any_pair_reads_back(identity in any::<[u8; KEY_LEN]>(), payload in any::<[u8; KEY_LEN]>(), device in any::<[u8; ADDRESS_LEN]>()) {
        let keys = SavedKeys {
            keys: ProximityKeys {
                identity: Key::from_bytes(identity),
                payload: Key::from_bytes(payload),
            },
            device: Some(BdAddr::from(device)),
        };
        let text = render(std::slice::from_ref(&keys));
        prop_assert_eq!(text.capacity(), TEXT_CAPACITY);
        prop_assert_eq!(parse(text.as_bytes()), Ok(vec![keys]));
    }
}
