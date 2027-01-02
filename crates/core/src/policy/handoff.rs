//! Shares the pods with another host: claims their audio when a player starts here, and pauses here when the other host takes it.

use pods_proto::addr::BdAddr;
use pods_proto::routing::Yield;

use super::Fact;
use super::audio::{AudioFact, AudioRequest};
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
    /// The other host has the audio while nothing plays here, so what an ear pause remembers is not to be resumed over it.
    Forget,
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
    /// The pods' sink is the default one, by a read on this link.
    sink: bool,
    output: Output,
}

/// What decides where the default sink belongs.
#[derive(Debug, Default)]
struct Output {
    /// A player plays, on this link or from before it.
    sounds: bool,
    /// The other host took the audio, and the default sink has yet to move off the pods.
    lent: bool,
    /// The last sink read on this link found another default, so nothing is left to move.
    away: bool,
}

impl Handoff {
    pub(super) fn step(&mut self, state: &State, fact: &Fact) -> Vec<Step> {
        let mut steps = Vec::new();
        let was_alone = self.peers.is_empty();
        match fact {
            // Playback that outlives a reconnect claims nothing, as the pods may have moved on meanwhile.
            Fact::Link(Signal::Down | Signal::Lost { .. }) => {
                *self = Self {
                    output: Output {
                        sounds: self.output.sounds,
                        ..Output::default()
                    },
                    ..Self::default()
                };
            }
            // A sink read before this link says nothing of the default one now.
            Fact::Link(Signal::Up { .. }) | Fact::Audio(AudioFact::Down) => self.sink = false,
            Fact::Link(Signal::Routing(routing)) => self.routing(routing, &mut steps),
            // Playback from before the link came up claims nothing either: the pods have yet to say whose audio plays.
            Fact::Playback(Playback::Started) => self.playing = state.connected,
            Fact::Playback(Playback::Stopped) => self.playing = false,
            Fact::Audio(AudioFact::Sink(sink)) => {
                self.sink = sink.as_ref().is_some_and(|sink| sink.is_default);
            }
            Fact::Link(Signal::Keys(_) | Signal::Uplink(_) | Signal::Awareness(_))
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
        // A host that joins finds the audio released, unless it plays here; its own playback is not cut then.
        let joined = was_alone && !self.peers.is_empty();
        let asked = self.settle(state);
        steps.extend(
            asked
                .or(joined.then_some(HandoffRequest::Release))
                .map(Step::Ask),
        );
        steps
    }

    /// Any stream on the pods' sink takes their audio from the other host, so the default sink leaves them until a player starts here.
    pub(super) fn output(&mut self, fact: &Fact) -> Option<AudioRequest> {
        if let Fact::Playback(playback) = fact {
            self.output.sounds = *playback == Playback::Started;
        }
        if let Fact::Audio(AudioFact::Sink(sink)) = fact {
            self.output.away = sink.as_ref().is_some_and(|sink| !sink.is_default);
        }
        // Kept, it would take the pods back from a user who picks them later.
        if self.output.away {
            self.output.lent = false;
        }
        let started = matches!(fact, Fact::Playback(Playback::Started));
        let alone = matches!(fact, Fact::Link(Signal::Routing(Routing::Hosts { peers, .. })) if peers.is_empty());
        if started || alone {
            self.output.lent = false;
            return Some(AudioRequest::MoveBack);
        }
        // A player still to be paused would go on aloud on the other sink.
        if !self.output.lent || !self.sink || self.output.sounds {
            return None;
        }
        self.output.lent = false;
        Some(AudioRequest::MoveAside)
    }

    fn routing(&mut self, routing: &Routing, steps: &mut Vec<Step>) {
        match routing {
            Routing::Hosts { own, peers } => {
                let new = peers.iter().filter(|peer| !self.peers.contains(peer));
                steps.extend(
                    new.map(|&peer| Step::Ask(HandoffRequest::Announce { own: *own, peer })),
                );
                if peers.is_empty() {
                    // Alone again, so there is nobody to release the audio to, or to wait for.
                    self.ownership = Ownership::Released;
                    self.peer_plays = false;
                } else if self.peers.is_empty() && self.peer_plays {
                    self.output.lent = true;
                    steps.push(Step::Forget);
                }
                self.peers.clone_from(peers);
            }
            Routing::PeerPlays(plays) => {
                let took = *plays && !self.peer_plays;
                self.peer_plays = *plays;
                if took && !self.peers.is_empty() {
                    // corner: the other host can take the audio without asking, which leaves playback here unheard.
                    if self.playing {
                        self.lose(steps);
                    } else {
                        self.output.lent = true;
                        steps.push(Step::Forget);
                    }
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
            Routing::YieldAsked(_) if self.peers.is_empty() => {}
            // Asked whenever the pods are put on, so it never pauses; the other host asks again, or becomes the source, if it plays.
            Routing::YieldAsked(Yield::Routed) => {
                if self.ownership == Ownership::Released {
                    steps.push(Step::Ask(HandoffRequest::Release));
                }
            }
            Routing::YieldAsked(Yield::Taken) => {
                self.lose(steps);
                // Sent even when nothing is owned: the other host waits for the pods to pass it on.
                steps.push(Step::Ask(HandoffRequest::Release));
            }
        }
    }

    fn lose(&mut self, steps: &mut Vec<Step>) {
        self.ownership = Ownership::Released;
        self.playing = false;
        self.output.lent = true;
        steps.push(if self.sink { Step::Yield } else { Step::Forget });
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
