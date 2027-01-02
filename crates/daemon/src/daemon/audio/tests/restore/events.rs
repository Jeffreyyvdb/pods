//! The requests each subscription event causes, against an audio server on a private socket.

use std::fs;
use std::time::Duration;

use crate::daemon::audio::wire::fixture::{
    Command, CommandTag, SinkInfo, SinkState, SourceInfo, SourceOutputInfo, SubscriptionEvent,
    SubscriptionEventFacility, SubscriptionEventType, TagWriter, write_command_message,
    write_payload,
};
use pods_core::policy::audio::{AUDIO_CALL_TIMEOUT_MS, AudioFact, AudioRequest, Recorders};
use pods_core::policy::route::DICTATION_RECORDERS;
use pods_core::state::{MicCode, State};
use tempfile::TempDir;
use tokio::io::AsyncWriteExt;
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;
use tokio::time::{sleep, timeout};

use super::super::super::streams::tests::{source, stream_on};
use super::super::super::wire::tests::{read_request, sink as listed_sink};
use super::super::super::{Input, SOCKET, queue, run, stop};
use super::super::{DEVICE, HALF, NORM};
use super::{
    FACTS, MICROPHONE_INDEX, SINK_INDEX, answer, first_restore, microphone, output, reply,
    source_up,
};
use crate::daemon::paused::on_paused_clock;

const VOLUME_CHANGES: usize = 10;
const EVENT_SEQUENCE: u32 = u32::MAX;
/// On the paused clock, an idle socket has had time to deliver the next immediate request.
const QUIET: Duration = Duration::from_millis(1);
const ALL_READS: [CommandTag; 6] = [
    CommandTag::GetServerInfo,
    CommandTag::GetSinkInfoList,
    CommandTag::GetCardInfoList,
    CommandTag::GetClientInfoList,
    CommandTag::GetSourceInfoList,
    CommandTag::GetSourceOutputInfoList,
];
const LIST: CommandTag = CommandTag::GetSourceOutputInfoList;
const SOURCES: CommandTag = CommandTag::GetSourceInfoList;
/// The index the server gives the microphone's source when it opens it again.
const REOPENED_INDEX: u32 = MICROPHONE_INDEX + 1;
const CALL_TIMEOUT: Duration = Duration::from_millis(AUDIO_CALL_TIMEOUT_MS);
/// Inside the adapter's wait for one answer.
const LATE: Duration = Duration::from_millis(AUDIO_CALL_TIMEOUT_MS - 1);
const CALL: Recorders = Recorders {
    dictation: 0,
    other: 1,
};
const ENDED: [AudioFact; 2] = [
    AudioFact::Recording(false),
    AudioFact::Recorders(Recorders {
        dictation: 0,
        other: 0,
    }),
];

struct AudioServer {
    listener: UnixListener,
    stream: UnixStream,
    pending: Vec<u8>,
    facts: mpsc::Receiver<Input>,
    requests: mpsc::Sender<AudioRequest>,
    adapter: JoinHandle<()>,
    _dir: TempDir,
    named: watch::Sender<State>,
    volume: u32,
    sources: Vec<SourceInfo>,
    recorders: Vec<SourceOutputInfo>,
    answered: Vec<CommandTag>,
}

impl AudioServer {
    async fn open() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join(SOCKET);
        fs::create_dir_all(socket.parent().unwrap()).unwrap();
        let listener = UnixListener::bind(socket).unwrap();
        let (inputs, facts) = mpsc::channel(FACTS);
        let (requests, asked) = queue();
        let (named, state) = watch::channel(source_up());
        let adapter = tokio::spawn(run(
            inputs,
            asked,
            dir.path().to_path_buf(),
            state,
            watch::channel(None).0,
            crate::daemon::audio::Aside::default(),
        ));
        let device = DEVICE.parse().unwrap();
        requests
            .send(AudioRequest::Follow(Some(device)))
            .await
            .unwrap();
        let (stream, _) = listener.accept().await.unwrap();
        let mut server = Self {
            listener,
            stream,
            pending: Vec::new(),
            facts,
            requests,
            adapter,
            _dir: dir,
            named,
            volume: NORM,
            sources: vec![source(MICROPHONE_INDEX, &microphone(), None)],
            recorders: Vec::new(),
            answered: Vec::new(),
        };
        for expected in [
            CommandTag::Auth,
            CommandTag::SetClientName,
            CommandTag::Subscribe,
            CommandTag::GetServerInfo,
            CommandTag::GetSinkInfoList,
            CommandTag::GetCardInfoList,
            CommandTag::GetClientInfoList,
            CommandTag::GetSourceInfoList,
            CommandTag::SetDefaultSource,
            CommandTag::GetSourceOutputInfoList,
        ] {
            let (seq, command) = read_request(&mut server.stream, &mut server.pending).await;
            server.answer(seq, &command).await;
            assert_eq!(server.answered.last(), Some(&expected));
        }
        server.answered.clear();
        assert_eq!(server.fact().await, AudioFact::Up);
        assert_eq!(server.fact().await, AudioFact::Card(false));
        assert!(matches!(server.fact().await, AudioFact::Sink(Some(_))));
        assert_eq!(server.fact().await, AudioFact::Headset(false));
        server
    }

    async fn answer(&mut self, seq: u32, command: &Command) {
        let state = SinkState::Running;
        let tag = command.tag();
        let bytes = if tag == CommandTag::GetSinkInfoList {
            let sink = SinkInfo {
                state,
                ..listed_sink(SINK_INDEX, &output(), &[self.volume])
            };
            reply(seq, &vec![sink])
        } else if tag == SOURCES {
            reply(seq, &self.sources)
        } else if tag == LIST {
            reply(seq, &self.recorders)
        } else {
            answer(seq, command, state, Some(&microphone()))
        };
        self.stream.write_all(&bytes).await.unwrap();
        self.answered.push(tag);
    }

    async fn answer_until_quiet(&mut self) {
        while let Ok((seq, command)) =
            timeout(QUIET, read_request(&mut self.stream, &mut self.pending)).await
        {
            self.answer(seq, &command).await;
        }
    }

    async fn announce(&mut self, bytes: &[u8]) {
        self.stream.write_all(bytes).await.unwrap();
        self.answer_until_quiet().await;
    }

    async fn fact(&mut self) -> AudioFact {
        let Some(Input::Audio(fact)) = self.facts.recv().await else {
            panic!("the audio adapter did not report a fact");
        };
        fact
    }

    /// Every fact told and not read yet, in order.
    fn told(&mut self) -> Vec<AudioFact> {
        let mut told = Vec::new();
        while let Ok(Input::Audio(fact)) = self.facts.try_recv() {
            told.push(fact);
        }
        told
    }

    /// The next request, a read of the record streams, left unanswered.
    async fn list_asked(&mut self) -> (u32, Command) {
        let next = read_request(&mut self.stream, &mut self.pending);
        let (seq, command) = timeout(CALL_TIMEOUT, next)
            .await
            .expect("the record streams were not read");
        assert_eq!(command.tag(), LIST);
        (seq, command)
    }

    /// Removes every record stream and answers the first read after it, so the list read is empty.
    async fn empty(&mut self) {
        self.recorders.clear();
        let removed = recorder_event(SubscriptionEventType::Removed);
        self.stream.write_all(&removed).await.unwrap();
        let (seq, command) = self.list_asked().await;
        self.answer(seq, &command).await;
    }

    /// The next request, left unanswered.
    async fn asked(&mut self) -> (u32, Command) {
        read_request(&mut self.stream, &mut self.pending).await
    }

    /// Opens the microphone's source again under a new index with one call recorder on it, and announces the source.
    async fn reopen_the_source(&mut self) {
        self.sources = vec![source(REOPENED_INDEX, &microphone(), None)];
        self.recorders = vec![stream_on(REOPENED_INDEX, None)];
        let opened = source_event(SubscriptionEventType::New, REOPENED_INDEX);
        self.stream.write_all(&opened).await.unwrap();
    }

    async fn finish(self) -> Vec<CommandTag> {
        drop(self.requests);
        stop(self.adapter).await;
        self.answered
    }
}

fn event(
    facility: SubscriptionEventFacility,
    kind: SubscriptionEventType,
    index: Option<u32>,
) -> Vec<u8> {
    let command = Command::SubscribeEvent(SubscriptionEvent {
        event_facility: facility,
        event_type: kind,
        index,
    });
    let mut bytes = Vec::new();
    write_command_message(&mut bytes, EVENT_SEQUENCE, &command).unwrap();
    bytes
}

fn event_without_index() -> Vec<u8> {
    let mut payload = Vec::new();
    let mut tags = TagWriter(&mut payload);
    tags.u32(CommandTag::SubscribeEvent.number());
    tags.u32(EVENT_SEQUENCE);
    tags.u32(SubscriptionEventFacility::Sink.number() | SubscriptionEventType::Changed.number());
    let mut bytes = Vec::new();
    write_payload(&mut bytes, &payload).unwrap();
    bytes
}

#[test]
#[expect(
    clippy::print_stderr,
    reason = "reports the measured count on both builds"
)]
fn ten_sink_volume_events_read_only_the_sink_list() {
    let answered = on_paused_clock(async {
        let mut server = AudioServer::open().await;
        let changed = event(
            SubscriptionEventFacility::Sink,
            SubscriptionEventType::Changed,
            Some(SINK_INDEX),
        );
        for (volume, percent) in [(HALF, 50), (NORM, 100)]
            .into_iter()
            .cycle()
            .take(VOLUME_CHANGES)
        {
            server.volume = volume;
            server.announce(&changed).await;
            let AudioFact::Sink(Some(sink)) = server.fact().await else {
                panic!("the sink volume change was not reported");
            };
            assert_eq!(sink.volume.get(), percent);
        }
        server.finish().await
    });
    eprintln!("ten sink volume events: {} calls", answered.len());
    assert_eq!(answered, [CommandTag::GetSinkInfoList; VOLUME_CHANGES]);
}

#[test]
fn a_new_recorder_is_told_after_reading_only_the_record_streams() {
    let answered = on_paused_clock(async {
        let mut server = AudioServer::open().await;
        let recorder = stream_on(MICROPHONE_INDEX, None);
        let added = event(
            SubscriptionEventFacility::SourceOutput,
            SubscriptionEventType::New,
            Some(recorder.index),
        );
        server.recorders.push(recorder);
        server.announce(&added).await;
        assert_eq!(server.fact().await, AudioFact::Recording(true));
        assert_eq!(
            server.fact().await,
            AudioFact::Recorders(Recorders {
                dictation: 0,
                other: 1,
            })
        );
        server.finish().await
    });
    assert_eq!(answered, [CommandTag::GetSourceOutputInfoList]);
}

#[test]
fn a_malformed_event_reads_everything_and_the_next_server_event_reads_the_sinks() {
    on_paused_clock(async {
        let mut server = AudioServer::open().await;
        server.announce(&event_without_index()).await;
        assert_eq!(std::mem::take(&mut server.answered), ALL_READS);
        let changed = event(
            SubscriptionEventFacility::Server,
            SubscriptionEventType::Changed,
            None,
        );
        server.announce(&changed).await;
        assert_eq!(
            server.finish().await,
            [CommandTag::GetServerInfo, CommandTag::GetSinkInfoList]
        );
    });
}

#[test]
fn queued_sink_and_source_events_share_one_refresh() {
    on_paused_clock(async {
        let mut server = AudioServer::open().await;
        let sink = event(
            SubscriptionEventFacility::Sink,
            SubscriptionEventType::Changed,
            Some(SINK_INDEX),
        );
        let source = event(
            SubscriptionEventFacility::Source,
            SubscriptionEventType::Changed,
            Some(MICROPHONE_INDEX),
        );
        let queued = [sink.as_slice(), source.as_slice(), sink.as_slice()].concat();
        server.announce(&queued).await;
        assert_eq!(
            server.finish().await,
            [
                CommandTag::GetSinkInfoList,
                CommandTag::GetSourceInfoList,
                CommandTag::GetSourceOutputInfoList,
            ]
        );
    });
}

#[test]
fn events_read_during_a_call_refresh_only_the_changed_lists() {
    on_paused_clock(async {
        let mut server = AudioServer::open().await;
        let sink = event(
            SubscriptionEventFacility::Sink,
            SubscriptionEventType::Changed,
            Some(SINK_INDEX),
        );
        let source = event(
            SubscriptionEventFacility::Source,
            SubscriptionEventType::Changed,
            Some(MICROPHONE_INDEX),
        );

        server.stream.write_all(&sink).await.unwrap();
        let (seq, command) = read_request(&mut server.stream, &mut server.pending).await;
        assert_eq!(command.tag(), CommandTag::GetSinkInfoList);
        server.stream.write_all(&sink).await.unwrap();
        server.stream.write_all(&source).await.unwrap();
        server.answer(seq, &command).await;
        server.answer_until_quiet().await;

        assert_eq!(
            server.finish().await,
            [
                CommandTag::GetSinkInfoList,
                CommandTag::GetSinkInfoList,
                CommandTag::GetSourceInfoList,
                CommandTag::GetSourceOutputInfoList,
            ]
        );
    });
}

fn recorder_event(kind: SubscriptionEventType) -> Vec<u8> {
    event(SubscriptionEventFacility::SourceOutput, kind, Some(0))
}

fn source_event(kind: SubscriptionEventType, index: u32) -> Vec<u8> {
    event(SubscriptionEventFacility::Source, kind, Some(index))
}

/// A server whose one call recorder on the microphone has been told.
async fn with_a_recorder() -> AudioServer {
    let mut server = AudioServer::open().await;
    server.recorders.push(stream_on(MICROPHONE_INDEX, None));
    let added = recorder_event(SubscriptionEventType::New);
    server.announce(&added).await;
    assert_eq!(
        server.told(),
        [AudioFact::Recording(true), AudioFact::Recorders(CALL)]
    );
    server.answered.clear();
    server
}

/// What is told and read when the list reads empty once and holds `listed` at every read after it.
fn after_an_older_empty_list(listed: Vec<SourceOutputInfo>) -> (Vec<AudioFact>, Vec<CommandTag>) {
    on_paused_clock(async {
        let mut server = with_a_recorder().await;
        server.empty().await;
        server.recorders = listed;
        let added = recorder_event(SubscriptionEventType::New);
        server.announce(&added).await;
        (server.told(), server.finish().await)
    })
}

#[test]
fn a_list_that_empties_is_read_again_and_told_once() {
    let (told, answered) = on_paused_clock(async {
        let mut server = with_a_recorder().await;
        server.recorders.clear();
        let removed = recorder_event(SubscriptionEventType::Removed);
        server.announce(&removed).await;
        let told = server.told();
        // The list told is empty now, so the next empty list is read once.
        server.announce(&removed).await;
        assert_eq!(server.told(), []);
        (told, server.finish().await)
    });
    assert_eq!(told, ENDED);
    assert_eq!(answered, [LIST; 3]);
}

#[test]
fn an_empty_list_older_than_the_recorder_listed_now_is_not_told() {
    let listed = vec![stream_on(MICROPHONE_INDEX, None)];
    let (told, answered) = after_an_older_empty_list(listed);
    assert_eq!(told, []);
    assert_eq!(answered, [LIST; 3]);
}

#[test]
fn recorders_listed_while_the_emptied_list_is_read_again_are_told_with_no_empty_list() {
    let [dictation, _] = DICTATION_RECORDERS;
    let listed = vec![
        stream_on(MICROPHONE_INDEX, None),
        stream_on(MICROPHONE_INDEX, Some(dictation)),
    ];
    let (told, answered) = after_an_older_empty_list(listed);
    let joined = Recorders {
        dictation: 1,
        other: 1,
    };
    assert_eq!(told, [AudioFact::Recorders(joined)]);
    assert_eq!(answered, [LIST; 3]);
}

#[test]
fn an_emptied_list_is_told_only_once_its_second_read_is_answered() {
    let (before, after, answered) = on_paused_clock(async {
        let mut server = with_a_recorder().await;
        server.empty().await;
        let (seq, command) = server.list_asked().await;
        sleep(LATE).await;
        let before = server.told();
        server.answer(seq, &command).await;
        server.answer_until_quiet().await;
        (before, server.told(), server.finish().await)
    });
    assert_eq!(before, []);
    assert_eq!(after, ENDED);
    assert_eq!(answered, [LIST; 2]);
}

#[test]
fn an_emptied_list_answered_again_after_a_recorder_event_is_not_told() {
    let (told, answered) = on_paused_clock(async {
        let mut server = with_a_recorder().await;
        server.empty().await;
        let (seq, command) = server.list_asked().await;
        let event = recorder_event(SubscriptionEventType::New);
        server.stream.write_all(&event).await.unwrap();
        server.answer(seq, &command).await;
        server.recorders = vec![stream_on(MICROPHONE_INDEX, None)];
        server.answer_until_quiet().await;
        (server.told(), server.finish().await)
    });
    assert_eq!(told, []);
    assert_eq!(answered, [LIST; 3]);
}

#[test]
fn a_list_still_empty_after_a_recorder_event_is_told_once_it_is_read_again() {
    let (before, told, answered) = on_paused_clock(async {
        let mut server = with_a_recorder().await;
        server.empty().await;
        let (seq, command) = server.list_asked().await;
        let event = recorder_event(SubscriptionEventType::Changed);
        server.stream.write_all(&event).await.unwrap();
        server.answer(seq, &command).await;
        let (seq, command) = server.list_asked().await;
        server.answer(seq, &command).await;
        // The fourth read is held, so nothing told before its answer comes from the third.
        let (seq, command) = server.list_asked().await;
        sleep(QUIET).await;
        let before = server.told();
        server.answer(seq, &command).await;
        server.answer_until_quiet().await;
        (before, server.told(), server.finish().await)
    });
    assert_eq!(before, []);
    assert_eq!(told, ENDED);
    assert_eq!(answered, [LIST; 4]);
}

#[test]
fn a_connection_lost_while_the_emptied_list_is_read_again_tells_no_list() {
    let (lost, back, reads, relisted) = on_paused_clock(async {
        let mut server = with_a_recorder().await;
        server.empty().await;
        drop(server.list_asked().await);
        server.stream.shutdown().await.unwrap();
        let (stream, _) = server.listener.accept().await.unwrap();
        let lost = server.told();
        server.stream = stream;
        server.pending.clear();
        server.answered.clear();
        server.answer_until_quiet().await;
        let back = server.told();
        let reads = std::mem::take(&mut server.answered);
        // The adapter forgot the recorders with the server, so one listed again is told as new.
        server.recorders.push(stream_on(MICROPHONE_INDEX, None));
        let added = recorder_event(SubscriptionEventType::New);
        server.announce(&added).await;
        let relisted = server.told();
        drop(server.finish().await);
        (lost, back, reads, relisted)
    });
    assert_eq!(lost, [AudioFact::Down]);
    assert_eq!(back.first(), Some(&AudioFact::Up));
    let told_a_list = back
        .iter()
        .any(|fact| matches!(fact, AudioFact::Recorders(_) | AudioFact::Recording(_)));
    assert!(!told_a_list, "{back:?}");
    // The list read empty on the new connection is not read again, as none was held.
    let lists = reads.iter().filter(|tag| **tag == LIST).count();
    assert_eq!(lists, 1, "{reads:?}");
    assert_eq!(
        relisted,
        [AudioFact::Recording(true), AudioFact::Recorders(CALL)]
    );
}

#[test]
fn a_recorder_that_pauses_is_read_once_and_its_leaving_is_read_again() {
    let (paused, left, answered) = on_paused_clock(async {
        let mut server = with_a_recorder().await;
        server.recorders[0].corked = true;
        let changed = recorder_event(SubscriptionEventType::Changed);
        server.announce(&changed).await;
        let paused = (server.told(), std::mem::take(&mut server.answered));
        server.recorders.clear();
        let removed = recorder_event(SubscriptionEventType::Removed);
        server.announce(&removed).await;
        (paused, server.told(), server.finish().await)
    });
    assert_eq!(paused, (vec![AudioFact::Recording(false)], vec![LIST]));
    assert_eq!(left, [AudioFact::Recorders(Recorders::default())]);
    assert_eq!(answered, [LIST; 2]);
}

#[test]
fn a_restore_asked_while_the_emptied_list_is_read_again_is_done_at_the_next_refresh() {
    let id = first_restore();
    let (told, answered) = on_paused_clock(async {
        let mut server = with_a_recorder().await;
        server.empty().await;
        let (seq, command) = server.list_asked().await;
        let restore = AudioRequest::Restore(id);
        server.requests.send(restore).await.unwrap();
        server.answer(seq, &command).await;
        // The resume comes after the restore's hold, so each request is waited for.
        while !server.answered.ends_with(&[CommandTag::SuspendSink; 2]) {
            let (seq, command) = read_request(&mut server.stream, &mut server.pending).await;
            server.answer(seq, &command).await;
        }
        server.answer_until_quiet().await;
        (server.told(), server.finish().await)
    });
    let [first, second] = ENDED;
    assert_eq!(told, [first, second, AudioFact::Restored(id)]);
    assert_eq!(
        answered,
        [
            LIST,
            LIST,
            CommandTag::GetServerInfo,
            CommandTag::GetSinkInfoList,
            CommandTag::GetCardInfoList,
            CommandTag::GetClientInfoList,
            CommandTag::SuspendSink,
            CommandTag::SuspendSink,
            CommandTag::GetSourceInfoList,
            LIST,
        ]
    );
}

/// What is told and read when the source is opened again before the list read `asked` is answered.
async fn reopened_before_the_answer(
    mut server: AudioServer,
    (seq, command): (u32, Command),
) -> (Vec<AudioFact>, Vec<CommandTag>) {
    server.reopen_the_source().await;
    server.answer(seq, &command).await;
    server.answer_until_quiet().await;
    (server.told(), server.finish().await)
}

#[test]
fn a_recorder_listed_on_a_reopened_source_is_not_told_as_gone() {
    let (told, answered) = on_paused_clock(async {
        let mut server = with_a_recorder().await;
        let changed = recorder_event(SubscriptionEventType::Changed);
        server.stream.write_all(&changed).await.unwrap();
        let asked = server.list_asked().await;
        reopened_before_the_answer(server, asked).await
    });
    assert_eq!(told, []);
    assert_eq!(answered, [LIST, LIST, SOURCES, LIST]);
}

#[test]
fn an_emptied_list_read_again_on_a_reopened_source_is_not_told() {
    let (told, answered) = on_paused_clock(async {
        let mut server = with_a_recorder().await;
        server.empty().await;
        let asked = server.list_asked().await;
        reopened_before_the_answer(server, asked).await
    });
    assert_eq!(told, []);
    assert_eq!(answered, [LIST, LIST, SOURCES, LIST]);
}

#[test]
fn a_source_reopened_during_a_restore_is_read_again_before_its_absence_is_told() {
    let id = first_restore();
    let (told, answered) = on_paused_clock(async {
        let mut server = with_a_recorder().await;
        server.sources.clear();
        let removed = source_event(SubscriptionEventType::Removed, MICROPHONE_INDEX);
        server.stream.write_all(&removed).await.unwrap();
        let (seq, command) = server.asked().await;
        let restore = AudioRequest::Restore(id);
        server.requests.send(restore).await.unwrap();
        server.answer(seq, &command).await;
        // The source list read has no source, and the restore that follows it holds the sink.
        let (seq, command) = server.asked().await;
        server.reopen_the_source().await;
        server.answer(seq, &command).await;
        while !server.answered.ends_with(&[CommandTag::SuspendSink; 2]) {
            let (seq, command) = server.asked().await;
            server.answer(seq, &command).await;
        }
        server.answer_until_quiet().await;
        (server.told(), server.finish().await)
    });
    assert_eq!(told, [AudioFact::Restored(id)]);
    assert_eq!(
        answered,
        [
            SOURCES,
            CommandTag::SuspendSink,
            CommandTag::SuspendSink,
            SOURCES,
            LIST,
        ]
    );
}

/// What is told before and after the source list read that follows an emptied list read again; `gone` changes the server during that read and returns what it announces.
fn after_the_source_went(
    gone: impl FnOnce(&mut AudioServer) -> Vec<u8>,
) -> (Vec<AudioFact>, Vec<AudioFact>, Vec<CommandTag>) {
    on_paused_clock(async {
        let mut server = with_a_recorder().await;
        server.empty().await;
        let (seq, command) = server.list_asked().await;
        let announced = gone(&mut server);
        server.stream.write_all(&announced).await.unwrap();
        server.answer(seq, &command).await;
        let (seq, command) = server.asked().await;
        let before = server.told();
        server.answer(seq, &command).await;
        server.answer_until_quiet().await;
        (before, server.told(), server.finish().await)
    })
}

#[test]
fn a_source_removed_with_its_last_recorder_ends_the_list_once_the_sources_are_read_again() {
    let (before, after, answered) = after_the_source_went(|server| {
        server.sources.clear();
        source_event(SubscriptionEventType::Removed, MICROPHONE_INDEX)
    });
    assert_eq!(before, []);
    assert_eq!(after, ENDED);
    assert_eq!(answered, [LIST, LIST, SOURCES]);
}

#[test]
fn a_source_closed_with_its_last_recorder_ends_the_list_once_the_sources_are_read_again() {
    let (before, after, answered) = after_the_source_went(|server| {
        // The daemon closed the source and the server has not announced it yet.
        let close = |state: &mut State| state.microphone.show(MicCode::Ready, 0, false);
        server.named.send_modify(close);
        Vec::new()
    });
    assert_eq!(before, []);
    assert_eq!(after, ENDED);
    assert_eq!(answered, [LIST, LIST, SOURCES, LIST, LIST]);
}
