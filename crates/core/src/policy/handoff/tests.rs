//! Each rule of the handoff on its own, from facts to the steps it asks for.

use std::time::Duration;

use pods_proto::ear::EarReport;
use pods_proto::model::Model;

use super::*;
use crate::policy::audio::SinkState;
use crate::policy::tests::sink_in;

const CLAIM: Step = Step::Ask(HandoffRequest::Claim);
const RELEASE: Step = Step::Ask(HandoffRequest::Release);

fn own() -> BdAddr {
    BdAddr::from([0x02, 0, 0, 0, 0, 0xaa])
}

fn peer() -> BdAddr {
    BdAddr::from([0x02, 0, 0, 0, 0, 0xbb])
}

fn hosts(peers: &[BdAddr]) -> Fact {
    let peers = peers.to_vec();
    Fact::Link(Signal::Routing(Routing::Hosts { own: own(), peers }))
}

fn routing(routing: Routing) -> Fact {
    Fact::Link(Signal::Routing(routing))
}

fn worn_state() -> State {
    State {
        connected: true,
        ear: EarReport::from_in_ear(true, true),
        model: Model::AirPodsPro,
        ..State::default()
    }
}

fn play(handoff: &mut Handoff, playback: Playback) -> Vec<Step> {
    handoff.step(&worn_state(), &Fact::Playback(playback))
}

/// The pods' sink is the default one and another host shares them, its announcement already asked for.
fn shared() -> Handoff {
    let mut handoff = Handoff::default();
    let state = worn_state();
    assert_eq!(handoff.step(&state, &sink_in(true, SinkState::Running)), []);
    let announce = Step::Ask(HandoffRequest::Announce {
        own: own(),
        peer: peer(),
    });
    assert_eq!(handoff.step(&state, &hosts(&[peer()])), [announce, RELEASE]);
    handoff
}

/// As `shared`, with the audio claimed and confirmed.
fn owning() -> Handoff {
    let mut handoff = shared();
    assert_eq!(play(&mut handoff, Playback::Started), [CLAIM]);
    let confirmed = routing(Routing::Owned(true));
    assert_eq!(handoff.step(&worn_state(), &confirmed), []);
    handoff
}

#[test]
fn alone_with_the_pods_it_asks_for_nothing() {
    let mut handoff = Handoff::default();
    let state = worn_state();
    let facts = [
        sink_in(true, SinkState::Running),
        hosts(&[]),
        Fact::Playback(Playback::Started),
        Fact::Changed,
        Fact::Playback(Playback::Stopped),
    ];
    for fact in facts {
        assert_eq!(handoff.step(&state, &fact), [], "{fact:?}");
    }
}

#[test]
fn a_host_is_announced_to_once() {
    let mut handoff = shared();
    assert_eq!(handoff.step(&worn_state(), &hosts(&[peer()])), []);
}

#[test]
fn a_started_player_claims_and_the_last_one_stopped_releases() {
    let mut handoff = owning();
    assert_eq!(play(&mut handoff, Playback::Started), []);
    assert_eq!(play(&mut handoff, Playback::Stopped), [RELEASE]);
    let answer = routing(Routing::Owned(false));
    assert_eq!(handoff.step(&worn_state(), &answer), []);
}

#[test]
fn nothing_is_claimed_while_the_other_host_plays_until_it_stops() {
    let mut handoff = shared();
    let state = worn_state();
    let plays = routing(Routing::PeerPlays(true));
    assert_eq!(handoff.step(&state, &plays), [Step::Forget]);
    assert_eq!(play(&mut handoff, Playback::Started), []);
    assert_eq!(
        handoff.step(&state, &routing(Routing::PeerPlays(false))),
        [CLAIM]
    );
}

#[test]
fn nothing_is_claimed_for_buds_out_of_the_ears_or_another_sink() {
    let mut handoff = shared();
    let unworn = State {
        ear: EarReport::from_in_ear(false, false),
        ..worn_state()
    };
    let started = Fact::Playback(Playback::Started);
    assert_eq!(handoff.step(&unworn, &started), []);
    assert_eq!(handoff.step(&worn_state(), &Fact::Changed), [CLAIM]);

    let mut handoff = shared();
    let elsewhere = sink_in(false, SinkState::Running);
    assert_eq!(handoff.step(&worn_state(), &elsewhere), []);
    assert_eq!(play(&mut handoff, Playback::Started), []);
}

#[test]
fn another_default_sink_releases_the_audio() {
    let mut handoff = owning();
    let elsewhere = sink_in(false, SinkState::Running);
    assert_eq!(handoff.step(&worn_state(), &elsewhere), [RELEASE]);
}

#[test]
fn a_yield_request_pauses_releases_and_claims_nothing_again() {
    let mut handoff = owning();
    let state = worn_state();
    let asked = routing(Routing::YieldAsked(Yield::Taken));
    assert_eq!(handoff.step(&state, &asked), [Step::Yield, RELEASE]);
    // A player that refused the pause is still playing, and must not take the audio back.
    assert_eq!(handoff.step(&state, &Fact::Changed), []);
    assert_eq!(play(&mut handoff, Playback::Stopped), []);
    assert_eq!(play(&mut handoff, Playback::Started), [CLAIM]);
}

#[test]
fn a_yield_request_leaves_players_on_another_sink_alone() {
    let mut handoff = shared();
    let state = worn_state();
    let elsewhere = sink_in(false, SinkState::Running);
    assert_eq!(handoff.step(&state, &elsewhere), []);
    let asked = routing(Routing::YieldAsked(Yield::Taken));
    assert_eq!(handoff.step(&state, &asked), [Step::Forget, RELEASE]);
}

#[test]
fn ownership_or_the_source_taken_without_a_request_pauses() {
    let state = worn_state();
    for taken in [Routing::Owned(false), Routing::PeerPlays(true)] {
        let mut handoff = owning();
        assert_eq!(handoff.step(&state, &routing(taken)), [Step::Yield]);
    }
}

#[test]
fn an_older_release_answer_does_not_undo_a_claim() {
    let mut handoff = shared();
    assert_eq!(play(&mut handoff, Playback::Started), [CLAIM]);
    let state = worn_state();
    assert_eq!(handoff.step(&state, &routing(Routing::Owned(false))), []);
    assert_eq!(play(&mut handoff, Playback::Stopped), [RELEASE]);
}

#[test]
fn a_dropped_link_forgets_the_hosts_and_the_playback() {
    let mut handoff = owning();
    let state = worn_state();
    let lost = Fact::Link(Signal::Lost {
        device: peer(),
        down_at: Some(Duration::ZERO),
        worn_on_link: true,
    });
    for fact in [Fact::Link(Signal::Down), lost] {
        assert_eq!(handoff.step(&state, &fact), []);
    }
    let again = handoff.step(&state, &hosts(&[peer()]));
    assert_eq!(again.last(), Some(&RELEASE));
}

#[test]
fn playback_from_before_the_link_claims_nothing() {
    let mut handoff = Handoff::default();
    let state = worn_state();
    let unlinked = State {
        connected: false,
        ..worn_state()
    };
    let started = Fact::Playback(Playback::Started);
    assert_eq!(handoff.step(&unlinked, &started), []);
    assert_eq!(handoff.step(&state, &sink_in(true, SinkState::Running)), []);
    let shared = handoff.step(&state, &hosts(&[peer()]));
    assert_eq!(shared.last(), Some(&RELEASE));
}

#[test]
fn a_sink_read_on_an_earlier_link_claims_nothing_until_it_is_read_again() {
    let mut handoff = shared();
    let state = worn_state();
    assert_eq!(handoff.step(&state, &Fact::Link(Signal::Down)), []);
    let ours = sink_in(true, SinkState::Running);
    // Queued by the adapter before the link came back.
    assert_eq!(handoff.step(&state, &ours), []);
    let up = Fact::Link(Signal::Up { device: peer() });
    assert_eq!(handoff.step(&state, &up), []);
    let again = handoff.step(&state, &hosts(&[peer()]));
    assert_eq!(again.last(), Some(&RELEASE));
    assert_eq!(play(&mut handoff, Playback::Started), []);
    assert_eq!(handoff.step(&state, &ours), [CLAIM]);
}

#[test]
fn a_host_that_leaves_releases_nothing_and_finds_the_playback_claimed_again() {
    let mut handoff = owning();
    let state = worn_state();
    assert_eq!(handoff.step(&state, &hosts(&[])), []);
    let back = handoff.step(&state, &hosts(&[peer()]));
    assert_eq!(back.last(), Some(&CLAIM));
    assert!(!back.contains(&RELEASE), "{back:?}");
}

#[test]
fn a_host_that_leaves_while_it_plays_no_longer_holds_back_a_claim() {
    let mut handoff = shared();
    let state = worn_state();
    let plays = routing(Routing::PeerPlays(true));
    assert_eq!(handoff.step(&state, &plays), [Step::Forget]);
    assert_eq!(handoff.step(&state, &hosts(&[])), []);
    let back = handoff.step(&state, &hosts(&[peer()]));
    assert_eq!(back.last(), Some(&RELEASE));
    assert_eq!(play(&mut handoff, Playback::Started), [CLAIM]);
}

#[test]
fn alone_with_the_pods_no_report_pauses() {
    let mut handoff = Handoff::default();
    let state = worn_state();
    assert_eq!(handoff.step(&state, &sink_in(true, SinkState::Running)), []);
    assert_eq!(play(&mut handoff, Playback::Started), []);
    for taken in [Routing::YieldAsked(Yield::Taken), Routing::PeerPlays(true)] {
        assert_eq!(handoff.step(&state, &routing(taken)), []);
    }
}

#[test]
fn a_request_from_putting_the_pods_on_does_not_stop_playback_here() {
    let asked = routing(Routing::YieldAsked(Yield::Routed));
    let state = worn_state();
    let mut handoff = owning();
    assert_eq!(handoff.step(&state, &asked), []);
    assert_eq!(
        handoff.step(&state, &routing(Routing::PeerPlays(true))),
        [Step::Yield]
    );
    let mut claimed = shared();
    assert_eq!(play(&mut claimed, Playback::Started), [CLAIM]);
    assert_eq!(claimed.step(&state, &asked), []);
    let mut idle = shared();
    // A pause here would reach the players that a bud put back resumes at the same moment.
    assert_eq!(idle.step(&state, &asked), [RELEASE]);
    assert_eq!(play(&mut idle, Playback::Started), [CLAIM]);
}

/// What one fact asks of the handoff and then of the default sink, in the order the policy asks.
fn output(handoff: &mut Handoff, fact: &Fact) -> Option<AudioRequest> {
    handoff.step(&worn_state(), fact);
    handoff.output(fact)
}

#[test]
fn audio_the_other_host_takes_moves_the_default_sink_once_until_a_player_starts() {
    for taken in [Routing::PeerPlays(true), Routing::YieldAsked(Yield::Taken)] {
        let mut handoff = shared();
        let taken = routing(taken);
        assert_eq!(output(&mut handoff, &taken), Some(AudioRequest::MoveAside));
        assert_eq!(output(&mut handoff, &Fact::Changed), None);
        let started = Fact::Playback(Playback::Started);
        assert_eq!(output(&mut handoff, &started), Some(AudioRequest::MoveBack));
    }
}

#[test]
fn a_request_from_putting_the_pods_on_moves_no_sink() {
    let asked = routing(Routing::YieldAsked(Yield::Routed));
    assert_eq!(output(&mut shared(), &asked), None);
}

#[test]
fn a_player_from_before_the_link_holds_the_sink_until_it_stops() {
    let mut handoff = Handoff::default();
    let facts = [
        Fact::Playback(Playback::Started),
        Fact::Link(Signal::Down),
        Fact::Link(Signal::Up { device: peer() }),
        hosts(&[peer()]),
        sink_in(true, SinkState::Running),
        routing(Routing::PeerPlays(true)),
    ];
    for fact in &facts {
        assert_ne!(output(&mut handoff, fact), Some(AudioRequest::MoveAside));
    }
    let stopped = Fact::Playback(Playback::Stopped);
    assert_eq!(
        output(&mut handoff, &stopped),
        Some(AudioRequest::MoveAside)
    );
}

#[test]
fn a_host_that_plays_before_the_sink_is_read_moves_it_at_the_read() {
    let mut handoff = Handoff::default();
    let plays = routing(Routing::PeerPlays(true));
    assert_eq!(output(&mut handoff, &plays), None);
    assert_eq!(output(&mut handoff, &hosts(&[peer()])), None);
    let read = sink_in(true, SinkState::Suspended);
    assert_eq!(output(&mut handoff, &read), Some(AudioRequest::MoveAside));
}
