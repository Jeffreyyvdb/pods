//! Putting on another pair while the linked one is off, through the daemon and fake BlueZ.

use std::fs;

use pods_fake::Profile;
use pods_samples::Placed::{InEar, OutOfEar};
use pods_samples::advert::{Advert, HEADER_LEN, advert_of};
use pods_samples::{IDENTITY_KEY, PAYLOAD_KEY};
use zbus::OwnedVariant;

use super::support::advert::{HEADER, PAYLOAD, RANDOM, keys, ours};
use super::support::bluez::DeviceMethod;
use super::support::rig::{Device, Rig, named};
use super::support::{pause, wait_for};
use super::tests::{QUIET, wait_intake};

const SECOND_IDENTITY: [u8; 16] = [0x11; 16];
const STATUS_AT: usize = 5;
const CONNECTION_AT: usize = 10;
const OUT: u8 = 0x20;
const WORN: u8 = 0x22;

fn second_advert(status: u8) -> Advert {
    let mut header: [u8; HEADER_LEN] = HEADER;
    header[STATUS_AT] = status;
    header[CONNECTION_AT] = 0x00;
    advert_of(header, PAYLOAD, &keys(SECOND_IDENTITY), RANDOM)
}

/// Links `device`, waits until its keys lead the file, and leaves it linked.
fn link(rig: &Rig, device: &Device) {
    rig.link_up(device);
    rig.wait_status("the linked pair", |status| {
        status["connected"] == true && named(status)
    });
    let hex = device
        .address
        .octets()
        .map(|octet| format!("{octet:02x}"))
        .concat();
    wait_for("the pair's keys first in the file", || {
        let text = fs::read_to_string(rig.session().keys_file()).ok()?;
        let file: serde_json::Value = serde_json::from_str(&text).ok()?;
        (file["device"] == hex.as_str()).then_some(())
    });
}

fn asked(rig: &Rig, method: &DeviceMethod, device: &Device) -> usize {
    let calls = rig.bluez().calls();
    calls
        .iter()
        .filter(|call| **call == device.call(method.clone()))
        .count()
}

/// Both pairs were linked once, and the first one is linked now.
fn two_known() -> (Rig, Device, Device) {
    let mut rig = Rig::new();
    rig.bluez().add_monitor_manager(rig.adapter());
    let first = rig.add_pods(Profile {
        keys: Some((IDENTITY_KEY, PAYLOAD_KEY)),
        ..Profile::default()
    });
    let second = rig.add_pods(Profile {
        keys: Some((SECOND_IDENTITY, PAYLOAD_KEY)),
        ..Profile::default()
    });
    rig.start();
    link(&rig, &second);
    rig.disconnect();
    wait_intake(&rig, "listening");
    link(&rig, &first);
    (rig, first, second)
}

#[test]
fn a_pair_put_on_while_the_linked_one_is_off_takes_over() {
    let (rig, first, second) = two_known();
    first.pods.set_ear(OutOfEar, OutOfEar);
    wait_intake(&rig, "listening");
    let out = second_advert(OUT);
    let advertiser = rig.bluez().advertise(&out.address, &out.data);
    pause(QUIET);
    assert_eq!(asked(&rig, &DeviceMethod::Disconnect, &first), 0);
    advertiser.update(&second_advert(WORN).data);
    wait_for("the first pair let go", || {
        (asked(&rig, &DeviceMethod::Disconnect, &first) == 1).then_some(())
    });
    wait_for("the second pair connected", || {
        (asked(&rig, &DeviceMethod::Connect, &second) == 1).then_some(())
    });
    rig.wait_status("the second pair linked", |status| {
        status["connected"] == true && named(status)
    });
    assert_eq!(rig.dials().last().unwrap().device, second.address);
    rig.finish();
}

#[test]
fn a_pair_put_on_while_the_linked_one_is_worn_changes_nothing() {
    let (rig, first, second) = two_known();
    first.pods.set_ear(OutOfEar, OutOfEar);
    wait_intake(&rig, "listening");
    first.pods.set_ear(InEar, OutOfEar);
    wait_intake(&rig, "paused");
    let worn = second_advert(WORN);
    let _advertiser = rig.bluez().advertise(&worn.address, &worn.data);
    pause(QUIET);
    assert_eq!(asked(&rig, &DeviceMethod::Disconnect, &first), 0);
    assert_eq!(asked(&rig, &DeviceMethod::Connect, &second), 0);
    rig.finish();
}

#[test]
fn a_pair_put_on_while_the_previous_one_is_in_grace_takes_over() {
    let (rig, first, second) = two_known();
    // Only one bud reported out before the case closed, so `any_in_ear()` is still true on drop.
    first.pods.set_ear(InEar, OutOfEar);
    rig.wait_status("one bud in ear", |status| {
        (status["left"]["in_ear"] == true) ^ (status["right"]["in_ear"] == true)
    });
    let calls_before = asked(&rig, &DeviceMethod::Connect, &first);
    rig.bluez().emit_disconnected(
        &first.path,
        "org.bluez.Reason.Remote",
        "Connection terminated by remote host",
    );
    rig.bluez()
        .set(&first.path, "Connected", OwnedVariant::from(false));
    wait_intake(&rig, "listening");

    // A stale worn advert from the dropped pair arrives during grace, then the second pair is put on.
    let mut first_header: [u8; HEADER_LEN] = HEADER;
    first_header[STATUS_AT] = WORN;
    first_header[CONNECTION_AT] = 0x00;
    let stale = ours(first_header, PAYLOAD);
    let _stale_adv = rig.bluez().advertise(&stale.address, &stale.data);

    let out = second_advert(OUT);
    let advertiser = rig.bluez().advertise(&out.address, &out.data);
    pause(QUIET);
    advertiser.update(&second_advert(WORN).data);

    wait_for("the second pair connected during grace", || {
        (asked(&rig, &DeviceMethod::Connect, &second) == 1).then_some(())
    });
    rig.wait_status("the second pair linked", |status| {
        status["connected"] == true && named(status)
    });
    assert_eq!(rig.dials().last().unwrap().device, second.address);
    assert_eq!(
        asked(&rig, &DeviceMethod::Connect, &first),
        calls_before,
        "the dropped pair was not dialed again"
    );
    rig.finish();
}
