//! Support tests: when a pair put on beside the linked one is asked for, on the policy as the driver steps it.

use std::time::Duration;

use pods_proto::addr::BdAddr;
use pods_proto::ear::EarReport;
use pods_proto::keys::{Key, ProximityKeys};
use pods_proto::model::Model;
use pods_samples::PAYLOAD_KEY;
use pods_samples::advert::{HEADER_LEN, Keys, SEALED_LEN, advert_of};

use super::SILENT_MS;
use crate::link::{Host, SavedKeys, Signal};
use crate::policy::notices::Notice;
use crate::policy::tests::{device, sample_keys};
use crate::policy::{Effect, Fact, MonitorFact, Policy, Sighting, WORN_DROP_BACKOFF_MS};
use crate::state::{AdvertIntake, State};

const OTHER_IDENTITY: [u8; 16] = [0x11; 16];
const RANDOM: [u8; 3] = [0x40, 0x00, 0x01];
const OUT: u8 = 0x20;
const WORN: u8 = 0x22;
const FREE: u8 = 0x00;
const MUSIC: u8 = 0x05;

fn other() -> BdAddr {
    BdAddr::from([0x02, 0, 0, 0, 0, 0x02])
}

fn other_keys() -> SavedKeys {
    SavedKeys {
        keys: ProximityKeys {
            identity: Key::from_bytes(OTHER_IDENTITY),
            payload: Key::from_bytes(PAYLOAD_KEY),
        },
        device: Some(other()),
    }
}

fn ms(ms: u64) -> Duration {
    Duration::from_millis(ms)
}

/// The policy and the state it sees, with the driver's order of apply and step.
struct Desk {
    policy: Policy,
    state: State,
}

impl Desk {
    fn new() -> Self {
        Self {
            policy: Policy::new([sample_keys(), other_keys()]),
            state: State::default(),
        }
    }

    /// The first pair linked at 0, as `ear` reports it.
    fn linked(ear: EarReport) -> Self {
        let mut desk = Self::new();
        desk.state.connected = true;
        desk.state.model = Model::AirPodsMax2;
        drop(desk.fact(Fact::Link(Signal::Up { device: device() }), 0));
        drop(desk.ear(ear, 0));
        desk
    }

    /// The first pair linked and off, with the monitor registered.
    fn off() -> Self {
        let mut desk = Self::linked(EarReport::from_in_ear(false, false));
        drop(desk.fact(Fact::Monitor(MonitorFact::Registered), 0));
        desk
    }

    fn fact(&mut self, fact: Fact, at: u64) -> Vec<Effect> {
        self.policy.apply(&mut self.state, &fact);
        self.policy.step(&self.state, fact, ms(at))
    }

    fn ear(&mut self, ear: EarReport, at: u64) -> Vec<Effect> {
        self.state.ear = ear;
        self.fact(Fact::Changed, at)
    }

    fn lost(&mut self, at: u64) -> Vec<Effect> {
        self.state.connected = false;
        self.fact(
            Fact::Link(Signal::Lost {
                device: device(),
                down_at: Some(ms(at)),
                worn_on_link: true,
            }),
            at,
        )
    }

    /// The other pair's advert; its own readings never reach the state.
    fn see(&mut self, status: u8, connection: u8, at: u64) {
        let header: [u8; HEADER_LEN] = [
            0x07, 0x19, 0x01, 0x27, 0x20, status, 0x88, 0x0f, 0x00, 0x00, connection,
        ];
        let keys = Keys {
            identity: OTHER_IDENTITY,
            payload: PAYLOAD_KEY,
        };
        let advert = advert_of(header, [0; SEALED_LEN], &keys, RANDOM);
        let sighting = Sighting {
            address: advert.address.parse().unwrap(),
            data: advert.data,
        };
        let before = self.state.clone();
        let connect = self.policy.advert(&mut self.state, &sighting, None, ms(at));
        assert_eq!(connect, None);
        assert_eq!(self.state, before);
    }

    fn due(&mut self, at: u64) -> bool {
        let due = self.policy.switch_due(ms(at));
        assert!(due.is_none_or(|due| due == other()));
        due.is_some()
    }
}

#[test]
fn the_monitor_runs_beside_the_linked_pods_only_while_they_are_off() {
    let monitor = |effects: &[Effect], wanted| effects.contains(&Effect::Monitor(wanted));
    let mut desk = Desk::linked(EarReport::default());
    let off = desk.ear(EarReport::from_in_ear(false, false), 1);
    assert!(monitor(&off, true), "{off:?}");
    drop(desk.fact(Fact::Monitor(MonitorFact::Registered), 2));
    assert_eq!(desk.state.advert_intake, AdvertIntake::Listening);
    let on = desk.ear(EarReport::from_in_ear(true, false), 3);
    assert!(monitor(&on, false), "{on:?}");
    assert_eq!(desk.state.advert_intake, AdvertIntake::Paused);

    let mut lone = Desk::off();
    lone.policy = Policy::new([sample_keys()]);
    let up = Fact::Link(Signal::Up { device: device() });
    drop(lone.fact(up, 0));
    let off = lone.fact(Fact::Changed, 1);
    assert!(!monitor(&off, true), "one pair has nothing to listen for");
}

#[test]
fn a_pair_put_on_is_asked_for_until_it_links() {
    let mut desk = Desk::off();
    desk.see(OUT, FREE, 1);
    assert!(!desk.due(1));
    desk.see(WORN, FREE, 2);
    assert_eq!(desk.policy.deadline(), Some(ms(2)));
    assert!(desk.due(2));
    assert!(!desk.due(3), "asked once");
    let notices = desk.lost(1000);
    assert!(
        !notices.contains(&Effect::Notify(Notice::Disconnected)),
        "making room is no loss: {notices:?}"
    );
    assert!(desk.due(1000), "the way is free");
    assert!(!desk.due(1001));
    let retry = 1000 + WORN_DROP_BACKOFF_MS[1];
    assert!(desk.due(retry), "a refused connect is tried again");
    drop(desk.fact(Fact::Link(Signal::Up { device: other() }), retry + 1));
    assert_eq!(desk.policy.keyed_device(), Some(other()));
    assert!(!desk.due(retry + 100_000));
}

#[test]
fn worn_linked_pods_keep_the_session() {
    let mut desk = Desk::linked(EarReport::from_in_ear(true, true));
    desk.see(OUT, FREE, 1);
    desk.see(WORN, FREE, 2);
    assert!(!desk.due(2));
    // Pods that said nothing about their ears are not known to be off.
    let mut silent = Desk::linked(EarReport::default());
    silent.see(WORN, FREE, 1);
    assert!(!silent.due(1));
}

#[test]
fn taking_the_other_pair_off_or_the_linked_one_back_on_ends_the_switch() {
    let mut desk = Desk::off();
    desk.see(WORN, FREE, 1);
    desk.see(OUT, FREE, 2);
    assert!(!desk.due(2));
    desk.see(WORN, FREE, 3);
    drop(desk.ear(EarReport::from_in_ear(true, true), 4));
    assert!(!desk.due(4));
}

#[test]
fn a_pair_playing_from_another_host_is_joined_only_when_shared() {
    for shares in [false, true] {
        let mut desk = Desk::off();
        let own = BdAddr::from([0x02, 0, 0, 0, 0, 0xaa]);
        desk.policy.note_host(other(), Host { own, shares });
        desk.see(WORN, MUSIC, 1);
        assert_eq!(desk.due(1), shares);
    }
}

#[test]
fn a_pair_let_go_while_worn_is_not_taken_back_until_put_on_again() {
    let mut desk = Desk::off();
    drop(desk.ear(EarReport::from_in_ear(true, true), 1));
    drop(desk.lost(2));
    // The user moves the session to the second pair by hand, with the first one still on.
    desk.state.connected = true;
    desk.state.ear = EarReport::default();
    drop(desk.fact(Fact::Link(Signal::Up { device: other() }), 3));
    drop(desk.ear(EarReport::from_in_ear(false, false), 4));
    let first = |desk: &mut Desk, status: u8, at| {
        let header: [u8; HEADER_LEN] = [
            0x07, 0x19, 0x01, 0x27, 0x20, status, 0x88, 0x0f, 0x00, 0x00, FREE,
        ];
        let keys = Keys {
            identity: pods_samples::IDENTITY_KEY,
            payload: PAYLOAD_KEY,
        };
        let advert = advert_of(header, [0; SEALED_LEN], &keys, RANDOM);
        let sighting = Sighting {
            address: advert.address.parse().unwrap(),
            data: advert.data,
        };
        let connect = desk.policy.advert(&mut desk.state, &sighting, None, ms(at));
        assert_eq!(connect, None);
        desk.policy.switch_due(ms(at))
    };
    assert_eq!(first(&mut desk, WORN, 5), None);
    assert_eq!(first(&mut desk, OUT, 6), None);
    assert_eq!(first(&mut desk, WORN, 7), Some(device()));
}

#[test]
fn from_idle_only_a_pair_seen_off_or_newly_near_is_asked_for() {
    let listening = || {
        let mut desk = Desk::new();
        drop(desk.fact(Fact::Monitor(MonitorFact::Registered), 0));
        desk
    };
    let mut worn_all_along = listening();
    worn_all_along.see(WORN, FREE, 1);
    assert!(!worn_all_along.due(1));
    let mut put_on = listening();
    put_on.see(OUT, FREE, 1);
    put_on.see(WORN, FREE, 2);
    assert!(put_on.due(2));
    let mut newly_near = listening();
    newly_near.see(WORN, FREE, SILENT_MS);
    assert!(newly_near.due(SILENT_MS));
}

#[test]
fn a_disconnect_command_ends_the_switch() {
    let mut desk = Desk::off();
    desk.see(WORN, FREE, 1);
    desk.policy.manual_disconnect();
    assert!(!desk.due(1));
    assert_eq!(desk.policy.deadline(), None);
}

#[test]
fn a_pair_put_on_during_grace_takes_over_and_cancels_worn_drop_recovery() {
    // First pair is linked with one bud still reported in ear when it drops into grace (e.g. put straight in case).
    let mut desk = Desk::linked(EarReport::from_in_ear(true, false));
    desk.see(OUT, FREE, 1);
    desk.state.connected = false;
    drop(desk.fact(Fact::Link(Signal::Down), 2));
    desk.policy.worn_drop(device(), ms(2));
    drop(desk.fact(Fact::Monitor(MonitorFact::Registered), 3));

    // A stale worn advert from the dropped pair confirms worn-drop recovery.
    let stale_header: [u8; HEADER_LEN] = [
        0x07, 0x19, 0x01, 0x27, 0x20, WORN, 0x88, 0x0f, 0x00, 0x00, FREE,
    ];
    let stale_keys = Keys {
        identity: pods_samples::IDENTITY_KEY,
        payload: PAYLOAD_KEY,
    };
    let stale = advert_of(stale_header, [0; SEALED_LEN], &stale_keys, RANDOM);
    let stale_sighting = Sighting {
        address: stale.address.parse().unwrap(),
        data: stale.data,
    };
    assert_eq!(
        desk.policy
            .advert(&mut desk.state, &stale_sighting, Some(device()), ms(4)),
        None
    );

    // Putting the other pair on during grace must take over immediately, suppress the disconnect notice, and cancel recovery.
    desk.see(WORN, FREE, 5);
    assert_eq!(desk.policy.deadline(), Some(ms(5)));
    assert!(desk.due(5));
    let notices = desk.lost(5);
    assert!(
        !notices.contains(&Effect::Notify(Notice::Disconnected)),
        "making room during grace is no loss: {notices:?}"
    );
    assert!(desk.due(5), "idle now, ready to connect the new pair");
    let drop_due = 2 + WORN_DROP_BACKOFF_MS[0];
    assert_eq!(desk.policy.worn_drop_due(&desk.state, ms(drop_due)), None);
}

#[test]
fn a_worn_sighting_while_linked_pair_is_worn_does_not_block_switching_after_it_drops() {
    let mut desk = Desk::linked(EarReport::from_in_ear(true, true));
    desk.see(OUT, FREE, 1);
    desk.see(WORN, FREE, 2);
    assert!(!desk.due(2));

    // Once the linked pair drops, the other pair is still recognized as put on.
    desk.state.connected = false;
    drop(desk.fact(Fact::Link(Signal::Down), 3));
    desk.see(WORN, FREE, 4);
    assert!(desk.due(4));
}
