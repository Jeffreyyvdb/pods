//! What the link tells the rest of the daemon, and which host this machine is to each device.

use std::time::Duration;

use pods_proto::addr::BdAddr;
use pods_proto::awareness::Awareness;
use pods_proto::routing::Yield;
use pods_proto::uplink::UplinkState;

use super::SavedKeys;
use super::ladder::KNOWN_MAX;

/// A moment of the link that other parts of the daemon act on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Signal {
    /// The link entered `Up`.
    Up { device: BdAddr },
    /// The link left `Up` for any phase but `Stopped`; a later `Lost` carries this step's time as its `down_at`.
    Down,
    /// The device was reset; `down_at` is when its link last left `Up` since the reset before, `None` if it never came up.
    Lost {
        device: BdAddr,
        down_at: Option<Duration>,
        worn_on_link: bool,
    },
    /// The pods answered the proximity keys request.
    Keys(SavedKeys),
    /// The pods said whether their uplink runs, which they also do before the link is up.
    Uplink(UplinkState),
    /// The pods reported a Conversation Awareness level.
    Awareness(Awareness),
    /// The pods said something about the hosts that share them.
    Routing(Routing),
}

/// What the pods say about the hosts connected to them; none of it is reported until this host's own address is known.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Routing {
    /// This host and every other one connected.
    Hosts { own: BdAddr, peers: Vec<BdAddr> },
    /// Whether the audio the pods play comes from another host.
    PeerPlays(bool),
    /// Whether this host owns the audio.
    Owned(bool),
    /// Another host asks this one to give up the audio.
    YieldAsked(Yield),
}

/// This machine as one device sees it, through the adapter that holds that device.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Host {
    pub own: BdAddr,
    /// The adapter bears Apple's identity, under which the pods hold a second host.
    pub shares: bool,
}

/// The host this machine is to each device, as two devices can sit on two adapters.
#[derive(Debug, Default)]
pub(crate) struct Hosts(Vec<(BdAddr, Host)>);

impl Hosts {
    /// Past `KNOWN_MAX` the device named longest ago is forgotten.
    pub(crate) fn note(&mut self, device: BdAddr, host: Host) {
        self.0.retain(|(known, _)| *known != device);
        if self.0.len() >= KNOWN_MAX {
            self.0.remove(0);
        }
        self.0.push((device, host));
    }

    pub(crate) fn of(&self, device: BdAddr) -> Option<Host> {
        let mut hosts = self.0.iter();
        hosts
            .find(|(known, _)| *known == device)
            .map(|(_, host)| *host)
    }
}
