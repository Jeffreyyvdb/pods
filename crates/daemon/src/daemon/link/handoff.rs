//! Writes what the policy asks of the pods and of the other host when they share the audio.

use pods_core::policy::HandoffRequest;
use pods_proto::control::ControlCommand;
use pods_proto::routing;

use super::Driver;
use crate::daemon::log;

const CLAIMED_LINE: &str = "handoff: claimed the audio";
const RELEASED_LINE: &str = "handoff: released the audio";

impl Driver {
    pub(super) fn hand_off(&mut self, request: HandoffRequest) {
        match request {
            HandoffRequest::Announce { own, peer } => {
                for message in routing::announcements(own, peer) {
                    self.send(&message);
                }
            }
            HandoffRequest::Claim => {
                log(CLAIMED_LINE);
                self.send(&ControlCommand::own_audio(true).frame());
            }
            HandoffRequest::Release => {
                log(RELEASED_LINE);
                self.send(&ControlCommand::own_audio(false).frame());
            }
        }
    }
}
