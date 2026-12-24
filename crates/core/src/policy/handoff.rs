//! Shares the pods with another host: claims their audio when a player starts here, and pauses here when the other host takes it.

use pods_proto::addr::BdAddr;

use super::Fact;
use super::audio::AudioFact;
use crate::link::{Routing, Signal};
use crate::state::State;

/// What the desktop's media players did, as far as sharing the pods goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Playback {
    /// A player that was not playing now is.
    Started,
    /// The last playing player stopped or left.
    Stopped,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HandoffRequest {
    /// Introduce this host, `own`, to `peer`, which shares the pods only with hosts it knows of.
    Announce {
        own: BdAddr,
        peer: BdAddr,
    },
    Claim,
    Release,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Step {
    Ask(HandoffRequest),
    /// Pause here without remembering the players, as the other host has the audio now.
    Yield,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum Ownership {
    #[default]
    Released,
    /// Asked for, and the pods have yet to confirm it.
    Claimed,
    Owned,
}

/// Does nothing while the pods report no other host, so a desktop that has them alone sends nothing new.
#[derive(Debug, Default)]
pub(super) struct Handoff {
    peers: Vec<BdAddr>,
    ownership: Ownership,
    /// The last source the pods named is another host that plays.
    peer_plays: bool,
    /// A player started on this link and has not stopped or yielded since.
    playing: bool,
    /// The pods' sink is the default one.
    sink: bool,
}

impl Handoff {
    pub(super) fn step(&mut self, state: &State, fact: &Fact) -> Vec<Step> {
        let mut steps = Vec::new();
        match fact {
            // Playback that outlives a reconnect claims nothing, as the pods may have moved on meanwhile.
            Fact::Link(Signal::Down | Signal::Lost { .. }) => {
                *self = Self {
                    sink: self.sink,
                    ..Self::default()
                };
            }
            Fact::Link(Signal::Routing(routing)) => self.routing(routing, &mut steps),
            // Playback from before the link came up claims nothing either: the pods have yet to say whose audio plays.
            Fact::Playback(Playback::Started) => self.playing = state.connected,
            Fact::Playback(Playback::Stopped) => self.playing = false,
            Fact::Audio(AudioFact::Sink(sink)) => {
                self.sink = sink.as_ref().is_some_and(|sink| sink.is_default);
            }
            Fact::Audio(AudioFact::Down) => self.sink = false,
            Fact::Link(
                Signal::Up { .. } | Signal::Keys(_) | Signal::Uplink(_) | Signal::Awareness(_),
            )
            | Fact::Changed
            | Fact::Sleep(_)
            | Fact::Tick
            | Fact::Audio(_)
            | Fact::Paused(..)
            | Fact::PauseCut(_)
            | Fact::Advert(_)
            | Fact::Monitor(_)
            | Fact::Mic(_)
            | Fact::Dictation(_)
            | Fact::Exit => {}
        }
        steps.extend(self.settle(state).map(Step::Ask));
        steps
    }

    fn routing(&mut self, routing: &Routing, steps: &mut Vec<Step>) {
        match routing {
            Routing::Hosts { own, peers } => {
                let new = peers.iter().filter(|peer| !self.peers.contains(peer));
                steps.extend(
                    new.map(|&peer| Step::Ask(HandoffRequest::Announce { own: *own, peer })),
                );
                // A new link starts out released, so the other host's playback is not cut by this one connecting.
                if self.peers.is_empty() && !peers.is_empty() {
                    steps.push(Step::Ask(HandoffRequest::Release));
                }
                self.peers.clone_from(peers);
            }
            Routing::PeerPlays(plays) => {
                let took = *plays && !self.peer_plays;
                self.peer_plays = *plays;
                // corner: the other host can take the audio without asking, which leaves playback here unheard.
                if took && self.playing {
                    self.lose(steps);
                }
            }
            Routing::Owned(true) => {
                if self.ownership == Ownership::Claimed {
                    self.ownership = Ownership::Owned;
                }
            }
            // The answer to a release finds nothing owned, and one that crosses a claim is older than it.
            Routing::Owned(false) => {
                if self.ownership == Ownership::Owned {
                    self.lose(steps);
                }
            }
            Routing::YieldAsked => {
                self.lose(steps);
                // Sent even when nothing is owned: the other host waits for the pods to pass it on.
                steps.push(Step::Ask(HandoffRequest::Release));
            }
        }
    }

    fn lose(&mut self, steps: &mut Vec<Step>) {
        self.ownership = Ownership::Released;
        self.playing = false;
        if self.sink {
            steps.push(Step::Yield);
        }
    }

    fn settle(&mut self, state: &State) -> Option<HandoffRequest> {
        let wanted = self.playing && self.sink && !self.peers.is_empty();
        match self.ownership {
            Ownership::Released if wanted && !self.peer_plays && worn(state) => {
                self.ownership = Ownership::Claimed;
                Some(HandoffRequest::Claim)
            }
            Ownership::Claimed | Ownership::Owned if !wanted => {
                self.ownership = Ownership::Released;
                Some(HandoffRequest::Release)
            }
            Ownership::Released | Ownership::Claimed | Ownership::Owned => None,
        }
    }
}

/// A model that reports no wear counts as worn.
fn worn(state: &State) -> bool {
    state.ear.any_in_ear() || !state.capabilities().ear_detection
}

#[cfg(test)]
mod tests;
