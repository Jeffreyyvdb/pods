//! What the BlueZ watcher reports of a device, and the link machine's event for it.

use pods_core::link::{Call, Event, Host};
use pods_proto::addr::BdAddr;

use super::DisconnectReason;

#[derive(Debug, Clone, Copy)]
pub(in crate::daemon) enum DeviceEvent {
    Up(BdAddr),
    Down(BdAddr),
    Gone(BdAddr),
    Lost,
    CallFailed(Call),
    DisconnectReason(BdAddr, DisconnectReason),
    /// The host this machine is to a device, sent before that device is reported up or down.
    Host(BdAddr, Host),
}

impl DeviceEvent {
    pub(super) fn event(self) -> Option<Event<'static>> {
        match self {
            Self::Up(device) => Some(Event::DeviceUp(device)),
            Self::Down(device) => Some(Event::DeviceDown(device)),
            Self::Gone(device) => Some(Event::DeviceGone(device)),
            Self::Lost => Some(Event::BluezLost),
            Self::CallFailed(call) => Some(Event::CallFailed(call)),
            Self::DisconnectReason(..) | Self::Host(..) => None,
        }
    }
}
