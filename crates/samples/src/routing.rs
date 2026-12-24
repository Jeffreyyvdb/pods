//! Synthetic routing packets: the connected hosts, the host whose audio plays, and another host's request to give it up.

use super::packet;

const OPCODE_SOURCE: u16 = 0x000e;
const OPCODE_RECEIVED: u16 = 0x0011;
const OPCODE_HOSTS: u16 = 0x002e;
const HOST_CONNECTED: u8 = 0x02;
/// The byte after each host's state, as one connected host was seen to have it.
const HOST_FLAG: u8 = 0x01;

/// `04 00 04 00 0e 00`, the host's address reversed, then the state: `00` none, `01` a call, `02` media.
#[must_use]
pub fn source_of(host: [u8; 6], state: u8) -> Vec<u8> {
    let mut body: Vec<u8> = host.into_iter().rev().collect();
    body.push(state);
    packet(OPCODE_SOURCE, &body)
}

/// As `hosts_with_state`, every host connected.
#[must_use]
pub fn hosts_of(hosts: &[[u8; 6]]) -> Vec<u8> {
    let connected: Vec<_> = hosts.iter().map(|&host| (host, HOST_CONNECTED)).collect();
    hosts_with_state(&connected)
}

/// `04 00 04 00 2e 00 00 00`, the count, then each host's address, its state (`00` left, `01` joining, `02` connected) and a flag byte.
#[must_use]
pub fn hosts_with_state(hosts: &[([u8; 6], u8)]) -> Vec<u8> {
    let mut body = vec![0x00, 0x00, u8::try_from(hosts.len()).unwrap_or(u8::MAX)];
    for (host, state) in hosts {
        body.extend(host);
        body.extend([*state, HOST_FLAG]);
    }
    packet(OPCODE_HOSTS, &body)
}

/// As an iPhone sends it when it starts to play: `{"localscore": 13, "reason": "Hijackv2", "audioRoutingScore": 301, "audioRoutingSetOwnershipToFalse": true, "remotescore": 165}`.
#[must_use]
pub fn yield_request(host: [u8; 6]) -> Vec<u8> {
    let mut body: Vec<u8> = host.into_iter().rev().collect();
    body.extend(b"\x62\x00\x01\xe5\x4alocalscore\x30\x0dFreasonHHijackv2QaudioRoutingScore1-\x01\x5faudioRoutingSetOwnershipToFalse\x01Kremotescore\x30\xa5");
    packet(OPCODE_RECEIVED, &body)
}

/// As an iPhone sends it when the pods are put on: `{"audioRoutingSetOwnershipToFalse": true, "reason": "RoutedToBluetooth"}`.
#[must_use]
pub fn routed_request(host: [u8; 6]) -> Vec<u8> {
    let mut body: Vec<u8> = host.into_iter().rev().collect();
    body.extend(
        b"\x3c\x00\x01\xe2\x5faudioRoutingSetOwnershipToFalse\x01FreasonQRoutedToBluetooth",
    );
    packet(OPCODE_RECEIVED, &body)
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOST: [u8; 6] = [0x02, 0x00, 0x00, 0x00, 0x00, 0xbb];

    #[test]
    fn each_packet_has_its_documented_layout() {
        let source = [
            0x04, 0x00, 0x04, 0x00, 0x0e, 0x00, 0xbb, 0x00, 0x00, 0x00, 0x00, 0x02, 0x02,
        ];
        assert_eq!(source_of(HOST, 0x02), source);
        let hosts = [
            0x04, 0x00, 0x04, 0x00, 0x2e, 0x00, 0x00, 0x00, 0x01, 0x02, 0x00, 0x00, 0x00, 0x00,
            0xbb, 0x02, 0x01,
        ];
        assert_eq!(hosts_of(&[HOST]), hosts);
        let request = [
            0x04, 0x00, 0x04, 0x00, 0x11, 0x00, 0xbb, 0x00, 0x00, 0x00, 0x00, 0x02,
        ];
        assert!(yield_request(HOST).starts_with(&request));
        assert!(routed_request(HOST).starts_with(&request));
    }
}
