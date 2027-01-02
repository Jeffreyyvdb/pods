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
    use std::rc::Rc;

    use pods_proto::addr::BdAddr;
    use pods_proto::control::ControlCommand;
    use pods_proto::routing::announcements;
    use pods_samples::Placed::{InEar, OutOfEar};
    use pods_samples::routing::{
        hosts_of, hosts_with_state, routed_request, source_of, yield_request,
    };

    use super::support::audio::wire::sink_named;
    use super::support::audio::{Asked as Served, FakeAudio, PERCENT};
    use super::support::bluez::ADAPTER_ADDRESS as OWN;
    use super::support::players::{Asked, CALL_TIMEOUT, Playback};
    use super::support::rig::{Device, REAL_TIME_SLACK, Rig, connected};
    use super::support::{HANG_LIMIT, pause};

    const PEER: [u8; 6] = [0x02, 0x00, 0x00, 0x00, 0x00, 0xbb];
    const MEDIA: u8 = 0x02;
    const NO_AUDIO: u8 = 0x00;
    const SPEAKERS: &str = "alsa_output.speakers";
    const DESK: &str = "alsa_output.desk";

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
    fn shared() -> (Rig, Device, Rc<FakeAudio>) {
        let (rig, device, audio) = Rig::with_audio(PERCENT);
        rig.wait_sink_told();
        share(&device, 1);
        (rig, device, audio)
    }

    /// The pods name a second host for the `link`th time and get this host's announcements.
    fn share(device: &Device, link: usize) {
        device.pods.send(&hosts_of(&[OWN, PEER]));
        for message in announcements(BdAddr::from(OWN), BdAddr::from(PEER)) {
            heard(device, &message, link);
        }
        heard(device, &release(), link);
    }

    #[test]
    fn a_player_started_here_claims_the_audio_and_a_yield_request_pauses_it_for_good() {
        let (rig, device, _audio) = shared();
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
    fn a_request_from_putting_the_pods_on_does_not_pause_a_player_here() {
        let (rig, device, _audio) = shared();
        let player = rig.player("one", Playback::Paused);
        player.set(Playback::Playing);
        heard(&device, &claim(), 1);
        device.pods.send(&claim());
        device.pods.send(&source_of(OWN, MEDIA));
        device.pods.send(&routed_request(PEER));
        player.none_for(REAL_TIME_SLACK);
        assert_eq!(player.playback(), Playback::Playing);
        assert_eq!(count(&device, &release()), 1);
        // The other host playing for real still pauses here.
        device.pods.send(&yield_request(PEER));
        player.wait_asked(Asked::Pause, HANG_LIMIT);
        heard(&device, &release(), 2);
        player.leave();
        rig.finish();
    }

    #[test]
    fn a_request_from_putting_the_pods_on_does_not_pause_the_player_they_resume() {
        let (rig, device, _audio) = shared();
        let player = rig.player("one", Playback::Paused);
        player.set(Playback::Playing);
        heard(&device, &claim(), 1);
        device.pods.set_ear(InEar, OutOfEar);
        player.wait_asked(Asked::Pause, HANG_LIMIT);
        heard(&device, &release(), 2);
        device.pods.set_ear(InEar, InEar);
        device.pods.send(&routed_request(PEER));
        player.wait_asked(Asked::Play, HANG_LIMIT);
        heard(&device, &claim(), 2);
        pause(CALL_TIMEOUT.saturating_add(REAL_TIME_SLACK));
        assert_eq!(player.playback(), Playback::Playing);
        player.leave();
        rig.finish();
    }

    #[test]
    fn a_player_that_leaves_the_bus_releases_the_audio() {
        let (rig, device, _audio) = shared();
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

    #[test]
    fn a_bud_back_after_a_yield_resumes_nothing_from_a_pause_still_under_way() {
        let (rig, device, _audio) = shared();
        let player = rig.player("one", Playback::Paused);
        player.set(Playback::Playing);
        heard(&device, &claim(), 1);
        player.hold_asked(true);
        device.pods.set_ear(InEar, OutOfEar);
        player.wait_asked(Asked::Pause, HANG_LIMIT);
        device.pods.send(&yield_request(PEER));
        heard(&device, &release(), 2);
        player.hold_asked(false);
        device.pods.set_ear(InEar, InEar);
        rig.wait_status("both buds back", |status| {
            status["left"]["in_ear"] == true && status["right"]["in_ear"] == true
        });
        // Past the yield's own pause, so only a wrong resume is left to come.
        pause(CALL_TIMEOUT.saturating_add(REAL_TIME_SLACK));
        assert!(!player.asked().contains(&Asked::Play), "resumed");
        assert_eq!(player.playback(), Playback::Paused);
        player.leave();
        rig.finish();
    }

    #[test]
    fn a_bud_back_resumes_nothing_over_a_host_that_started_playing_meanwhile() {
        let (rig, device, _audio) = shared();
        let player = rig.player("one", Playback::Paused);
        player.set(Playback::Playing);
        heard(&device, &claim(), 1);
        device.pods.set_ear(InEar, OutOfEar);
        player.wait_asked(Asked::Pause, HANG_LIMIT);
        heard(&device, &release(), 2);
        device.pods.send(&source_of(PEER, MEDIA));
        device.pods.set_ear(InEar, InEar);
        player.none_for(REAL_TIME_SLACK);
        assert_eq!(player.playback(), Playback::Paused);
        player.leave();
        rig.finish();
    }

    #[test]
    fn a_yield_pauses_the_players_though_the_channel_closes_first() {
        let (rig, device, _audio) = shared();
        let player = rig.player("one", Playback::Paused);
        player.set(Playback::Playing);
        heard(&device, &claim(), 1);
        player.hold_replies(true);
        let reads = player.reads();
        device.pods.send(&yield_request(PEER));
        player.wait_reads(reads.saturating_add(1), HANG_LIMIT);
        rig.close_channel(&device);
        rig.wait_status("the channel closed", |status| !connected(status));
        player.hold_replies(false);
        player.wait_asked(Asked::Pause, HANG_LIMIT);
        player.leave();
        rig.finish();
    }

    #[test]
    fn a_host_that_left_and_joins_again_is_announced_to_again() {
        let (rig, device, _audio) = shared();
        for state in [0x00, 0x01] {
            let listed = hosts_with_state(&[(OWN, 0x02), (PEER, state)]);
            device.pods.send(&listed);
        }
        share(&device, 2);
        rig.finish();
    }

    #[test]
    fn a_new_link_claims_nothing_until_its_own_sink_read() {
        let (rig, device, audio) = shared();
        audio.hold_replies(true);
        rig.close_channel(&device);
        rig.accept(&device);
        rig.wait_status("the channel open again", connected);
        share(&device, 2);
        let player = rig.player("one", Playback::Paused);
        player.set(Playback::Playing);
        player.none_for(REAL_TIME_SLACK);
        assert_eq!(count(&device, &claim()), 0);
        audio.hold_replies(false);
        heard(&device, &claim(), 1);
        player.leave();
        rig.finish();
    }

    /// As `shared`, with speakers to play on beside the pods.
    fn shared_with_speakers() -> (Rig, Device, Rc<FakeAudio>) {
        let (rig, device, audio) = shared();
        audio.add_sink(SPEAKERS, PERCENT);
        (rig, device, audio)
    }

    fn default_sinks_set(audio: &FakeAudio) -> usize {
        let writes = audio.writes();
        let set = writes
            .iter()
            .filter(|asked| matches!(asked, Served::DefaultSink { .. }));
        set.count()
    }

    #[test]
    fn a_host_that_plays_moves_the_default_output_off_the_pods_until_a_player_starts_here() {
        let (rig, device, audio) = shared_with_speakers();
        let player = rig.player("one", Playback::Paused);
        device.pods.send(&source_of(PEER, MEDIA));
        audio.wait_default_sink(SPEAKERS, HANG_LIMIT);
        assert_eq!(count(&device, &claim()), 0);
        player.set(Playback::Playing);
        audio.wait_default_sink(&sink_named(device.address), HANG_LIMIT);
        // The stream now on the pods makes this host their source.
        device.pods.send(&source_of(OWN, MEDIA));
        heard(&device, &claim(), 1);
        // The other host can take them back.
        device.pods.send(&yield_request(PEER));
        player.wait_asked(Asked::Pause, HANG_LIMIT);
        audio.wait_default_sink(SPEAKERS, HANG_LIMIT);
        player.leave();
        rig.finish();
    }

    #[test]
    fn the_default_output_stays_on_the_pods_while_a_player_here_has_yet_to_pause() {
        let (rig, device, audio) = shared_with_speakers();
        let player = rig.player("one", Playback::Paused);
        player.set(Playback::Playing);
        heard(&device, &claim(), 1);
        player.hold_asked(true);
        device.pods.send(&yield_request(PEER));
        player.wait_asked(Asked::Pause, HANG_LIMIT);
        pause(REAL_TIME_SLACK);
        assert_eq!(default_sinks_set(&audio), 0);
        player.set(Playback::Paused);
        audio.wait_default_sink(SPEAKERS, HANG_LIMIT);
        player.hold_asked(false);
        player.leave();
        rig.finish();
    }

    #[test]
    fn a_host_that_leaves_gives_the_default_output_back_to_the_pods() {
        let (rig, device, audio) = shared_with_speakers();
        device.pods.send(&yield_request(PEER));
        audio.wait_default_sink(SPEAKERS, HANG_LIMIT);
        device.pods.send(&hosts_of(&[OWN]));
        audio.wait_default_sink(&sink_named(device.address), HANG_LIMIT);
        rig.finish();
    }

    #[test]
    fn an_output_chosen_while_the_other_host_plays_is_kept() {
        let (rig, device, audio) = shared_with_speakers();
        device.pods.send(&source_of(PEER, MEDIA));
        audio.wait_default_sink(SPEAKERS, HANG_LIMIT);
        audio.add_sink(DESK, PERCENT);
        audio.set_default_sink(DESK);
        device.pods.send(&hosts_of(&[OWN]));
        pause(REAL_TIME_SLACK);
        audio.wait_default_sink(DESK, HANG_LIMIT);
        assert_eq!(default_sinks_set(&audio), 1);
        rig.finish();
    }

    #[test]
    fn pods_chosen_by_hand_stay_the_output_after_the_other_host_plays_again() {
        let (rig, device, audio) = shared_with_speakers();
        device.pods.send(&yield_request(PEER));
        audio.wait_default_sink(SPEAKERS, HANG_LIMIT);
        device.pods.send(&yield_request(PEER));
        pause(REAL_TIME_SLACK);
        audio.set_default_sink(&sink_named(device.address));
        pause(REAL_TIME_SLACK);
        assert_eq!(default_sinks_set(&audio), 1);
        // The next time the other host plays, the output leaves the pods again.
        device.pods.send(&yield_request(PEER));
        audio.wait_default_sink(SPEAKERS, HANG_LIMIT);
        rig.finish();
    }

    #[test]
    fn a_daemon_started_again_gives_the_default_output_back_to_pods_that_connect() {
        let (mut rig, device, audio) = shared_with_speakers();
        device.pods.send(&source_of(PEER, MEDIA));
        audio.wait_default_sink(SPEAKERS, HANG_LIMIT);
        rig.stop(HANG_LIMIT);
        rig.start();
        audio.wait_default_sink(&sink_named(device.address), HANG_LIMIT);
        rig.finish();
    }
}
