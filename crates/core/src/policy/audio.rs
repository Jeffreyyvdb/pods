//! The desktop's audio server: which device's sink the adapter follows, what it reports, and what `audio_server` reads.

use std::time::Duration;

use pods_proto::addr::BdAddr;

use super::Fact;
use crate::link::Signal;
use crate::state::AudioServer;

/// How `PipeWire` names a Bluetooth device's output, before the address.
const SINK_PREFIX: &str = "bluez_output.";

/// `bluez_output.` then the address in capitals with underscores, as `bluez_output.02_00_00_00_00_01`.
#[must_use]
pub fn sink_prefix(device: BdAddr) -> String {
    format!("{SINK_PREFIX}{}", device_suffix(device))
}

/// The audio server names the Bluetooth card using the same address as its sink.
#[must_use]
pub fn card_name(device: BdAddr) -> String {
    format!("bluez_card.{}", device_suffix(device))
}

fn device_suffix(device: BdAddr) -> String {
    let groups: Vec<String> = device
        .octets()
        .iter()
        .map(|octet| format!("{octet:02X}"))
        .collect();
    groups.join("_")
}

/// A judgment: a server slower than this is treated as gone.
pub const AUDIO_CALL_TIMEOUT_MS: u64 = 2000;

/// The measured form of the pause between a sink's suspend and its resume.
pub const RESTORE_HOLD_MS: u64 = 300;

/// A judgment over a normal link's card at about 3 s and its transport at about 4 s: a card missing this long does not come by itself.
pub const AUDIO_ASK_GRACE_MS: u64 = 8000;

/// A volume as the desktop shows it, 0 to 100.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Percent(u8);

impl Percent {
    /// The top of the scale; a boosted sink reads as this.
    pub const FULL: Self = Self(100);

    #[must_use]
    pub const fn new(value: u8) -> Option<Self> {
        if value <= Self::FULL.0 {
            Some(Self(value))
        } else {
            None
        }
    }

    #[must_use]
    pub const fn get(self) -> u8 {
        self.0
    }
}

/// What the adapter learned of the audio server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioFact {
    Up,
    Down,
    /// `None`: the followed device has no sink.
    Sink(Option<SinkFact>),
    /// The restore asked for under this id is done, or kept owed while the server is down.
    Restored(RestoreId),
    /// Told when it changes; `Down` reads as none.
    Recorders(Recorders),
    /// At least one recording stream is attached to a non-monitor source.
    Recording(bool),
    /// The sink changed outside a Conversation Awareness volume write.
    VolumeAdjusted,
    /// A volume request finished with no channel write or remaining restore owed.
    VolumeSkipped(VolumeStamp),
    /// A program asks to keep capture ready.
    Hint(bool),
    /// The followed card has an active headset profile.
    Headset(bool),
    /// The followed device has a card, told at each connection's first card read and when it changes.
    Card(bool),
}

/// The record streams on the microphone's source: Superwhisper's, and every other program's.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Recorders {
    pub dictation: u8,
    pub other: u8,
}

/// Which restore an answer is for, so a late answer to an earlier one finishes nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RestoreId(pub(super) u32);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SinkFact {
    pub index: u32,
    pub is_default: bool,
    pub volume: Percent,
    pub state: SinkState,
    pub volume_stamp: VolumeStamp,
}

/// The sink's lifetime and the last volume request handled before a reading.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct VolumeStamp {
    pub epoch: u64,
    pub writes: u64,
}

/// Only `Suspended`, or no sink at all, lets a STOP out while a bud is worn; an idle sink can still hold a started stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SinkState {
    Running,
    Idle,
    Suspended,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioRequest {
    /// `None` closes the connection.
    Follow(Option<BdAddr>),
    /// Changes the followed sink's volume without interrupting its streams.
    SetVolume(Percent, VolumeStamp),
    /// Restores the precise channel levels saved by the adapter.
    RestoreVolume(Percent, VolumeStamp),
    /// Suspends and resumes the followed device's sink, so a stream the uplink's end broke is opened again.
    Restore(RestoreId),
    /// A START went out, so a restore still owed is dropped: the newest intent wins.
    CancelRestore,
    /// Makes another sink the default one, if the followed sink is it and there is another.
    MoveAside,
    /// Undoes `MoveAside`, unless the user has chosen another default sink since.
    MoveBack,
}

/// The connection follows a device from its link coming up to the device's reset, so a channel retry keeps it.
pub(super) fn follow(signal: &Signal) -> Option<AudioRequest> {
    match signal {
        Signal::Up { device } => Some(AudioRequest::Follow(Some(*device))),
        Signal::Lost { .. } => Some(AudioRequest::Follow(None)),
        Signal::Down
        | Signal::Keys(_)
        | Signal::Uplink(_)
        | Signal::Awareness(_)
        | Signal::Routing(_) => None,
    }
}

/// The linked device's card, as far as asking BlueZ for its audio goes: missing for the whole grace, then asked once a link session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum Card {
    /// Not read since the link came up or the server was last lost.
    #[default]
    Unknown,
    Listed,
    /// Missing without a break since `since`.
    Missing {
        since: Duration,
    },
    /// Missing for the whole grace, so asked for once a bud is worn.
    Overdue,
    /// Asked for in this link session, which nothing but the next link up undoes.
    Asked,
}

impl Card {
    pub(super) fn step(&mut self, fact: &Fact, server: AudioServer, now: Duration) {
        *self = match (*self, fact) {
            (_, Fact::Link(Signal::Up { .. })) => Self::Unknown,
            (Self::Asked, _) => Self::Asked,
            // A lost link folds to Idle, a new link and a server loss to Down, so only an Up server can hold a card reading.
            _ if server != AudioServer::Up => Self::Unknown,
            (_, Fact::Audio(AudioFact::Card(true))) => Self::Listed,
            (Self::Unknown | Self::Listed, Fact::Audio(AudioFact::Card(false))) => {
                Self::Missing { since: now }
            }
            (Self::Missing { since }, _) if now >= grace_end(since) => Self::Overdue,
            (card, _) => card,
        };
    }

    pub(super) fn deadline(self) -> Option<Duration> {
        match self {
            Self::Missing { since } => Some(grace_end(since)),
            Self::Unknown | Self::Listed | Self::Overdue | Self::Asked => None,
        }
    }
}

fn grace_end(since: Duration) -> Duration {
    since.saturating_add(Duration::from_millis(AUDIO_ASK_GRACE_MS))
}

/// `down` from the link's up until the adapter reports the server, `idle` from its loss, when a late report is dropped.
#[must_use]
pub fn server_after(was: AudioServer, fact: &Fact) -> AudioServer {
    match fact {
        Fact::Link(Signal::Up { .. }) => AudioServer::Down,
        Fact::Link(Signal::Lost { .. }) => AudioServer::Idle,
        Fact::Audio(AudioFact::Up) if was != AudioServer::Idle => AudioServer::Up,
        Fact::Audio(AudioFact::Down) if was != AudioServer::Idle => AudioServer::Down,
        Fact::Link(
            Signal::Down
            | Signal::Keys(_)
            | Signal::Uplink(_)
            | Signal::Awareness(_)
            | Signal::Routing(_),
        )
        | Fact::Audio(_)
        | Fact::Advert(_)
        | Fact::Monitor(_)
        | Fact::Changed
        | Fact::Sleep(_)
        | Fact::Tick
        | Fact::Paused(..)
        | Fact::PauseCut(_)
        | Fact::Playback(_)
        | Fact::Mic(_)
        | Fact::Dictation(_)
        | Fact::Exit => was,
    }
}

#[cfg(test)]
mod tests;
