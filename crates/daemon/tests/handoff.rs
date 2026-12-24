//! Sharing the pods with another host through the built daemon: the fake pods name a second host, and the fake players on the session bus start and are paused.

// Inside cfg(test) so the lint table lets helpers unwrap, as it lets the tests themselves.
#[cfg(test)]
#[expect(
    dead_code,
    reason = "each suite uses part of the shared support, so the rest goes unused here"
)]
mod support;

#[cfg(test)]
mod tests {
    use pods_proto::addr::BdAddr;
    use pods_proto::control::ControlCommand;
    use pods_proto::routing::announcements;
    use pods_samples::routing::{hosts_of, source_of, yield_request};

    use super::support::HANG_LIMIT;
    use super::support::audio::PERCENT;
    use super::support::bluez::ADAPTER_ADDRESS as OWN;
    use super::support::players::{Asked, Playback};
    use super::support::rig::{Device, REAL_TIME_SLACK, Rig};

    const PEER: [u8; 6] = [0x02, 0x00, 0x00, 0x00, 0x00, 0xbb];
    const MEDIA: u8 = 0x02;
    const NO_AUDIO: u8 = 0x00;

    fn claim() -> Vec<u8> {
        ControlCommand::own_audio(true).encode()
    }

    fn release() -> Vec<u8> {
        ControlCommand::own_audio(false).encode()
    }

    fn heard(device: &Device, sdu: &[u8], count: usize) {
        let heard = device.pods.wait_heard(sdu, count, HANG_LIMIT);
        assert!(heard.is_ok(), "{sdu:02x?} not heard {count} times");
    }

    fn count(device: &Device, sdu: &[u8]) -> usize {
        let heard = device.pods.heard();
        heard.iter().filter(|heard| heard.sdu == sdu).count()
    }

    /// The pods' sink is the default one, and the pods have named a second host and no audio.
    fn shared() -> (Rig, Device) {
        let (rig, device, _audio) = Rig::with_audio(PERCENT);
        rig.wait_sink_told();
        // The first burst's marker names a made up host, which would count as another one playing.
        device.pods.send(&source_of(OWN, NO_AUDIO));
        device.pods.send(&hosts_of(&[OWN, PEER]));
        for message in announcements(BdAddr::from(OWN), BdAddr::from(PEER)) {
            heard(&device, &message, 1);
        }
        heard(&device, &release(), 1);
        (rig, device)
    }

    #[test]
    fn a_player_started_here_claims_the_audio_and_a_yield_request_pauses_it_for_good() {
        let (rig, device) = shared();
        let player = rig.player("one", Playback::Paused);
        player.set(Playback::Playing);
        heard(&device, &claim(), 1);
        device.pods.send(&claim());
        device.pods.send(&source_of(OWN, MEDIA));
        device.pods.send(&yield_request(PEER));
        player.wait_asked(Asked::Pause, HANG_LIMIT);
        heard(&device, &release(), 2);
        device.pods.send(&release());
        device.pods.send(&source_of(PEER, MEDIA));
        player.none_for(REAL_TIME_SLACK);
        assert_eq!(player.playback(), Playback::Paused);
        assert_eq!(count(&device, &claim()), 1);
        // The way back: the other host stops, and the player starts here again.
        device.pods.send(&source_of(PEER, NO_AUDIO));
        player.set(Playback::Playing);
        heard(&device, &claim(), 2);
        player.leave();
        rig.finish();
    }

    #[test]
    fn a_player_that_leaves_the_bus_releases_the_audio() {
        let (rig, device) = shared();
        let player = rig.player("one", Playback::Paused);
        player.set(Playback::Playing);
        heard(&device, &claim(), 1);
        player.leave();
        heard(&device, &release(), 2);
        rig.finish();
    }

    #[test]
    fn a_host_alone_with_the_pods_sends_nothing() {
        let (rig, device, _audio) = Rig::with_audio(PERCENT);
        rig.wait_sink_told();
        device.pods.send(&hosts_of(&[OWN]));
        let player = rig.player("one", Playback::Paused);
        player.set(Playback::Playing);
        player.none_for(REAL_TIME_SLACK);
        assert_eq!(count(&device, &claim()), 0);
        assert_eq!(count(&device, &release()), 0);
        player.leave();
        rig.finish();
    }
}
