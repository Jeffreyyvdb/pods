//! The linger and the gate: when a due STOP goes out, and whether a restore follows it.

use pods_proto::model::Model;

use super::*;

fn linked_model(column: Column, number: &str) -> State {
    let mut state = State {
        model: Model::from_number(number),
        model_number: number.to_owned(),
        ..linked(column)
    };
    state.mic_models.confirm(number);
    state
}

fn due_stops_over_playback(number: &str) {
    let cases = [
        (
            "linger",
            Column::Auto,
            phase(Kind::Lingering),
            Fact::Tick,
            SENT.saturating_add(LATER),
        ),
        (
            "off",
            Column::Off,
            phase(Kind::Running),
            Fact::Changed,
            SENT,
        ),
        (
            "late START",
            Column::Auto,
            Phase::Stopped(Stopped::after_start(None, SENT)),
            Fact::Link(Signal::Uplink(UplinkState::Running)),
            SENT.saturating_add(Duration::from_millis(START_ANSWER_MS)),
        ),
        (
            "waiting",
            Column::Auto,
            phase(Kind::Waiting),
            Fact::Changed,
            SENT,
        ),
    ];
    for (case, column, phase, fact, at) in cases {
        let state = linked_model(column, number);
        let mut mic = mic(phase);
        mic.observe_uplink(
            &state,
            &sink_in(true, SinkState::Running),
            SENT,
            &mut Vec::new(),
        );
        let effects = mic.step(&state, &fact, at);
        assert_eq!(requests(&effects), STOP, "{number} {case}: {effects:?}");
        assert_eq!(lines(&effects), [STOP_PLAYBACK_LINE], "{number} {case}");
        assert_eq!(restore_ids(&effects), [], "{number} {case}");

        let stopped = Fact::Link(Signal::Uplink(UplinkState::Stopped));
        let timeout = at.saturating_add(Duration::from_millis(STOP_ANSWER_MS));
        for (fact, at) in [(stopped, at.saturating_add(SOON)), (Fact::Tick, timeout)] {
            let mut stopping = mic;
            let effects = stopping.step(&state, &fact, at);
            assert_eq!(
                restore_ids(&effects),
                [RestoreId(0)],
                "{number} {case} {fact:?}"
            );
        }
    }
}

#[test]
fn airpods_5_stops_over_playback() {
    due_stops_over_playback("A3531");
}

#[test]
fn airpods_5_wireless_case_stops_over_playback() {
    due_stops_over_playback("A3440");
}

#[test]
fn airpods_5_stops_quietly_when_the_sink_is_suspended_or_absent() {
    let state = linked_model(Column::Off, "A3531");
    for quiet in [
        sink_in(true, SinkState::Suspended),
        Fact::Audio(AudioFact::Sink(None)),
    ] {
        let mut mic = mic(phase(Kind::Running));
        let effects = mic.step(&state, &quiet, SENT);
        assert_eq!(requests(&effects), STOP);
        assert_eq!(lines(&effects), [STOP_QUIET_LINE]);
        let stopped = Fact::Link(Signal::Uplink(UplinkState::Stopped));
        assert_eq!(restore_ids(&mic.step(&state, &stopped, SENT)), []);
    }
}

#[test]
fn airpods_5_stops_with_a_restore_after_the_bud_grace() {
    let mut state = linked_model(Column::AlwaysKnown, "A3531");
    for sink in [SinkState::Running, SinkState::Suspended] {
        let mut mic = mic(phase(Kind::Running));
        state.ear = EarReport::from_in_ear(true, true);
        assert_eq!(
            requests(&mic.step(&state, &sink_in(true, sink), SENT)),
            NOTHING
        );
        state.ear = EarReport::default();
        let left = SENT.saturating_add(SOON);
        assert_eq!(requests(&mic.step(&state, &Fact::Changed, left)), NOTHING);
        let due = left.saturating_add(Duration::from_millis(BUD_GRACE_MS));
        let early = due.saturating_sub(Duration::from_millis(1));
        assert_eq!(requests(&mic.step(&state, &Fact::Tick, early)), NOTHING);
        let effects = mic.step(&state, &Fact::Tick, due);
        assert_eq!(requests(&effects), STOP);
        assert_eq!(lines(&effects), [STOP_NOT_WORN_LINE]);
        let stopped = Fact::Link(Signal::Uplink(UplinkState::Stopped));
        assert_eq!(
            restore_ids(&mic.step(&state, &stopped, due)),
            [RestoreId(0)]
        );
    }
}

#[test]
fn airpods_5_sleep_holds_even_a_due_stop_over_playback() {
    let state = linked_model(Column::Auto, "A3531");
    let mut mic = mic(phase(Kind::Lingering));
    mic.step(&state, &sink_in(true, SinkState::Running), SENT);
    let due = SENT.saturating_add(LATER);
    let sleep = Fact::Sleep(SleepEdge::Sleeping);
    assert_eq!(requests(&mic.step(&state, &sleep, due)), NOTHING);
    assert_eq!(requests(&mic.step(&state, &Fact::Tick, due)), NOTHING);
    let wake = Fact::Sleep(SleepEdge::Woke);
    let effects = mic.step(&state, &wake, due);
    assert_eq!(requests(&effects), STOP);
    assert_eq!(lines(&effects), [STOP_PLAYBACK_LINE]);
}

#[test]
fn airpods_5_quiet_sink_releases_a_stop_waiting_since_the_sleep() {
    let due = SENT.saturating_add(LATER);
    for number in ["A3531", "A3440"] {
        for column in [Column::Auto, Column::Off] {
            let awake = linked_model(Column::Auto, number);
            let mut mic = mic(phase(Kind::Lingering));
            mic.step(&awake, &sink_in(true, SinkState::Running), SENT);
            mic.step(&awake, &Fact::Sleep(SleepEdge::Sleeping), SENT);
            let mut state = linked_model(column, number);
            mic.step(&state, &Fact::Changed, due);
            assert_eq!(kind(mic.phase), Kind::Waiting, "{number} {column:?}");
            state.ear = EarReport::default();
            let effects = mic.step(&state, &Fact::Sleep(SleepEdge::Woke), due);
            assert_eq!(requests(&effects), NOTHING, "{number} {column:?}");
            let during_grace = due.saturating_add(SOON);
            let effects = mic.step(&state, &sink_in(true, SinkState::Suspended), during_grace);
            assert_eq!(requests(&effects), STOP, "{number} {column:?}");
            assert_eq!(lines(&effects), [STOP_QUIET_LINE], "{number} {column:?}");
            let stopped = Fact::Link(Signal::Uplink(UplinkState::Stopped));
            let effects = mic.step(&state, &stopped, during_grace);
            assert_eq!(restore_ids(&effects), [], "{number} {column:?}");
        }
    }
}

#[test]
fn airpods_5_headset_profile_blocks_stop_and_restore() {
    let state = State {
        audio_server: AudioServer::Up,
        ..linked_model(Column::Off, "A3531")
    };
    let mut mic = mic(phase(Kind::Running));
    let blocked = Fact::Audio(AudioFact::Headset(true));
    let cleared = Fact::Audio(AudioFact::Headset(false));
    assert_eq!(requests(&mic.step(&state, &blocked, SENT)), NOTHING);
    let playing = sink_in(true, SinkState::Running);
    let effects = mic.step(&state, &playing, SENT);
    assert_eq!(requests(&effects), NOTHING);
    assert_eq!(restore_ids(&effects), []);
    let effects = mic.step(&state, &cleared, SENT);
    assert_eq!(requests(&effects), STOP);
    assert_eq!(lines(&effects), [STOP_PLAYBACK_LINE]);
    mic.step(&state, &blocked, SENT);
    let stopped = Fact::Link(Signal::Uplink(UplinkState::Stopped));
    assert_eq!(restore_ids(&mic.step(&state, &stopped, SENT)), []);
}

#[test]
fn airpods_5_owes_stop_until_the_stall_retry_window_ends() {
    let state = linked_model(Column::Off, "A3531");
    let retry = watch().retry(Try::FIRST.next().unwrap(), SENT);
    let mut mic = mic(Phase::Running(Hold::Wanted, retry));
    let effects = mic.step(&state, &sink_in(true, SinkState::Running), SENT);
    assert_eq!(requests(&effects), NOTHING);
    assert_eq!(lines(&effects), [STOP_OWED_LINE]);
    let due = SENT.saturating_add(Duration::from_millis(UPLINK_STALL_MS));
    let effects = mic.step(&state, &Fact::Tick, due);
    assert_eq!(requests(&effects), STOP);
    assert_eq!(lines(&effects), [STOP_PLAYBACK_LINE]);
}

#[test]
fn airpods_5_stops_and_requests_a_restore_with_the_audio_server_down() {
    let mut state = linked_model(Column::AlwaysKnown, "A3531");
    let mut mic = mic(phase(Kind::Running));
    mic.step(&state, &sink_in(true, SinkState::Suspended), SENT);
    state.microphone.set_preference(MicPref::Off);
    state.audio_server = AudioServer::Down;
    let effects = mic.step(&state, &Fact::Audio(AudioFact::Down), SENT);
    assert_eq!(requests(&effects), STOP);
    assert_eq!(lines(&effects), [STOP_PLAYBACK_LINE]);
    let stopped = Fact::Link(Signal::Uplink(UplinkState::Stopped));
    assert_eq!(
        restore_ids(&mic.step(&state, &stopped, SENT)),
        [RestoreId(0)]
    );
}

#[test]
fn other_models_still_wait_on_running_and_idle_sinks() {
    for number in ["A3064", "A3055", "A0000"] {
        for sink in [SinkState::Running, SinkState::Idle] {
            for (column, line) in [
                (Column::Auto, STOP_WAITS_LINE),
                (Column::Off, STOP_OWED_PLAYING_LINE),
            ] {
                let state = linked_model(column, number);
                let mut mic = mic(phase(Kind::Lingering));
                let due = SENT.saturating_add(LATER);
                let effects = mic.step(&state, &sink_in(true, sink), due);
                assert_eq!(requests(&effects), NOTHING, "{number} {sink:?} {column:?}");
                assert_eq!(lines(&effects), [line], "{number} {sink:?} {column:?}");
                assert_eq!(kind(mic.phase), Kind::Waiting);
            }
        }
    }
}

#[test]
fn off_shows_stopping_until_the_owed_stop_completes() {
    let mut state = linked(Column::AlwaysKnown);
    let mut mic = mic(phase(Kind::Running));
    let playing = sink_in(true, SinkState::Running);
    assert_eq!(requests(&mic.step(&state, &playing, SENT)), NOTHING);
    mic.show(&mut state);
    assert_eq!(state.microphone.code(), MicCode::Live);

    state.microphone.set_preference(MicPref::Off);
    let written = SENT.saturating_add(SOON);
    assert_eq!(
        requests(&mic.step(&state, &Fact::Changed, written)),
        NOTHING
    );
    assert_eq!(hold(&mic).deadline(), None);
    mic.show(&mut state);
    assert_eq!(state.microphone.code(), MicCode::Stopping);

    let suspended = written.saturating_add(LATER);
    let quiet = sink_in(true, SinkState::Suspended);
    assert_eq!(requests(&mic.step(&state, &quiet, suspended)), STOP);
    mic.show(&mut state);
    assert_eq!(state.microphone.code(), MicCode::Stopping);

    let stopped = Fact::Link(Signal::Uplink(UplinkState::Stopped));
    assert_eq!(requests(&mic.step(&state, &stopped, suspended)), NOTHING);
    mic.show(&mut state);
    assert_eq!(state.microphone.code(), MicCode::Off);
}

#[test]
fn the_gate_lets_a_due_stop_out_only_with_no_bud_worn_or_a_quiet_sink() {
    let absent = Fact::Audio(AudioFact::Sink(None));
    let down = Fact::Audio(AudioFact::Down);
    for (worn, fact, to) in [
        (true, &Fact::Changed, Kind::Waiting),
        (true, &sink_in(true, SinkState::Running), Kind::Waiting),
        (true, &sink_in(true, SinkState::Idle), Kind::Waiting),
        (true, &down, Kind::Waiting),
        (
            true,
            &sink_in(true, SinkState::Suspended),
            Kind::StoppingQuiet,
        ),
        (true, &absent, Kind::StoppingQuiet),
        (false, &Fact::Changed, Kind::Stopping),
        (false, &sink_in(true, SinkState::Running), Kind::Stopping),
    ] {
        let mut state = linked(Column::Auto);
        state.ear = EarReport::from_in_ear(worn, false);
        let unworn = (!worn).then_some(LEFT);
        let mut mic = mic(Phase::Running(Hold::Waiting { unworn }, watch()));
        let effects = mic.step(&state, fact, SENT);
        assert_eq!(kind(mic.phase), to, "{worn} {fact:?}");
        let sent = if to == Kind::Waiting { NOTHING } else { STOP };
        assert_eq!(requests(&effects), sent, "{worn} {fact:?}");
    }
}

#[test]
fn a_quiet_sink_ends_the_linger_in_a_stop_and_a_server_gone_holds_it() {
    let end = SENT.saturating_add(Duration::from_millis(UPLINK_LINGER_MS));
    let state = linked(Column::Auto);
    let quiet = sink_in(true, SinkState::Suspended);
    let down = Fact::Audio(AudioFact::Down);
    let playing = sink_in(true, SinkState::Running);
    for (facts, sent, to) in [
        (vec![quiet.clone()], STOP, Kind::StoppingQuiet),
        (vec![quiet.clone(), down], NOTHING, Kind::Waiting),
        (vec![quiet, playing], NOTHING, Kind::Waiting),
    ] {
        let mut mic = mic(phase(Kind::Lingering));
        for fact in &facts {
            assert_eq!(requests(&mic.step(&state, fact, SENT)), NOTHING);
        }
        assert_eq!(kind(mic.phase), Kind::Lingering, "{facts:?}");
        assert_eq!(
            requests(&mic.step(&state, &Fact::Tick, end)),
            sent,
            "{facts:?}"
        );
        assert_eq!(kind(mic.phase), to, "{facts:?}");
    }
}

#[test]
fn the_linger_counts_from_the_want_and_the_grace_from_the_last_bud() {
    let linger = Duration::from_millis(UPLINK_LINGER_MS);
    let grace = Duration::from_millis(BUD_GRACE_MS);
    let mut mic = mic(phase(Kind::Running));
    let mut state = linked(Column::Auto);
    drop(mic.step(&state, &Fact::Changed, SENT));
    assert_eq!(hold(&mic).deadline(), Some(SENT.saturating_add(linger)));
    let left = SENT.saturating_add(SOON);
    state.ear = EarReport::default();
    drop(mic.step(&state, &Fact::Changed, left));
    assert_eq!(mic.deadline(), Some(left.saturating_add(grace)));
    let early = left
        .saturating_add(grace)
        .saturating_sub(Duration::from_millis(1));
    assert_eq!(requests(&mic.step(&state, &Fact::Tick, early)), NOTHING);
    assert_eq!(kind(mic.phase), Kind::Lingering);
    state.ear = EarReport::from_in_ear(true, false);
    drop(mic.step(&state, &Fact::Changed, left.saturating_add(SOON)));
    assert_eq!(hold(&mic).deadline(), Some(SENT.saturating_add(linger)));
    let early = SENT
        .saturating_add(linger)
        .saturating_sub(Duration::from_millis(1));
    assert_eq!(
        lines(&mic.step(&state, &Fact::Tick, early)),
        Vec::<&str>::new()
    );
    assert_eq!(kind(mic.phase), Kind::Lingering);
    let effects = mic.step(&state, &Fact::Tick, SENT.saturating_add(linger));
    assert_eq!(lines(&effects), [STOP_WAITS_LINE]);
    assert_eq!(
        lines(&mic.step(&state, &Fact::Changed, SENT)),
        Vec::<&str>::new()
    );
}

#[test]
fn a_bud_taken_out_while_the_stop_waits_gets_the_grace() {
    let grace = Duration::from_millis(BUD_GRACE_MS);
    for column in [Column::Auto, Column::Off] {
        let mut mic = mic(phase(Kind::Waiting));
        let mut state = linked(column);
        state.ear = EarReport::default();
        let effects = mic.step(&state, &Fact::Changed, SENT);
        assert_eq!(requests(&effects), NOTHING, "{column:?}");
        assert_eq!(kind(mic.phase), Kind::Waiting, "{column:?}");
        let due = SENT.saturating_add(grace);
        assert_eq!(mic.deadline(), Some(due), "{column:?}");
        let early = due.saturating_sub(Duration::from_millis(1));
        let effects = mic.step(&state, &Fact::Tick, early);
        assert_eq!(requests(&effects), NOTHING, "{column:?}");
        assert_eq!(kind(mic.phase), Kind::Waiting, "{column:?}");
        let effects = mic.step(&state, &Fact::Tick, due);
        assert_eq!(requests(&effects), STOP, "{column:?}");
        assert_eq!(kind(mic.phase), Kind::Stopping, "{column:?}");
    }
}

#[test]
fn each_stop_logs_the_word_of_the_gate_and_only_a_quiet_one_skips_the_restore() {
    for column in [Column::Auto, Column::Off] {
        for word in [Word::Quiet, Word::NotWorn] {
            let mut state = linked(column);
            let (fact, unworn) = if word == Word::Quiet {
                (sink_in(true, SinkState::Suspended), None)
            } else {
                state.ear = EarReport::default();
                (Fact::Changed, Some(LEFT))
            };
            let mut mic = mic(Phase::Running(Hold::Waiting { unworn }, watch()));
            assert_eq!(
                lines(&mic.step(&state, &fact, SENT)),
                [word.line()],
                "{column:?} {word:?}"
            );
            let marker = Fact::Link(Signal::Uplink(UplinkState::Stopped));
            let effects = mic.step(&state, &marker, SENT);
            let restore = effects.contains(&Effect::Audio(AudioRequest::Restore(RestoreId(0))));
            assert_eq!(restore, word != Word::Quiet, "{column:?} {word:?}");
        }
    }
}

#[test]
fn off_owes_the_stop_through_the_gate_and_exit_stops_at_once() {
    let lingering = Hold::Lingering {
        since: SENT,
        unworn: None,
    };
    let waiting = Hold::Waiting { unworn: Some(LEFT) };
    for from in [Hold::Wanted, Hold::Late, lingering] {
        for (worn, quiet, sent, to, line) in [
            (true, false, NOTHING, Kind::Waiting, STOP_OWED_PLAYING_LINE),
            (true, true, STOP, Kind::StoppingQuiet, Word::Quiet.line()),
            (false, false, STOP, Kind::Stopping, Word::NotWorn.line()),
        ] {
            let mut state = linked(Column::Off);
            state.ear = EarReport::from_in_ear(worn, false);
            let mut mic = Mic {
                audio: Audio {
                    quiet,
                    ..Audio::default()
                },
                ..mic(Phase::Running(from, watch()))
            };
            let effects = mic.step(&state, &Fact::Changed, SENT);
            let cell = format!("Off {from:?} {worn} {quiet}");
            assert_eq!(requests(&effects), sent, "{cell}");
            assert_eq!(kind(mic.phase), to, "{cell}");
            assert_eq!(lines(&effects), [line], "{cell}");
            assert!(!effects.contains(&Effect::Exited), "{cell}");
        }
    }
    for from in [Hold::Wanted, Hold::Late, lingering, waiting] {
        for (worn, quiet, to, line, restores) in [
            (true, false, Kind::Stopping, Word::Exit.line(), true),
            (true, true, Kind::StoppingQuiet, Word::Quiet.line(), false),
            (false, true, Kind::StoppingQuiet, Word::Quiet.line(), false),
            (false, false, Kind::Stopping, Word::NotWorn.line(), true),
        ] {
            let mut state = linked(Column::Exit);
            state.ear = EarReport::from_in_ear(worn, false);
            let mut mic = Mic {
                exiting: true,
                audio: Audio {
                    quiet,
                    ..Audio::default()
                },
                ..mic(Phase::Running(from, watch()))
            };
            let effects = mic.step(&state, &Fact::Changed, SENT);
            let cell = format!("Exit {from:?} {worn} {quiet}");
            assert_eq!(requests(&effects), STOP, "{cell}");
            assert_eq!(kind(mic.phase), to, "{cell}");
            assert_eq!(lines(&effects), [line], "{cell}");
            assert!(!effects.contains(&Effect::Exited), "{cell}");
            let marker = Fact::Link(Signal::Uplink(UplinkState::Stopped));
            let stopped = mic.step(&state, &marker, SENT);
            let has_restore = stopped.contains(&Effect::Audio(AudioRequest::Restore(RestoreId(0))));
            assert_eq!(has_restore, restores, "{cell}");
        }
    }
}
