//! Moves the default output off the pods while another host has their audio, and back.

use std::ffi::CString;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use pods_core::policy::audio::AudioRequest;
use tokio::task::spawn_blocking;

use super::wire::protocol::{Command, SubscriptionMask};
use super::wire::{self, Malformed};
use super::{Connection, Ended, Follower, Lost, log};
use crate::daemon::owner_file;

pub(in crate::daemon) const FILE_NAME: &str = "aside.txt";

const ASIDE_LINE: &str = "handoff: default output moved off the pods";

const BACK_LINE: &str = "handoff: default output moved back to the pods";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Move {
    Aside,
    Back,
}

impl Move {
    pub(super) fn queued(request: AudioRequest) -> Option<Self> {
        match request {
            AudioRequest::MoveAside => Some(Self::Aside),
            AudioRequest::MoveBack => Some(Self::Back),
            AudioRequest::Follow(_)
            | AudioRequest::SetVolume(..)
            | AudioRequest::RestoreVolume(..)
            | AudioRequest::Restore(_)
            | AudioRequest::CancelRestore => None,
        }
    }
}

/// The sink that stands in for the pods', kept on disk because the session manager keeps the default across restarts too.
#[derive(Debug, Default)]
pub(in crate::daemon) struct Aside {
    file: PathBuf,
    sink: Option<String>,
    /// A move back waits here for the pods' sink to appear.
    pub(super) wanted: Option<Move>,
}

impl Aside {
    pub(in crate::daemon) fn load(file: PathBuf) -> Self {
        let sink = match owner_file::read_private(&file) {
            Ok(bytes) => bytes.and_then(|bytes| String::from_utf8(bytes).ok()),
            Err(error) => {
                log(&format!("handoff: cannot read {}: {error}", file.display()));
                None
            }
        };
        Self {
            file,
            sink,
            wanted: None,
        }
    }

    /// Pods that connect become the output again, until their other host plays.
    pub(super) fn connected(&mut self) {
        self.wanted = self.sink.is_some().then_some(Move::Back);
    }

    async fn keep(&mut self, sink: Option<String>) {
        if self.sink == sink {
            return;
        }
        self.sink.clone_from(&sink);
        let file = self.file.clone();
        match spawn_blocking(move || save(&file, sink.as_deref())).await {
            Ok(Ok(())) => {}
            Ok(Err(error)) => log(&error),
            Err(error) => log(&format!("handoff: the write did not finish: {error}")),
        }
    }
}

fn save(file: &Path, sink: Option<&str>) -> Result<(), String> {
    if let Some(sink) = sink {
        return owner_file::write(file, sink.as_bytes())
            .map_err(|error| format!("handoff: cannot write {}: {error}", file.display()));
    }
    match fs::remove_file(file) {
        Err(error) if error.kind() != ErrorKind::NotFound => Err(format!(
            "handoff: cannot remove {}: {error}",
            file.display()
        )),
        Ok(()) | Err(_) => Ok(()),
    }
}

/// The sinks a move chooses between, from one sink list.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Outputs {
    default: Option<String>,
    pods: Option<String>,
    /// The one the session manager ranks highest among the rest.
    other: Option<String>,
}

impl Outputs {
    pub(super) fn listed(
        body: &[u8],
        prefix: &[u8],
        default: Option<&[u8]>,
    ) -> Result<Self, Malformed> {
        let text = |name: &[u8]| String::from_utf8_lossy(name).into_owned();
        let mut outputs = Self {
            default: default.map(text),
            ..Self::default()
        };
        let mut highest = None;
        for sink in wire::sinks(body) {
            let sink = sink?;
            if sink.name.starts_with(prefix) {
                outputs.pods = Some(text(sink.name));
            } else if highest.is_none_or(|highest| sink.priority > highest) {
                highest = Some(sink.priority);
                outputs.other = Some(text(sink.name));
            }
        }
        Ok(outputs)
    }
}

impl Follower<'_> {
    pub(super) async fn move_output(
        &mut self,
        connection: &mut Connection,
        outputs: &Outputs,
        stale: &mut SubscriptionMask,
    ) -> Result<(), Ended> {
        let is_default = |sink: &str| outputs.default.as_deref() == Some(sink);
        match self.aside.wanted {
            None => return Ok(()),
            Some(Move::Aside) => {
                if let (Some(pods), Some(other)) = (&outputs.pods, &outputs.other)
                    && is_default(pods)
                {
                    self.aside.keep(Some(other.clone())).await;
                    self.set_default_sink(connection, stale, other, ASIDE_LINE)
                        .await?;
                }
            }
            Some(Move::Back) => {
                // Another default than the stand-in is the user's own choice, which stays.
                if self.aside.sink.as_deref().is_some_and(is_default) {
                    let Some(pods) = &outputs.pods else {
                        return Ok(());
                    };
                    self.set_default_sink(connection, stale, pods, BACK_LINE)
                        .await?;
                }
                self.aside.keep(None).await;
            }
        }
        self.aside.wanted = None;
        Ok(())
    }

    async fn set_default_sink(
        &mut self,
        connection: &mut Connection,
        stale: &mut SubscriptionMask,
        name: &str,
        done: &str,
    ) -> Result<(), Ended> {
        let name = CString::new(name).map_err(|error| Lost::Io(error.into()))?;
        let command = Command::SetDefaultSink(name);
        let setting = connection.call(&command, stale, |_| Ok(()));
        match self.requests.watched(setting).await {
            Ok(()) => log(done),
            Err(Ended::Lost(lost @ Lost::Refused { .. })) => {
                log(&format!(
                    "handoff: could not set the default output: {lost}"
                ));
            }
            Err(ended) => return Err(ended),
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::wire::tests::{body, reply, sink};
    use super::*;

    const PREFIX: &[u8] = b"bluez_output.02_00_00_00_00_01";

    #[test]
    fn the_stand_in_is_the_highest_ranked_sink_but_the_pods() {
        let ranked = [
            (c"alsa_output.hdmi", c"600"),
            (c"bluez_output.02_00_00_00_00_01.1", c"1010"),
            (c"alsa_output.speakers", c"1000"),
        ];
        let sinks: Vec<_> = (0..)
            .zip(ranked)
            .map(|(index, (name, priority))| {
                let mut listed = sink(index, name, &[0]);
                listed
                    .props
                    .set_bytes(c"priority.session", priority.to_bytes_with_nul());
                listed
            })
            .collect();
        let outputs = Outputs::listed(body(&reply(&sinks)), PREFIX, None).unwrap();
        assert_eq!(outputs.other.as_deref(), Some("alsa_output.speakers"));
        let pods = Some("bluez_output.02_00_00_00_00_01.1");
        assert_eq!(outputs.pods.as_deref(), pods);
    }
}
