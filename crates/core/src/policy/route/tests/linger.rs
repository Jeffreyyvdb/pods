//! A recorder arriving at the end of the uplink linger may still need its route.

use pods_proto::doap::ArmFailure;
use pods_proto::model::Model;

use super::*;
use crate::policy::SleepEdge;
use crate::policy::audio::{AudioRequest, SinkState};
use crate::policy::mic::{
    STOP_EXIT_LINE, STOP_NOT_WORN_LINE, STOP_PLAYBACK_LINE, STOP_QUIET_LINE, STOP_WAITS_LINE,
    UPLINK_LINGER_MS, UPLINK_STALL_MS,
};
use crate::policy::tests::sink_in;
use crate::state::MicCode;

const DUE: Duration = Duration::from_millis(UPLINK_LINGER_MS);
const LINK_AT: Duration = Duration::from_millis(UPLINK_LINGER_MS - 50);
const AFTER_DUE: Duration = Duration::from_millis(UPLINK_LINGER_MS + 10);
const LEAVE_EARLY: Duration = Duration::from_millis(UPLINK_LINGER_MS - 30);
const STALLED_AT: Duration = Duration::from_millis(UPLINK_LINGER_MS - 40);
const ROUTE_DUE: Duration = Duration::from_millis(UPLINK_LINGER_MS - 50 + ROUTE_WAIT_MS);
const UNARMED: DictationFact = DictationFact::ArmFailed(ArmFailure::NoService);
const STOP: Effect = Effect::Uplink(UplinkRequest::Stop);
const CASES: [(&str, SinkState, &str); 3] = [
    ("A3531", SinkState::Running, STOP_PLAYBACK_LINE),
    ("A3440", SinkState::Running, STOP_PLAYBACK_LINE),
    ("A3064", SinkState::Suspended, STOP_QUIET_LINE),
];

fn recording(linked: bool) -> Fact {
    Fact::Mic(MicFact::Recording(OpenId::default(), linked))
}

/// An uplink lingering since zero, its packets first counted at `heard_at`.
fn lingering(
    model: &str,
    sink: SinkState,
    dictation: DictationFact,
    heard_at: Duration,
) -> (Policy, State) {
    let mut state = linked_auto();
    state.model_number = model.to_owned();
    state.model = Model::from_number(model);
    state.mic_models.confirm(model);
    let mut policy = Policy::default();
    for fact in [
        Fact::Link(Signal::Up { device: device() }),
        Fact::Dictation(dictation),
        sink_in(true, sink),
        Fact::Mic(MicFact::Up(OpenId::default())),
        Fact::Audio(AudioFact::Recorders(CALL)),
    ] {
        drop(policy.step(&state, fact, Duration::ZERO));
    }
    let effects = policy.step(&state, recording(true), Duration::ZERO);
    assert!(effects.contains(&Effect::Uplink(UplinkRequest::Start)));
    assert_eq!(policy.edge.route(), Some(Route::Uplink));
    drop(policy.step(
        &state,
        Fact::Link(Signal::Uplink(UplinkState::Running)),
        Duration::ZERO,
    ));
    drop(policy.step(&state, recording(false), Duration::ZERO));
    drop(policy.step(&state, Fact::Mic(MicFact::Heard { packets: 1 }), heard_at));
    (policy, state)
}

fn recorder_awaiting_route(model: &str, sink: SinkState) -> (Policy, State) {
    let (mut policy, state) = lingering(model, sink, DictationFact::Armed, LINK_AT);
    assert_eq!(policy.deadline(), Some(DUE));

    let effects = policy.step(&state, recording(true), LINK_AT);
    assert!(!effects.contains(&STOP), "{model}: {effects:?}");
    assert!(policy.mic_recording());
    assert!(matches!(policy.edge, Edge::Waiting(at) if at == LINK_AT));
    (policy, state)
}

#[test]
fn awaiting_route_uses_the_route_deadline() {
    for (model, sink, _) in CASES {
        let (policy, _) = recorder_awaiting_route(model, sink);
        assert_eq!(policy.deadline(), Some(ROUTE_DUE), "{model}");
        assert!(policy.deadline().is_some_and(|at| at > DUE));
    }
}

fn keeps_the_uplink_across_expiry(model: &str, sink: SinkState) {
    let (mut policy, mut state) = recorder_awaiting_route(model, sink);
    let expiry = policy.step(&state, Fact::Tick, DUE);
    assert!(expiry.is_empty(), "{model}: {expiry:?}");
    assert!(!expiry.contains(&Effect::Log(STOP_WAITS_LINE.to_owned())));
    assert_eq!(policy.deadline(), Some(ROUTE_DUE), "{model}");
    assert!(policy.deadline().is_some_and(|at| at > DUE));

    let list = Fact::Audio(AudioFact::Recorders(CALL));
    let effects = policy.step(&state, list, AFTER_DUE);
    assert_eq!(policy.edge.route(), Some(Route::Uplink), "{model}");
    assert!(!effects.iter().any(|effect| matches!(
        effect,
        Effect::Uplink(_) | Effect::Audio(AudioRequest::Restore(_))
    )));
    policy.show_mic(&mut state);
    assert_eq!(state.microphone.code(), MicCode::Recording, "{model}");
}

#[test]
fn awaiting_route_keeps_the_airpods_5_uplink_over_playback() {
    keeps_the_uplink_across_expiry("A3531", SinkState::Running);
}

#[test]
fn awaiting_route_keeps_the_airpods_5_wireless_case_uplink_over_playback() {
    keeps_the_uplink_across_expiry("A3440", SinkState::Running);
}

#[test]
fn awaiting_route_keeps_the_uplink_with_a_quiet_sink() {
    keeps_the_uplink_across_expiry("A3064", SinkState::Suspended);
}

#[test]
fn awaiting_route_hands_off_to_doap_after_expiry() {
    for (model, sink, _) in CASES {
        let (mut policy, state) = recorder_awaiting_route(model, sink);
        drop(policy.step(&state, Fact::Tick, DUE));
        let list = Fact::Audio(AudioFact::Recorders(DICTATION));
        let effects = policy.step(&state, list, AFTER_DUE);
        assert_eq!(policy.edge.route(), Some(Route::Dictation), "{model}");
        assert!(effects.contains(&STOP), "{model}: {effects:?}");
        assert!(effects.contains(&Effect::Log("mic: stop sent (dictation)".to_owned())));
    }
}

#[test]
fn awaiting_route_releases_the_due_stop_when_the_recorder_leaves() {
    for (model, sink, line) in CASES {
        let (mut policy, state) = recorder_awaiting_route(model, sink);
        drop(policy.step(&state, Fact::Tick, DUE));
        let effects = policy.step(&state, recording(false), AFTER_DUE);
        assert!(!policy.mic_recording());
        assert_eq!(policy.edge.deadline(), None);
        assert!(effects.contains(&STOP), "{model}: {effects:?}");
        assert!(effects.contains(&Effect::Log(line.to_owned())));

        let stopped = Fact::Link(Signal::Uplink(UplinkState::Stopped));
        let effects = policy.step(&state, stopped, AFTER_DUE);
        let restores = effects
            .iter()
            .filter(|effect| matches!(effect, Effect::Audio(AudioRequest::Restore(_))))
            .count();
        assert_eq!(restores, usize::from(sink == SinkState::Running), "{model}");
    }
}

#[test]
fn awaiting_route_keeps_the_original_linger_if_the_recorder_leaves_early() {
    for (model, sink, line) in CASES {
        let (mut policy, state) = recorder_awaiting_route(model, sink);
        let effects = policy.step(&state, recording(false), LEAVE_EARLY);
        assert!(!effects.contains(&STOP), "{model}: {effects:?}");
        assert_eq!(policy.deadline(), Some(DUE), "{model}");
        let effects = policy.step(&state, Fact::Tick, DUE);
        assert!(effects.contains(&STOP), "{model}: {effects:?}");
        assert!(effects.contains(&Effect::Log(line.to_owned())));
    }
}

#[test]
fn awaiting_route_allows_immediate_off_and_exit() {
    for (model, sink, off_line) in CASES {
        let (mut policy, mut state) = recorder_awaiting_route(model, sink);
        state.microphone.set_preference(MicPref::Off);
        let effects = policy.step(&state, Fact::Changed, LINK_AT);
        assert!(effects.contains(&STOP), "{model} off: {effects:?}");
        assert!(effects.contains(&Effect::Log(off_line.to_owned())));

        let (mut policy, state) = recorder_awaiting_route(model, sink);
        let effects = policy.step(&state, Fact::Exit, LINK_AT);
        assert!(effects.contains(&STOP), "{model} exit: {effects:?}");
        let exit_line = if sink == SinkState::Running {
            STOP_EXIT_LINE
        } else {
            STOP_QUIET_LINE
        };
        assert!(effects.contains(&Effect::Log(exit_line.to_owned())));
    }
}

#[test]
fn awaiting_route_keeps_the_uplink_when_held_counts_decide() {
    for (model, sink, _) in CASES {
        let (mut policy, mut state) = recorder_awaiting_route(model, sink);
        drop(policy.step(&state, Fact::Tick, DUE));
        let effects = policy.step(&state, Fact::Tick, ROUTE_DUE);
        assert_eq!(policy.edge.route(), Some(Route::Uplink), "{model}");
        assert!(!effects.contains(&STOP), "{model}: {effects:?}");
        policy.show_mic(&mut state);
        assert_eq!(state.microphone.code(), MicCode::Recording, "{model}");
    }
}

#[test]
fn a_sleep_while_awaiting_route_stops_only_through_an_open_gate() {
    for (model, sink, _) in CASES {
        let (mut policy, state) = recorder_awaiting_route(model, sink);
        let effects = policy.step(&state, Fact::Sleep(SleepEdge::Sleeping), LEAVE_EARLY);
        let quiet = sink == SinkState::Suspended;
        assert_eq!(effects.contains(&STOP), quiet, "{model}: {effects:?}");
        let effects = policy.step(&state, Fact::Tick, ROUTE_DUE);
        assert!(!effects.contains(&STOP), "{model}: {effects:?}");
        assert!(policy.mic.deadline().is_none_or(|at| at > ROUTE_DUE));
    }
}

#[test]
fn a_decided_route_releases_the_stop_of_an_unworn_recorder() {
    for (model, sink, _) in CASES {
        let (mut policy, mut state) = recorder_awaiting_route(model, sink);
        state.ear = EarReport::from_in_ear(false, false);
        for (fact, at) in [(Fact::Changed, LEAVE_EARLY), (Fact::Tick, DUE)] {
            let effects = policy.step(&state, fact, at);
            assert!(!effects.contains(&STOP), "{model}: {effects:?}");
        }
        let list = Fact::Audio(AudioFact::Recorders(CALL));
        let effects = policy.step(&state, list, AFTER_DUE);
        assert!(policy.mic_recording());
        assert!(effects.contains(&Effect::Log(STOP_NOT_WORN_LINE.to_owned())));
    }
}

#[test]
fn awaiting_route_holds_a_stop_that_waited_for_playback() {
    let (mut policy, state) = lingering("A3064", SinkState::Running, DictationFact::Armed, LINK_AT);
    let effects = policy.step(&state, Fact::Tick, DUE);
    assert!(effects.contains(&Effect::Log(STOP_WAITS_LINE.to_owned())));
    drop(policy.step(&state, recording(true), DUE));
    let effects = policy.step(&state, sink_in(true, SinkState::Suspended), AFTER_DUE);
    assert!(!effects.contains(&STOP), "{effects:?}");

    let effects = policy.step(&state, recording(false), AFTER_DUE);
    assert!(effects.contains(&Effect::Log(STOP_QUIET_LINE.to_owned())));
}

#[test]
fn awaiting_route_holds_the_stop_of_a_late_start() {
    for (model, sink, line) in CASES {
        let (mut policy, state) = lingering(model, sink, DictationFact::Armed, LINK_AT);
        for uplink in [UplinkState::Stopped, UplinkState::Running] {
            drop(policy.step(&state, Fact::Link(Signal::Uplink(uplink)), LINK_AT));
        }
        drop(policy.step(&state, recording(true), LINK_AT));
        let effects = policy.step(&state, Fact::Mic(MicFact::FirstAudio), LINK_AT);
        assert!(!effects.contains(&STOP), "{model}: {effects:?}");

        let effects = policy.step(&state, recording(false), LINK_AT);
        assert!(effects.contains(&Effect::Log(line.to_owned())), "{model}");
    }
}

fn hint_while_awaiting_route(policy: &mut Policy, state: &mut State) {
    state.audio_server = AudioServer::Up;
    for fact in [
        recording(true),
        Fact::Audio(AudioFact::Headset(false)),
        Fact::Audio(AudioFact::Hint(true)),
    ] {
        drop(policy.step(state, fact, LINK_AT));
    }
    assert!(matches!(policy.edge, Edge::Waiting(_)));
}

fn hint_and_recorder_leave(policy: &mut Policy, state: &State) {
    for fact in [Fact::Audio(AudioFact::Hint(false)), recording(false)] {
        let effects = policy.step(state, fact, LEAVE_EARLY);
        assert!(!effects.contains(&STOP), "{effects:?}");
    }
}

#[test]
fn a_hint_while_awaiting_route_restarts_the_linger() {
    for (model, sink, line) in CASES {
        let (mut policy, mut state) = lingering(model, sink, UNARMED, LINK_AT);
        hint_while_awaiting_route(&mut policy, &mut state);
        hint_and_recorder_leave(&mut policy, &state);
        let effects = policy.step(&state, Fact::Tick, DUE);
        assert!(!effects.contains(&STOP), "{model}: {effects:?}");

        let restarted = LEAVE_EARLY.saturating_add(DUE);
        let effects = policy.step(&state, Fact::Tick, restarted);
        assert!(effects.contains(&Effect::Log(line.to_owned())), "{model}");
    }
}

#[test]
fn a_stall_retry_while_awaiting_route_leaves_no_passed_deadline() {
    let heard_at = STALLED_AT.saturating_sub(Duration::from_millis(UPLINK_STALL_MS));
    for (model, sink, _) in CASES {
        let (mut policy, mut state) = lingering(model, sink, UNARMED, heard_at);
        hint_while_awaiting_route(&mut policy, &mut state);
        let heard = Fact::Mic(MicFact::Heard { packets: 1 });
        let effects = policy.step(&state, heard, STALLED_AT);
        assert!(effects.contains(&Effect::Uplink(UplinkRequest::Start)));

        hint_and_recorder_leave(&mut policy, &state);
        drop(policy.step(&state, Fact::Tick, DUE));
        assert!(policy.mic.deadline().is_some_and(|at| at > DUE), "{model}");
    }
}
