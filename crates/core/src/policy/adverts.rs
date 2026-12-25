//! The pods' adverts while no link is up: when the advert monitor is wanted, and what an advert from our own pods sets.

mod beside;

use std::time::Duration;

use pods_proto::addr::BdAddr;
use pods_proto::battery::{BatteryReport, Charge};
use pods_proto::keys::ProximityKeys;
use pods_proto::model::{Product, product};
use pods_proto::proximity::{self, ADVERT_LEN, ConnectionState, Lid};

use super::Effect;
use crate::case_memory;
use crate::link::{Host, Hosts, SavedKeys, Signal};
use crate::state::{AdvertIntake, LidState, State};
use beside::Beside;

const CONNECT_COOLDOWN_MS: u64 = 30_000;
const MANUAL_HOLD_CLEAR_MS: u64 = 10_000;
/// Backoff before reconnecting AirPods that dropped unexpectedly while worn; the first wait clears `ABSENT_GRACE` and BlueZ's own retries.
pub const WORN_DROP_BACKOFF_MS: [u64; 3] = [8_000, 16_000, 30_000];

/// The log line of a wear edge that dials nothing, followed by its reason: `link: worn, no connect: cooldown`.
pub const WORN_NO_CONNECT_LINE: &str = "link: worn, no connect";

/// An advert as BlueZ reported it: where it came from, and the first `ADVERT_LEN` bytes after Apple's company identifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sighting {
    pub address: BdAddr,
    pub data: [u8; ADVERT_LEN],
}

/// What BlueZ made of the monitor's registration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MonitorFact {
    Registered,
    /// Observation stopped while the monitor registers again.
    Interrupted,
    /// No adapter offers advert monitors, or each registration was refused.
    Unavailable,
}

impl MonitorFact {
    pub(super) const fn intake(self) -> AdvertIntake {
        match self {
            Self::Registered => AdvertIntake::Listening,
            Self::Interrupted => AdvertIntake::Paused,
            Self::Unavailable => AdvertIntake::Unavailable,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct WornDrop {
    device: BdAddr,
    since: Duration,
    /// A post-drop advert confirmed worn and disconnected, so the clock can retry if bytes stay unchanged.
    confirmed: bool,
    /// BlueZ has the device again, so the link machine's own ladder runs instead of the clock.
    suspended: bool,
}

/// The monitor is wanted while keys are held and the link is not up, and beside a linked pair that is off while another pair's keys are held.
#[derive(Debug, Default)]
pub(super) struct Adverts {
    /// The last linked pair first, one per device; the status shows only the first one's adverts.
    pairs: Vec<SavedKeys>,
    beside: Beside,
    /// From `Signal::Up` to `Signal::Down`, so a channel retry with the device still connected reads adverts.
    link_up: bool,
    was_worn: Option<bool>,
    last_connect: Option<Duration>,
    manual_hold: bool,
    out_since: Option<Duration>,
    worn_drop: Option<WornDrop>,
    /// Dials spent from `WORN_DROP_BACKOFF_MS`, kept over a cancelled recovery until `Up` or both buds are out.
    worn_drop_attempts: usize,
    /// The device a held advert showed worn and disconnected, so a late reason starts its recovery confirmed.
    pending_worn_confirm: Option<BdAddr>,
    /// The case percent the last advert decrypted, until the driver takes it.
    case_reading: Option<Charge>,
    /// Pods that share keep another host's connection when this one joins.
    hosts: Hosts,
    /// Why the last wear edge dialed nothing, until the policy logs it.
    skipped: Option<&'static str>,
}

impl Adverts {
    pub(super) fn new(pairs: impl IntoIterator<Item = SavedKeys>) -> Self {
        Self {
            pairs: pairs.into_iter().collect(),
            ..Self::default()
        }
    }

    /// The device the saved keys were bound to, when they record one.
    pub(super) fn device(&self) -> Option<BdAddr> {
        self.pairs.first().and_then(|saved| saved.device)
    }

    pub(super) fn note_host(&mut self, device: BdAddr, host: Host) {
        self.hosts.note(device, host);
    }

    pub(super) const fn take_case_reading(&mut self) -> Option<Charge> {
        self.case_reading.take()
    }

    pub(super) fn wanted(&self) -> bool {
        if self.link_up {
            self.beside.holder_off() && self.others().next().is_some()
        } else {
            !self.pairs.is_empty()
        }
    }

    /// Whether the monitor stays wanted beside the linked pods as `state` has them.
    pub(super) fn listens_beside(&self, state: &State) -> bool {
        beside::off(state) && self.others().next().is_some()
    }

    /// The pairs without the session: all but its device, or all but the last linked one from idle.
    fn others(&self) -> impl Iterator<Item = (BdAddr, &SavedKeys)> {
        let own = self.beside.holder().or_else(|| self.device());
        self.pairs
            .iter()
            .filter_map(|saved| Some((saved.device?, saved)))
            .filter(move |(device, _)| Some(*device) != own)
    }

    /// An advert of a pair without the session changes no reading; `true` when it was one.
    fn read_other(&mut self, sighting: &Sighting, now: Duration) -> bool {
        let other = self
            .others()
            .find(|(_, saved)| proximity::resolves(sighting.address, &saved.keys.identity));
        let Some((device, _)) = other else {
            return false;
        };
        if let Ok(advert) = proximity::parse(&sighting.data) {
            let shares = self.hosts.of(device).is_some_and(|host| host.shares);
            let open = shares || advert.connection == ConnectionState::Disconnected;
            let worn = advert.ear.any_in_ear();
            self.skipped = self.beside.sighted(device, worn, open, now);
        }
        true
    }

    /// The linked pods' ears changed, which can start or end listening beside them.
    pub(super) fn holder_changed(&mut self, state: &State) -> Option<Effect> {
        let was = self.wanted();
        self.beside.holder_changed(state);
        self.monitor_effect(was)
    }

    pub(super) fn listening(&mut self, monitor: MonitorFact, now: Duration) {
        let listening = monitor == MonitorFact::Registered && self.wanted();
        self.beside.listening(listening, now);
    }

    /// The pair to switch to now, if one was put on; switching ends any recovery of the old pair.
    pub(super) fn switch_due(&mut self, busy: bool, now: Duration) -> Option<BdAddr> {
        let device = self.beside.due(busy, now)?;
        self.cancel_recovery();
        self.worn_drop_attempts = 0;
        Some(device)
    }

    pub(super) fn cancel_switch(&mut self) {
        self.beside.cancel();
    }

    /// Whether the linked pods were asked to make room for another pair.
    pub(super) const fn making_room(&self) -> bool {
        self.beside.leaving()
    }

    pub(super) fn read(
        &mut self,
        state: &mut State,
        sighting: &Sighting,
        active_device: Option<BdAddr>,
        now: Duration,
    ) -> Option<BdAddr> {
        if self.read_other(sighting, now) {
            return None;
        }
        let saved = self.pairs.first().filter(|_| !self.link_up)?;
        // Legacy keys without an address can supply readings only while no device holds the link.
        if active_device.is_some_and(|device| saved.device != Some(device)) {
            return None;
        }
        let (in_case, connection, case_reading) = read(state, &saved.keys, sighting)?;
        self.case_reading = case_reading;
        state.advert_device = saved.device;
        if state.connected || state.advert_intake != AdvertIntake::Listening {
            return None;
        }
        let device = saved.device?;
        let worn = state.ear.any_in_ear();
        let shares = self.hosts.of(device).is_some_and(|host| host.shares);
        let open = shares || connection == ConnectionState::Disconnected;
        let edge = self.was_worn.replace(worn) == Some(false) && worn;
        self.clear_hold(worn, in_case, now);
        if !worn {
            self.cancel_recovery();
            self.worn_drop_attempts = 0;
        } else if !open {
            match &mut self.worn_drop {
                // It may be this host's own connection; a real drop changes the bytes, so a new advert confirms it.
                Some(drop) if drop.suspended => {
                    drop.confirmed = false;
                    self.pending_worn_confirm = None;
                }
                Some(_) | None => self.cancel_recovery(),
            }
        } else if self.manual_hold {
            self.pending_worn_confirm = Some(device);
        } else if let Some(drop) = &mut self.worn_drop
            && drop.device == device
            && !drop.suspended
        {
            drop.confirmed = true;
        }
        // Pods that just joined another host can refuse the first dial, and their adverts may not change again.
        if edge && shares && !self.manual_hold {
            self.worn_drop = Some(WornDrop {
                device,
                since: now,
                confirmed: true,
                suspended: false,
            });
        }
        let recover = self.worn_drop_due(device, now);
        let cooled = self.last_connect.is_none_or(|last| {
            now.saturating_sub(last) >= Duration::from_millis(CONNECT_COOLDOWN_MS)
        });
        let skipped = if !open {
            Some("the advert does not report disconnection")
        } else if self.manual_hold {
            Some("held after a disconnect")
        } else if !cooled {
            Some("cooldown")
        } else {
            None
        };
        if edge {
            self.skipped = skipped;
        }
        ((edge && skipped.is_none()) || recover).then_some(device)
    }

    /// Why the last wear edge dialed nothing, once.
    pub(super) const fn take_skipped(&mut self) -> Option<&'static str> {
        self.skipped.take()
    }

    pub(super) fn connect_attempted(&mut self, now: Duration) {
        self.last_connect = Some(now);
        if let Some(drop) = &mut self.worn_drop {
            drop.since = now;
            self.worn_drop_attempts = self.worn_drop_attempts.saturating_add(1);
        }
    }

    /// Whether the wait of the next attempt ended; the wait then starts over, so a busy link is asked once per wait.
    fn worn_drop_due(&mut self, device: BdAddr, now: Duration) -> bool {
        let Some(&wait_ms) = WORN_DROP_BACKOFF_MS.get(self.worn_drop_attempts) else {
            return false;
        };
        match &mut self.worn_drop {
            Some(drop)
                if drop.device == device
                    && !drop.suspended
                    && now.saturating_sub(drop.since) >= Duration::from_millis(wait_ms) =>
            {
                drop.since = now;
                true
            }
            Some(_) | None => false,
        }
    }

    /// The next worn-drop retry, once a post-drop advert confirmed worn and disconnected, or the next switch.
    pub(super) fn deadline(&self) -> Option<Duration> {
        self.recovery_deadline()
            .into_iter()
            .chain(self.beside.deadline())
            .min()
    }

    fn recovery_deadline(&self) -> Option<Duration> {
        if self.link_up || self.manual_hold || self.beside.switching() {
            return None;
        }
        let drop = self
            .worn_drop
            .filter(|drop| drop.confirmed && !drop.suspended)?;
        let &wait_ms = WORN_DROP_BACKOFF_MS.get(self.worn_drop_attempts)?;
        Some(drop.since.saturating_add(Duration::from_millis(wait_ms)))
    }

    /// Clock-driven worn-drop retry when bytes stayed unchanged after a confirmed worn, disconnected advert.
    pub(super) fn due(&mut self, state: &State, now: Duration) -> Option<BdAddr> {
        if self.link_up
            || self.manual_hold
            || self.beside.switching()
            || self.worn_drop.is_some_and(|drop| drop.suspended)
        {
            return None;
        }
        if state.connected || state.advert_intake != AdvertIntake::Listening {
            if let Some(drop) = &mut self.worn_drop {
                drop.confirmed = false;
            }
            return None;
        }
        let device = self.device()?;
        let drop = self.worn_drop.filter(|drop| drop.confirmed)?;
        if drop.device != device {
            return None;
        }
        self.worn_drop_due(device, now).then_some(device)
    }

    pub(super) fn worn_drop(&mut self, device: BdAddr, now: Duration) {
        if self.beside.switching() {
            return;
        }
        let confirmed = self.pending_worn_confirm == Some(device);
        self.manual_hold = false;
        self.interrupt_wear_observation();
        self.worn_drop = Some(WornDrop {
            device,
            since: now,
            confirmed,
            suspended: false,
        });
    }

    pub(super) fn manual_disconnect(&mut self) {
        self.beside.cancel();
        self.worn_drop = None;
        self.hold_for_disconnect();
    }

    /// Holds until a late reason arrives, with the suspended recovery that reason may resume kept as it is.
    pub(super) fn hold_for_disconnect(&mut self) {
        self.manual_hold = true;
        self.was_worn = None;
        self.out_since = None;
        self.pending_worn_confirm = None;
    }

    /// BlueZ connected `device`: its own recovery waits for the next drop, and another device's ends.
    pub(super) fn suspend_recovery(&mut self, device: BdAddr) {
        self.pending_worn_confirm = None;
        self.worn_drop = self
            .worn_drop
            .filter(|drop| drop.device == device)
            .map(|drop| WornDrop {
                suspended: true,
                ..drop
            });
    }

    pub(super) fn has_suspended_recovery(&self, device: BdAddr) -> bool {
        self.worn_drop
            .is_some_and(|drop| drop.device == device && drop.suspended)
    }

    /// Ends the hold and starts the wait of the next attempt over; only a late reason promotes a held advert.
    pub(super) fn resume_recovery(
        &mut self,
        device: BdAddr,
        now: Duration,
        from_late_reason: bool,
    ) {
        if let Some(drop) = &mut self.worn_drop
            && drop.device == device
            && drop.suspended
        {
            if from_late_reason {
                drop.confirmed |= self.pending_worn_confirm == Some(device);
            }
            drop.suspended = false;
            drop.since = now;
            self.manual_hold = false;
            self.was_worn = None;
            self.out_since = None;
            self.pending_worn_confirm = None;
        }
    }

    pub(super) fn cancel_recovery(&mut self) {
        self.worn_drop = None;
        self.pending_worn_confirm = None;
    }

    pub(super) fn cancel_recovery_for(&mut self, device: BdAddr) {
        if self.worn_drop.is_some_and(|drop| drop.device == device) {
            self.worn_drop = None;
            self.worn_drop_attempts = 0;
        }
        if self.pending_worn_confirm == Some(device) {
            self.pending_worn_confirm = None;
        }
    }

    pub(super) const fn manual_disconnect_held(&self) -> bool {
        self.manual_hold
    }

    pub(super) fn interrupt_wear_observation(&mut self) {
        self.was_worn = None;
        self.out_since = None;
        self.pending_worn_confirm = None;
        if let Some(drop) = &mut self.worn_drop {
            drop.confirmed = false;
        }
    }

    fn clear_hold(&mut self, worn: bool, in_case: bool, now: Duration) {
        if !self.manual_hold {
            return;
        }
        if !worn {
            self.out_since.get_or_insert(now);
        }
        if (!worn && in_case)
            || self.out_since.is_some_and(|since| {
                now.saturating_sub(since) >= Duration::from_millis(MANUAL_HOLD_CLEAR_MS)
            })
        {
            self.manual_hold = false;
            self.out_since = None;
        } else if worn {
            self.out_since = None;
        }
    }

    /// `Effect::Monitor` exactly when the signal changes whether the monitor is wanted.
    pub(super) fn follow(&mut self, signal: &Signal, now: Duration) -> Option<Effect> {
        let was = self.wanted();
        self.beside.follow(signal, now);
        match signal {
            Signal::Up { device } => {
                let linked = self
                    .pairs
                    .iter()
                    .position(|saved| saved.device == Some(*device));
                if let Some(at) = linked {
                    let saved = self.pairs.remove(at);
                    self.pairs.insert(0, saved);
                }
                self.link_up = true;
                self.manual_hold = false;
                self.worn_drop = None;
                self.worn_drop_attempts = 0;
                self.interrupt_wear_observation();
            }
            Signal::Down => self.link_up = false,
            Signal::Lost { .. } | Signal::Uplink(_) | Signal::Awareness(_) | Signal::Routing(_) => {
            }
            Signal::Keys(keys) => {
                if self.pairs.first() != Some(keys) {
                    self.interrupt_wear_observation();
                }
                keys.clone().keep_first(&mut self.pairs);
            }
        }
        self.monitor_effect(was)
    }

    fn monitor_effect(&mut self, was: bool) -> Option<Effect> {
        let wanted = self.wanted();
        if wanted == was {
            return None;
        }
        // The next registration starts listening afresh.
        self.beside.listening(false, Duration::ZERO);
        Some(Effect::Monitor(wanted))
    }
}

/// Updates status from a resolved proximity advert and returns case evidence, the connection state and the decrypted case.
fn read(
    state: &mut State,
    keys: &ProximityKeys,
    sighting: &Sighting,
) -> Option<(bool, ConnectionState, Option<Charge>)> {
    if !proximity::resolves(sighting.address, &keys.identity) {
        return None;
    }
    let advert = proximity::parse(&sighting.data).ok()?;
    if let Product::AirPods(model) = product(advert.product) {
        state.model = model;
    }
    let headset = state.model.capabilities().is_headset;
    let opened = proximity::open(&advert.sealed, &keys.payload);
    let decrypted = BatteryReport::parse_decrypted(
        &opened,
        advert.primary_left,
        advert.this_pod_in_case,
        headset,
    );
    let mut both_charging = false;
    let mut exact_case = None;
    if let Ok(report) = decrypted {
        both_charging = [report.batteries.left, report.batteries.right]
            .into_iter()
            .all(|charge| charge.is_some_and(|charge| charge.charging));
        exact_case = report.batteries.case;
        state.batteries.apply(&report);
        state.primary = report.primary.or(state.primary);
    }
    // A headset has no case, and its nibble reads 0 rather than the unknown 15.
    if !headset
        && exact_case.is_none()
        && let Some(tenths) = advert.case
    {
        state.batteries.case = Some(coarse_case(state.batteries.case, tenths));
    }
    state.ear = advert.ear;
    state.lid_state = match advert.lid {
        Lid::Open => LidState::Open,
        Lid::Closed => LidState::Closed,
        Lid::Unknown => LidState::Unknown,
    };
    let in_case = advert.this_pod_in_case && (advert.lid == Lid::Closed || both_charging);
    Some((in_case, advert.connection, exact_case))
}

/// Assumes the clear nibble is the percent's tens digit, so a held reading in the same ten keeps its level and takes only the charging flag.
fn coarse_case(held: Option<Charge>, tenths: Charge) -> Charge {
    match held {
        Some(held) if case_memory::same_ten(held.level, tenths.level) => Charge {
            charging: tenths.charging,
            ..held
        },
        Some(_) | None => tenths,
    }
}

#[cfg(test)]
mod tests;
