//! The pairs besides the linked one: a pair put on while no linked pair is worn takes over the session.

use std::time::Duration;

use pods_proto::addr::BdAddr;
use pods_proto::ear::EarReport;

use super::WORN_DROP_BACKOFF_MS;
use crate::link::Signal;
use crate::state::State;

/// A pair first heard this long into listening was just taken out or came near, so finding it worn counts as putting it on.
const SILENT_MS: u64 = 10_000;

/// The pair to switch to, asked for until it links, is taken off, or the attempts are spent.
#[derive(Debug, Clone, Copy)]
struct Want {
    device: BdAddr,
    attempts: usize,
    /// `None` once the attempts are spent.
    due: Option<Duration>,
}

/// The pair holding the session, from `Signal::Up` to `Signal::Lost`.
#[derive(Debug, Clone, Copy)]
struct Holder {
    device: BdAddr,
    /// True from `Signal::Up` to `Signal::Down`, so a dropped link in `Backoff` or `Grace` never blocks another pair.
    up: bool,
    worn: bool,
    /// The holder reported that it is not worn, which silence never means.
    off: bool,
}

#[derive(Debug, Default)]
pub(super) struct Beside {
    holder: Option<Holder>,
    /// Whether each pair was worn when last heard, or when its own session ended.
    seen: Vec<(BdAddr, bool)>,
    listening_since: Option<Duration>,
    want: Option<Want>,
    last_asked: Option<(BdAddr, Duration)>,
    /// The holder was asked to make room, so its loss is no news to the user.
    leaving: bool,
}

/// Whether the linked pods reported their ears and neither is worn; pods without the sensor never do.
pub(super) fn off(state: &State) -> bool {
    let reported = state.ear != EarReport::default();
    reported && !state.ear.any_in_ear() && state.capabilities().ear_detection
}

impl Beside {
    pub(super) fn holder(&self) -> Option<BdAddr> {
        self.holder.map(|holder| holder.device)
    }

    pub(super) fn holder_off(&self) -> bool {
        self.holder.is_some_and(|holder| holder.off)
    }

    pub(super) const fn leaving(&self) -> bool {
        self.leaving
    }

    pub(super) const fn switching(&self) -> bool {
        self.want.is_some()
    }

    /// A linked pair whose control channel is still up and not reported off keeps the session.
    fn holder_blocks(&self) -> bool {
        self.holder.is_some_and(|holder| holder.up && !holder.off)
    }

    pub(super) fn follow(&mut self, signal: &Signal, now: Duration) {
        match signal {
            Signal::Up { device } => {
                self.seen.retain(|(seen, _)| seen != device);
                self.holder = Some(Holder {
                    device: *device,
                    up: true,
                    worn: false,
                    off: false,
                });
                self.leaving = false;
                self.want = None;
            }
            Signal::Down => {
                if let Some(holder) = &mut self.holder {
                    holder.up = false;
                }
            }
            Signal::Lost { device, .. } => {
                // Pods worn as their session ended were let go on purpose, so only putting them on again counts.
                if let Some(holder) = self.holder.take()
                    && holder.device == *device
                {
                    self.note(*device, holder.worn);
                }
                self.leaving = false;
                if let Some(want) = &mut self.want {
                    want.due = Some(now);
                }
            }
            Signal::Keys(_) | Signal::Uplink(_) | Signal::Awareness(_) | Signal::Routing(_) => {}
        }
    }

    /// The linked pods' own ear report; one put back on keeps the session.
    pub(super) fn holder_changed(&mut self, state: &State) {
        if !state.connected {
            return;
        }
        let Some(holder) = &mut self.holder else {
            return;
        };
        holder.worn = state.ear.any_in_ear();
        holder.off = off(state);
        if holder.worn {
            self.cancel();
        }
    }

    pub(super) fn listening(&mut self, listening: bool, now: Duration) {
        if listening {
            self.listening_since.get_or_insert(now);
        } else {
            self.listening_since = None;
        }
    }

    pub(super) fn cancel(&mut self) {
        self.want = None;
        self.leaving = false;
    }

    /// An advert of a pair without the session; `open` is whether this host may connect it. Returns why putting it on asks for nothing.
    pub(super) fn sighted(
        &mut self,
        device: BdAddr,
        worn: bool,
        open: bool,
        now: Duration,
    ) -> Option<&'static str> {
        if !worn {
            self.note(device, false);
            self.want = self.want.filter(|want| want.device != device);
            return None;
        }
        if self.holder_blocks() {
            return None;
        }
        let before = self.note(device, true);
        let silent = self
            .listening_since
            .is_some_and(|since| now.saturating_sub(since) >= Duration::from_millis(SILENT_MS));
        let put_on = before.map_or(self.holder.is_some() || silent, |was_worn| !was_worn);
        if !put_on {
            return None;
        }
        if !open {
            return Some("the advert does not report disconnection");
        }
        let rested = self
            .last_asked
            .filter(|(asked, _)| *asked == device)
            .map_or(now, |(_, at)| now.max(after_attempt(at, 0).unwrap_or(now)));
        self.want = Some(Want {
            device,
            attempts: 0,
            due: Some(rested),
        });
        None
    }

    pub(super) fn deadline(&self) -> Option<Duration> {
        self.want?.due
    }

    /// The pair to ask for now; `busy` puts it off, as a switch would cut a recording.
    pub(super) fn due(&mut self, busy: bool, now: Duration) -> Option<BdAddr> {
        let want = self.want.as_mut()?;
        if want.due? > now {
            return None;
        }
        if busy {
            want.due = after_attempt(now, 0);
            return None;
        }
        want.due = after_attempt(now, want.attempts);
        want.attempts = want.attempts.saturating_add(1);
        self.last_asked = Some((want.device, now));
        self.leaving = self.holder.is_some();
        Some(want.device)
    }

    /// Remembers whether `device` is worn and returns what was remembered before.
    fn note(&mut self, device: BdAddr, worn: bool) -> Option<bool> {
        if let Some((_, seen)) = self.seen.iter_mut().find(|(seen, _)| *seen == device) {
            return Some(std::mem::replace(seen, worn));
        }
        self.seen.push((device, worn));
        None
    }
}

fn after_attempt(at: Duration, attempts: usize) -> Option<Duration> {
    let &wait_ms = WORN_DROP_BACKOFF_MS.get(attempts)?;
    Some(at.saturating_add(Duration::from_millis(wait_ms)))
}

#[cfg(test)]
mod tests;
