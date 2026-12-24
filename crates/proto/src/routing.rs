//! Audio routing between the hosts the pods hold at once: who is connected, whose audio plays, and the messages hosts pass each other through the pods.

use crate::addr::BdAddr;
use crate::error::HEADER_LEN;
use crate::packet::{ACCESSORY_HEADER, opcode_of};
use crate::uplink::UplinkState;
use crate::uplink::state;

/// Names the host whose audio plays; its last byte is also the uplink's state marker.
pub const SOURCE_OPCODE: u16 = state::STATE_OPCODE;
pub const HOSTS_OPCODE: u16 = 0x002e;
/// A message this host sends to another one through the pods.
const SEND_OPCODE: u16 = 0x0010;
/// A message another host sent to this one through the pods.
pub const RECEIVED_OPCODE: u16 = 0x0011;

const ADDRESS_LEN: usize = 6;
/// The low half of the source's last byte names the kind of audio; the high half carries the uplink's state.
const KIND_MASK: u8 = 0x0f;
const KIND_NONE: u8 = 0x00;
/// Two bytes no code reads, then the count of entries.
const HOSTS_PREFIX_LEN: usize = 2;
/// An address in reading order, the host's state and a byte no code reads.
const HOST_ENTRY_LEN: usize = 8;
/// The state of a connected host; one that joins reads `01`, and one that left stays listed with `00`.
const HOST_CONNECTED: u8 = 0x02;

/// The key by which the host that takes the audio asks this one to give it up.
const YIELD_KEY: &[u8] = b"SetOwnershipToFalse";
/// The reason an iPhone gives when the pods are put on; one that starts to play was seen to give `Hijackv2`.
const ROUTED_REASON: &[u8] = b"RoutedToBluetooth";

/// Starts the body of every routing message, before its dictionary.
const MESSAGE_START: u8 = 0x01;
// OPACK tags: the low bits of a dictionary's and a short string's tag hold the entry count and the length.
const OPACK_TRUE: u8 = 0x01;
const OPACK_SMALL_INT: u8 = 0x08;
const OPACK_BYTE_INT: u8 = 0x30;
const OPACK_STRING: u8 = 0x40;
const OPACK_DICT: u8 = 0xe0;

/// The name another host shows for this one; Apple hosts were seen to accept it.
const HOST_NAME: &str = "Mac";
/// The audio category of a host that plays nothing.
const CATEGORY_IDLE: u8 = 100;
/// From captured announcements; its scale is unknown.
const NEARBY_SCORE: u8 = 6;

/// The host whose audio the pods last said they play.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AudioSource {
    /// `None` when the pods name no host.
    pub host: Option<BdAddr>,
    pub playing: bool,
    /// The uplink state in the same byte, which speaks of the named host's uplink.
    pub uplink: Option<UplinkState>,
}

/// Sample input: `04 00 04 00 0e 00 02 00 00 00 00 02 02`, media from 02:00:00:00:00:02, its octets reversed.
#[must_use]
pub fn source(sdu: &[u8]) -> Option<AudioSource> {
    let body = body_of(sdu, SOURCE_OPCODE)?;
    let (reversed, &[state]) = body.split_first_chunk::<ADDRESS_LEN>()? else {
        return None;
    };
    Some(AudioSource {
        host: (*reversed != [0; ADDRESS_LEN]).then(|| BdAddr::from(turned(*reversed))),
        playing: state & KIND_MASK != KIND_NONE,
        uplink: state::parse(sdu),
    })
}

/// Sample input: `04 00 04 00 2e 00 00 00 01 02 00 00 00 00 02 02 01`, one connected host, 02:00:00:00:00:02; none when an entry is cut.
#[must_use]
pub fn hosts(sdu: &[u8]) -> Option<Vec<BdAddr>> {
    let body = body_of(sdu, HOSTS_OPCODE)?;
    let (&count, entries) = body.get(HOSTS_PREFIX_LEN..)?.split_first()?;
    let count = usize::from(count);
    let entries = entries.as_chunks::<HOST_ENTRY_LEN>().0.get(..count)?;
    let connected = entries.iter().filter_map(|entry| {
        let (address, rest) = entry.split_first_chunk::<ADDRESS_LEN>()?;
        (rest.first() == Some(&HOST_CONNECTED)).then(|| BdAddr::from(*address))
    });
    Some(connected.collect())
}

/// Why another host asks this one to give up the audio.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Yield {
    /// The pods were put on, and the other host need not play anything.
    Routed,
    /// Any other reason, such as playback that starts there.
    Taken,
}

/// Another host's request to give up the audio. Sample input: `04 00 04 00 11 00`, the sender's address reversed, then a dictionary that names `SetOwnershipToFalse` and may name a reason.
#[must_use]
pub fn asks_to_yield(sdu: &[u8]) -> Option<Yield> {
    let body = body_of(sdu, RECEIVED_OPCODE)?;
    let names = |key: &[u8]| body.windows(key.len()).any(|window| window == key);
    names(YIELD_KEY).then(|| {
        if names(ROUTED_REASON) {
            Yield::Routed
        } else {
            Yield::Taken
        }
    })
}

/// The two messages that make `peer` treat this host as one to share the pods with, in the order to send them.
#[must_use]
pub fn announcements(own: BdAddr, peer: BdAddr) -> [Vec<u8>; 2] {
    let address = text(own);
    let playback = Dictionary::default()
        .text("playingApp", "NA")
        .text("hostStreamingState", "NO")
        .text("btAddress", &address)
        .text("btName", HOST_NAME)
        .byte("otherDeviceAudioCategory", CATEGORY_IDLE);
    let presence = Dictionary::default()
        .small("idleTime", 0)
        .yes("newTipi")
        .text("btAddress", &address)
        .text("btName", HOST_NAME)
        .small("nearbyAudioScore", NEARBY_SCORE);
    [playback.message(peer), presence.message(peer)]
}

/// An OPACK dictionary of the few value kinds the announcements hold; keys and texts here stay under the short string bound.
#[derive(Default)]
struct Dictionary {
    entries: u8,
    bytes: Vec<u8>,
}

impl Dictionary {
    fn text(mut self, key: &str, value: &str) -> Self {
        self.key(key);
        self.string(value);
        self
    }

    fn byte(mut self, key: &str, value: u8) -> Self {
        self.key(key);
        self.bytes.extend([OPACK_BYTE_INT, value]);
        self
    }

    fn small(mut self, key: &str, value: u8) -> Self {
        self.key(key);
        self.bytes.push(OPACK_SMALL_INT.saturating_add(value));
        self
    }

    fn yes(mut self, key: &str) -> Self {
        self.key(key);
        self.bytes.push(OPACK_TRUE);
        self
    }

    fn key(&mut self, key: &str) {
        self.entries = self.entries.saturating_add(1);
        self.string(key);
    }

    fn string(&mut self, text: &str) {
        let length = u8::try_from(text.len()).unwrap_or(u8::MAX);
        self.bytes.push(OPACK_STRING.saturating_add(length));
        self.bytes.extend_from_slice(text.as_bytes());
    }

    /// Sample output: `04 00 04 00 10 00`, the peer's address reversed, a little endian u16 length, `01`, then the dictionary.
    fn message(self, peer: BdAddr) -> Vec<u8> {
        let mut body = vec![MESSAGE_START, OPACK_DICT.saturating_add(self.entries)];
        body.extend(self.bytes);
        let length = u16::try_from(body.len()).unwrap_or(u16::MAX);
        let mut sdu = ACCESSORY_HEADER.to_vec();
        sdu.extend(SEND_OPCODE.to_le_bytes());
        sdu.extend(turned(peer.octets()));
        sdu.extend(length.to_le_bytes());
        sdu.extend(body);
        sdu
    }
}

fn body_of(sdu: &[u8], opcode: u16) -> Option<&[u8]> {
    (opcode_of(sdu)? == opcode).then(|| sdu.get(HEADER_LEN..))?
}

fn turned(mut octets: [u8; ADDRESS_LEN]) -> [u8; ADDRESS_LEN] {
    octets.reverse();
    octets
}

/// `02:00:00:00:00:02`, which only a message to a peer may carry.
fn text(address: BdAddr) -> String {
    address
        .octets()
        .map(|octet| format!("{octet:02X}"))
        .join(":")
}

#[cfg(test)]
mod tests {
    use pods_samples::routing::{
        hosts_of, hosts_with_state, routed_request, source_of, yield_request,
    };
    use proptest::prelude::*;

    use super::*;
    use crate::fixture::hex;

    const OWN: [u8; 6] = [0x02, 0x00, 0x00, 0x00, 0x00, 0xaa];
    const PEER: [u8; 6] = [0x02, 0x00, 0x00, 0x00, 0x00, 0xbb];
    const INPUT_BOUND: usize = 64;

    #[test]
    fn a_source_names_its_host_in_reading_order() {
        let read = source(&source_of(PEER, 0x02)).unwrap();
        assert_eq!(read.host, Some(BdAddr::from(PEER)));
        assert!(read.playing);
        assert_eq!(read.uplink, Some(UplinkState::Stopped));
    }

    #[test]
    fn a_call_plays_and_kind_none_does_not() {
        assert!(source(&source_of(PEER, 0x01)).unwrap().playing);
        assert!(!source(&source_of(PEER, 0x00)).unwrap().playing);
    }

    #[test]
    fn an_all_zero_source_names_no_host() {
        assert_eq!(source(&source_of([0; 6], 0x00)).unwrap().host, None);
    }

    #[test]
    fn a_source_of_another_length_is_none() {
        assert_eq!(source(&hex("04 00 04 00 0e 00 bb 00 00 00 00 02")), None);
        assert_eq!(
            source(&hex("04 00 04 00 0e 00 bb 00 00 00 00 02 02 00")),
            None
        );
    }

    #[test]
    fn hosts_are_read_up_to_the_count() {
        let expected = vec![BdAddr::from(OWN), BdAddr::from(PEER)];
        assert_eq!(hosts(&hosts_of(&[OWN, PEER])), Some(expected));
        assert_eq!(hosts(&hosts_of(&[])), Some(Vec::new()));
    }

    #[test]
    fn a_host_that_left_or_still_joins_is_not_connected() {
        for state in [0x00, 0x01] {
            let listed = hosts_with_state(&[(OWN, 0x02), (PEER, state)]);
            assert_eq!(hosts(&listed), Some(vec![BdAddr::from(OWN)]));
        }
    }

    #[test]
    fn a_cut_host_entry_is_none() {
        let mut cut = hosts_of(&[OWN, PEER]);
        cut.pop();
        assert_eq!(hosts(&cut), None);
    }

    #[test]
    fn only_a_received_message_with_the_key_asks_to_yield() {
        assert_eq!(asks_to_yield(&yield_request(PEER)), Some(Yield::Taken));
        assert_eq!(asks_to_yield(&routed_request(PEER)), Some(Yield::Routed));
        assert_eq!(
            asks_to_yield(&hex("04 00 04 00 11 00 bb 00 00 00 00 02")),
            None
        );
        let [sent, _] = announcements(BdAddr::from(OWN), BdAddr::from(PEER));
        assert_eq!(asks_to_yield(&sent), None);
    }

    #[test]
    fn the_announcements_have_the_captured_layout() {
        let [playback, presence] = announcements(BdAddr::from(OWN), BdAddr::from(PEER));
        let start = hex("04 00 04 00 10 00 bb 00 00 00 00 02 68 00 01 e5 4a");
        assert_eq!(playback.get(..start.len()), Some(&*start));
        assert_eq!(playback.len(), 14 + 0x68);
        assert!(playback.ends_with(b"AudioCategory\x30\x64"));
        let mut expected = hex("04 00 04 00 10 00 bb 00 00 00 00 02 4e 00 01 e5");
        for part in [
            &b"\x48idleTime\x08"[..],
            b"\x47newTipi\x01",
            b"\x49btAddress\x5102:00:00:00:00:AA",
            b"\x46btName\x43Mac",
            b"\x50nearbyAudioScore\x0e",
        ] {
            expected.extend_from_slice(part);
        }
        assert_eq!(presence, expected);
    }

    proptest! {
        #[test]
        fn any_bytes_never_panic(sdu in proptest::collection::vec(any::<u8>(), 0..INPUT_BOUND)) {
            let _read = (source(&sdu), hosts(&sdu), asks_to_yield(&sdu));
        }
    }
}
