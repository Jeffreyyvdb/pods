//! Watches the desktop's media players and tells the driver when one starts and when the last one stops.

use std::collections::HashMap;

use pods_core::policy::Playback;
use tokio::sync::mpsc;
use zbus::export::ordered_stream::{JoinMultiple, OrderedStreamExt};
use zbus::{Connection, Message, MessageStream, Variant};

use super::{PLAYERS_MAX, PLAYING, STATUS};
use crate::daemon::dbus::failure;
use crate::daemon::link::Input;
use crate::daemon::log;

const OWNER_CHANGED: &str = "NameOwnerChanged";

const STATUS_RULE: &str = "type='signal',interface='org.freedesktop.DBus.Properties',member='PropertiesChanged',path='/org/mpris/MediaPlayer2',arg0='org.mpris.MediaPlayer2.Player'";

const OWNERS_RULE: &str = "type='signal',sender='org.freedesktop.DBus',interface='org.freedesktop.DBus',member='NameOwnerChanged',arg0namespace='org.mpris.MediaPlayer2'";

/// Tells the driver what the players do until it stops hearing; a bus that refuses the subscription ends the watch alone.
pub(in crate::daemon) async fn watch_players(session: Connection, inputs: mpsc::Sender<Input>) {
    let mut streams = Vec::new();
    for rule in [STATUS_RULE, OWNERS_RULE] {
        match MessageStream::for_match_rule(rule, &session, None).await {
            Ok(stream) => streams.push(stream.peekable()),
            Err(error) => {
                log(&format!(
                    "media: cannot watch the players: {}",
                    failure(&error)
                ));
                return;
            }
        }
    }
    let mut signals = JoinMultiple(streams);
    let mut playing = Playing::default();
    let mut last_failure = String::new();
    while let Some(signal) = signals.next().await {
        let taken = signal
            .map_err(|error| failure(&error))
            .and_then(|signal| playing.take(&signal));
        match taken {
            Ok(Some(playback)) => {
                if inputs.send(Input::Playback(playback)).await.is_err() {
                    return;
                }
            }
            // Once in a row, as a broken player repeats itself with every track.
            Err(failure) if failure != last_failure => {
                log(&format!("media: cannot read a player's signal: {failure}"));
                last_failure = failure;
            }
            Ok(None) | Err(_) => {}
        }
    }
}

/// The connections whose player last said it plays; a player already playing when the watch began is unknown until it says so.
#[derive(Debug, Default)]
struct Playing(Vec<String>);

impl Playing {
    /// Sample input: `("org.mpris.MediaPlayer2.Player", {"PlaybackStatus": <"Playing">}, [])`, or `("org.mpris.MediaPlayer2.spotify", ":1.42", ":1.99")` from a player whose name another one takes, empty when it leaves.
    fn take(&mut self, signal: &Message) -> Result<Option<Playback>, String> {
        let header = signal.header();
        let body = signal.body();
        let unread = |member: &str| {
            let signature = body.signature();
            format!("{member} of signature {signature}")
        };
        if header
            .member()
            .is_some_and(|member| member.as_str() == OWNER_CHANGED)
        {
            let (_, old, _): (&str, &str, &str) = body
                .deserialize()
                .ok()
                .ok_or_else(|| unread(OWNER_CHANGED))?;
            return Ok(self.stopped(old));
        }
        let (_, changed, _): (&str, HashMap<&str, Variant<'_>>, Vec<&str>) = body
            .deserialize()
            .ok()
            .ok_or_else(|| unread("PropertiesChanged"))?;
        // A change of the track or the volume names no status.
        let (Some(status), Some(sender)) = (changed.get(STATUS), header.sender()) else {
            return Ok(None);
        };
        let status = <&str>::try_from(status)
            .ok()
            .ok_or_else(|| format!("{STATUS} is not a string"))?;
        Ok(if status == PLAYING {
            self.started(sender.as_str())
        } else {
            self.stopped(sender.as_str())
        })
    }

    fn started(&mut self, player: &str) -> Option<Playback> {
        if self.0.len() >= PLAYERS_MAX || self.0.iter().any(|known| known == player) {
            return None;
        }
        self.0.push(player.to_owned());
        Some(Playback::Started)
    }

    fn stopped(&mut self, player: &str) -> Option<Playback> {
        let before = self.0.len();
        self.0.retain(|known| known != player);
        (before > 0 && self.0.is_empty()).then_some(Playback::Stopped)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BUS: &str = "org.freedesktop.DBus";

    fn changed(body: &(impl zbus::export::serde::Serialize + zbus::DynamicType)) -> Message {
        Message::signal(
            "/org/mpris/MediaPlayer2",
            "org.freedesktop.DBus.Properties",
            "PropertiesChanged",
        )
        .sender(":1.42")
        .build(body)
        .unwrap()
    }

    fn property(name: &str, value: Variant<'static>) -> Message {
        let properties = HashMap::from([(name, value)]);
        changed(&(
            "org.mpris.MediaPlayer2.Player",
            properties,
            Vec::<&str>::new(),
        ))
    }

    #[test]
    fn a_player_whose_name_another_one_takes_has_stopped() {
        let mut playing = Playing::default();
        let taken = Message::signal("/org/freedesktop/DBus", BUS, OWNER_CHANGED)
            .build(&("org.mpris.MediaPlayer2.one", ":1.42", ":1.99"))
            .unwrap();
        let arrived = Message::signal("/org/freedesktop/DBus", BUS, OWNER_CHANGED)
            .build(&("org.mpris.MediaPlayer2.two", "", ":1.50"))
            .unwrap();
        let started = playing.take(&property(STATUS, Variant::from(PLAYING)));
        assert_eq!(started, Ok(Some(Playback::Started)));
        assert_eq!(playing.take(&arrived), Ok(None));
        assert_eq!(playing.take(&taken), Ok(Some(Playback::Stopped)));
    }

    #[test]
    fn an_unreadable_signal_is_named_and_an_unrelated_one_is_quiet() {
        let mut playing = Playing::default();
        let failed = playing.take(&changed(&("only a string",)));
        assert_eq!(failed, Err("PropertiesChanged of signature s".to_owned()));
        let failed = playing.take(&property(STATUS, Variant::from(1_u32)));
        assert_eq!(failed, Err("PlaybackStatus is not a string".to_owned()));
        assert_eq!(
            playing.take(&property("Volume", Variant::from(0.5_f64))),
            Ok(None)
        );
        let started = playing.take(&property(STATUS, Variant::from(PLAYING)));
        assert_eq!(started, Ok(Some(Playback::Started)));
    }
}
