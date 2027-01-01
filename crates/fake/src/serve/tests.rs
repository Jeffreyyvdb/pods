use std::sync::atomic::{AtomicBool, Ordering};

use pods_samples::doap::{CODECS, Handles, REASON_HOST, host};

use super::*;

const CONTROL: Side = Side::Control(Fault::None);

#[test]
fn a_thread_that_panicked_fails_the_finish() {
    let pods = Pods::new(Profile::default());
    let (host, end) = crate::pair();
    pods.serve(end);
    pods.shared.lock().start(7, || panic!("on purpose"));
    let failure = pods.finish().unwrap_err();
    assert_eq!(failure, "fake-pods thread 7 panicked: on purpose");
    drop(host);
}

#[test]
fn a_host_that_sends_past_the_heard_limit_fails_the_finish() {
    const JUNK: [u8; 1] = [0xee];
    const DEADLINE: Duration = Duration::from_secs(5);
    let pods = Pods::new(Profile::default());
    let (host, end) = crate::pair();
    pods.serve(end);
    for _ in 0..HEARD_LIMIT {
        host.send(&JUNK).unwrap();
    }
    assert_eq!(
        pods.wait_heard(&JUNK, HEARD_LIMIT, DEADLINE).unwrap().len(),
        HEARD_LIMIT
    );
    assert_eq!(pods.shared.lock().failures, Vec::<String>::new());
    host.send(&JUNK).unwrap();
    pods.wait_closed(1, DEADLINE).unwrap();
    assert_eq!(pods.heard().len(), HEARD_LIMIT);
    assert_eq!(pods.finish().unwrap_err(), Overflow::Heard.message());
    drop(host);
}

#[test]
fn a_host_that_sends_past_the_heard_limit_on_an_attribute_channel_fails_the_finish() {
    const DEADLINE: Duration = Duration::from_secs(5);
    let table = Handles::OBSERVED;
    let stop = host::stop(&table, REASON_HOST);
    let pods = Pods::new(Profile::default());
    let (host, end) = crate::pair();
    host.set_recv_timeout(DEADLINE).unwrap();
    pods.serve_att(end);
    // One packet short of the limit in stops, then a read whose answer shows the pods heard them all.
    for _ in 1..HEARD_LIMIT {
        host.send(&stop).unwrap();
    }
    host.send(&host::read(table.supported_codecs)).unwrap();
    let mut answer = [0; CODECS.len()];
    assert_eq!(host.recv(&mut answer), Ok(Received::Sdu(CODECS.len())));
    assert_eq!(answer, CODECS);
    assert_eq!(pods.shared.lock().failures, Vec::<String>::new());
    host.send(&stop).unwrap();
    let hung_up = |state: &State| state.lines.is_empty().then_some(());
    pods.shared.wait_until(DEADLINE, hung_up).unwrap();
    assert_eq!(pods.doap().stops().len(), HEARD_LIMIT - 1);
    assert_eq!(pods.finish().unwrap_err(), Overflow::AttHeard.message());
    drop(host);
}

/// Pods with one channel no thread drains, its outbox at `OUTBOX_LIMIT` and nothing failed yet.
fn pods_with_a_full_outbox() -> Pods {
    let pods = Pods::new(Profile::default());
    let unread = Line {
        id: 0,
        side: CONTROL,
        channel: Weak::new(),
        outbox: VecDeque::new(),
        hang_up: false,
        deaf: false,
    };
    pods.shared.lock().lines.push(unread);
    for _ in 0..OUTBOX_LIMIT {
        pods.send(&[0xee]);
    }
    assert_eq!(pods.shared.lock().failures, Vec::<String>::new());
    pods
}

fn assert_hung_up_on_the_outbox_limit(pods: Pods) {
    let state = pods.shared.lock();
    assert_eq!(state.lines[0].outbox.len(), OUTBOX_LIMIT);
    assert!(state.lines[0].hang_up);
    drop(state);
    assert_eq!(pods.finish().unwrap_err(), Overflow::Outbox.message());
}

#[test]
fn wait_sent_returns_once_the_host_can_read_the_change() {
    const DEADLINE: Duration = Duration::from_secs(5);
    let pods = Pods::new(Profile::default());
    let (host, end) = crate::pair();
    pods.serve(end);
    pods.wait_sent(DEADLINE).unwrap();
    let mut buffer = vec![0; RECV_BUFFER_LEN];
    while matches!(host.try_recv(&mut buffer), Ok(Received::Sdu(_))) {}
    pods.set_ear(Placed::InEar, Placed::OutOfEar);
    pods.wait_sent(DEADLINE).unwrap();
    assert!(matches!(host.try_recv(&mut buffer), Ok(Received::Sdu(_))));
    pods.finish().unwrap();
    drop(host);
}

#[test]
fn wait_sent_fails_at_the_deadline_while_a_packet_is_queued() {
    let pods = pods_with_a_full_outbox();
    let waited = pods.wait_sent(Duration::from_millis(50)).unwrap_err();
    assert!(waited.waited >= Duration::from_millis(50), "{waited:?}");
}

#[test]
fn a_waiter_sees_an_outbox_drained_without_a_notify_within_a_poll() {
    const DEADLINE: Duration = Duration::from_secs(10);
    const WAKE_SLACK: Duration = Duration::from_secs(1);
    let pods = pods_with_a_full_outbox();
    let checked = AtomicBool::new(false);
    let started = Instant::now();
    thread::scope(|scope| {
        scope.spawn(|| {
            while !checked.load(Ordering::Acquire) {
                thread::yield_now();
            }
            // The waiter holds the lock until it sleeps, so this drain lands while it waits.
            pods.shared.lock().lines[0].outbox.clear();
        });
        let seen = pods.shared.wait_until(DEADLINE, |state| {
            checked.store(true, Ordering::Release);
            state.lines[0].outbox.is_empty().then_some(())
        });
        assert_eq!(seen, Ok(()));
    });
    // Not after one poll plus the slack a loaded runner takes to wake a thread.
    assert!(
        started.elapsed() < POLL + WAKE_SLACK,
        "{:?}",
        started.elapsed()
    );
}

#[test]
fn a_change_past_the_outbox_limit_fails_the_finish() {
    let pods = pods_with_a_full_outbox();
    pods.set_setting(pods_samples::NOISE, 2);
    assert_hung_up_on_the_outbox_limit(pods);
}

#[test]
fn a_reply_past_the_outbox_limit_fails_the_finish() {
    let pods = pods_with_a_full_outbox();
    pods.shared
        .on_host(0, CONTROL, &pods_samples::host::handshake());
    assert_hung_up_on_the_outbox_limit(pods);
}

#[test]
fn a_send_to_a_host_that_closed_ends_the_channel_quietly() {
    for unread in [false, true] {
        let pods = pods_with_a_full_outbox();
        let (host, end) = crate::pair();
        if unread {
            end.send(&[0x01]).unwrap();
        }
        drop(host);
        assert_eq!(
            pods.shared.serve_line(0, CONTROL, &end),
            Ok(()),
            "unread: {unread}"
        );
    }
}

#[test]
fn an_open_channel_is_not_counted_closed() {
    /// Five polls: a thread that ends by itself has ended by then.
    const OPEN_FOR: Duration = Duration::from_millis(100);
    let pods = Pods::new(Profile::default());
    let (host, end) = crate::pair();
    pods.serve(end);
    let waited = pods.wait_closed(1, OPEN_FOR);
    assert!(
        matches!(waited, Err(Deadline { waited }) if waited >= OPEN_FOR),
        "{waited:?}"
    );
    drop(host);
    pods.finish().unwrap();
}

#[test]
fn a_closed_host_is_not_counted_while_its_line_awaits_reaping() {
    let pods = Pods::new(Profile::default());
    let (first, first_end) = crate::pair();
    let first_end = Arc::new(first_end);
    // Keep the first line without a worker so it cannot be reaped before the replacement opens.
    let mut state = pods.shared.lock();
    state.lines.push(Line {
        id: 0,
        side: CONTROL,
        channel: Arc::downgrade(&first_end),
        outbox: VecDeque::new(),
        hang_up: false,
        deaf: false,
    });
    state.next_line = 1;
    drop(state);
    first.send(&[0xee]).unwrap();
    first_end.send(&[0xee]).unwrap();
    drop(first);

    let (second, second_end) = crate::pair();
    pods.serve(second_end);
    assert_eq!(pods.most_open_at_once(), 1);
    pods.finish().unwrap();
    drop((first_end, second));
}

#[test]
fn two_live_hosts_count_as_two_open_channels() {
    let pods = Pods::new(Profile::default());
    let (first, first_end) = crate::pair();
    pods.serve(first_end);
    let (second, second_end) = crate::pair();
    pods.serve(second_end);
    assert_eq!(pods.most_open_at_once(), 2);
    pods.finish().unwrap();
    drop((first, second));
}

#[test]
fn an_attribute_channel_is_no_control_channel_to_what_a_test_counts() {
    const DEADLINE: Duration = Duration::from_secs(5);
    let pods = Pods::new(Profile::default());
    let (host, end) = crate::pair();
    host.set_recv_timeout(DEADLINE).unwrap();
    pods.serve_att(end);
    // A change is reported on control channels only, so the first packet here is the answer to the read.
    pods.set_setting(pods_samples::NOISE, 2);
    let codecs = Handles::OBSERVED.supported_codecs;
    host.send(&host::read(codecs)).unwrap();
    let mut buffer = vec![0; RECV_BUFFER_LEN];
    let answer = CODECS;
    assert_eq!(host.recv(&mut buffer), Ok(Received::Sdu(answer.len())));
    assert_eq!(buffer[..answer.len()], answer);
    assert_eq!(pods.heard().len(), 0);
    assert_eq!(pods.most_open_at_once(), 0);
    drop(host);
    let ended = |state: &State| state.lines.is_empty().then_some(());
    pods.shared.wait_until(DEADLINE, ended).unwrap();
    assert_eq!(pods.shared.lock().closed.len(), 0);
    pods.finish().unwrap();
}

/// Two packets a host sends on `side`; the pods answer the first, so a reply is due once the host has closed.
fn two_packets(side: Side) -> [Vec<u8>; 2] {
    let table = Handles::OBSERVED;
    match side {
        Side::Control(_) => [
            pods_samples::setting(pods_samples::DOAP_MODE, 2),
            pods_samples::setting(pods_samples::CONVERSATION_AWARENESS, 1),
        ],
        Side::Att => [
            host::read(table.supported_codecs).to_vec(),
            host::stop(&table, REASON_HOST).to_vec(),
        ],
    }
}

/// Serves `end` as line 0 with `outbox` queued on the test's thread, so the host has acted in full before the pods read.
fn run_on_this_thread(pods: &Pods, side: Side, end: Channel, outbox: VecDeque<Vec<u8>>) {
    let end = Arc::new(end);
    let mut state = pods.shared.lock();
    if side == Side::Att {
        state.doap.opened(0);
    }
    state.lines.push(Line {
        id: 0,
        side,
        channel: Arc::downgrade(&end),
        outbox,
        hang_up: false,
        deaf: false,
    });
    drop(state);
    pods.shared.run(0, side, end);
}

/// Asserts the pods heard both packets on `side`: on control their bytes in order, each stamped by the close; on ATT their count and the STOP.
fn assert_heard_before_the_close(pods: Pods, side: Side) {
    let state = pods.shared.lock();
    match side {
        Side::Control(_) => {
            let sdus: Vec<Vec<u8>> = state.heard.iter().map(|heard| heard.sdu.clone()).collect();
            assert_eq!(sdus, two_packets(side), "closed: {:?}", state.closed);
            assert_eq!(state.closed.len(), 1);
            assert!(state.heard.iter().all(|heard| heard.at <= state.closed[0]));
        }
        Side::Att => assert_eq!(state.att_heard, 2),
    }
    drop(state);
    if side == Side::Att {
        assert_eq!(pods.doap().stops(), [REASON_HOST]);
    }
    pods.finish().unwrap();
}

/// The host read everything, so its close resets nothing and only the answer to the first packet fails.
fn a_reply_to_a_host_that_closed_does_not_lose_what_it_sent_after(side: Side) {
    let pods = Pods::new(Profile::default());
    let (host, end) = crate::pair();
    for packet in two_packets(side) {
        host.send(&packet).unwrap();
    }
    drop(host);
    run_on_this_thread(&pods, side, end, VecDeque::new());
    assert_heard_before_the_close(pods, side);
}

/// The reply left unread makes the close a reset, which the next receive reports before the packets.
fn a_host_that_closed_on_an_unread_reply_is_heard_in_full(side: Side) {
    let pods = Pods::new(Profile::default());
    let (host, end) = crate::pair();
    end.send(&[0xee]).unwrap();
    for packet in two_packets(side) {
        host.send(&packet).unwrap();
    }
    drop(host);
    run_on_this_thread(&pods, side, end, VecDeque::new());
    assert_heard_before_the_close(pods, side);
}

#[test]
fn a_failed_reply_on_a_control_channel_loses_nothing_the_host_sent() {
    a_reply_to_a_host_that_closed_does_not_lose_what_it_sent_after(CONTROL);
}

#[test]
fn a_failed_reply_on_an_attribute_channel_loses_nothing_the_host_sent() {
    a_reply_to_a_host_that_closed_does_not_lose_what_it_sent_after(Side::Att);
}

#[test]
fn a_reset_on_a_control_channel_loses_nothing_the_host_sent() {
    a_host_that_closed_on_an_unread_reply_is_heard_in_full(CONTROL);
}

#[test]
fn a_reset_on_an_attribute_channel_loses_nothing_the_host_sent() {
    a_host_that_closed_on_an_unread_reply_is_heard_in_full(Side::Att);
}

#[test]
fn a_drain_stops_once_a_reply_passes_the_outbox_limit() {
    /// Packets after the first, whose answer passes the limit and hangs the line up.
    const SENT: usize = 4;
    let pods = Pods::new(Profile::default());
    let (host, end) = crate::pair();
    for _ in 0..SENT {
        host.send(&pods_samples::host::handshake()).unwrap();
    }
    drop(host);
    let full = vec![vec![0xee]; OUTBOX_LIMIT].into();
    run_on_this_thread(&pods, CONTROL, end, full);
    assert_eq!(pods.heard().len(), 1);
    assert_eq!(pods.finish().unwrap_err(), Overflow::Outbox.message());
}

/// Packets a host sent before closing on an unread reply, so a drain has more than one to hear.
const QUEUED: usize = 4;

/// Drains line 0 on the test's thread, running `interrupt` after each packet heard; returns the packets heard and those left unread.
fn drain_interrupted_by(interrupt: fn(&Pods)) -> (usize, usize) {
    let frame = pods_samples::setting(pods_samples::CONVERSATION_AWARENESS, 1);
    let pods = Pods::new(Profile::default());
    let (host, end) = crate::pair();
    let end = Arc::new(end);
    // A reply the host never reads makes its close a reset, so the pods drain.
    end.send(&[0xee]).unwrap();
    for _ in 0..QUEUED {
        host.send(&frame).unwrap();
    }
    drop(host);
    pods.shared.lock().lines.push(Line {
        id: 0,
        side: CONTROL,
        channel: Arc::downgrade(&end),
        outbox: VecDeque::new(),
        hang_up: false,
        deaf: false,
    });
    let mut buffer = vec![0; RECV_BUFFER_LEN];
    pods.shared
        .drain_with(0, CONTROL, &end, &mut buffer, || interrupt(&pods));
    let heard = pods.heard().len();
    let mut unread: usize = 0;
    while matches!(end.try_recv(&mut buffer), Ok(Received::Sdu(_))) {
        unread = unread.saturating_add(1);
    }
    pods.shared.lock().lines.retain(|line| line.id != 0);
    pods.finish().unwrap();
    (heard, unread)
}

#[test]
fn a_pause_during_a_drain_stops_before_the_next_packet() {
    assert_eq!(drain_interrupted_by(Pods::stop_reading), (1, QUEUED - 1));
}

#[test]
fn a_hang_up_during_a_drain_stops_before_the_next_packet() {
    assert_eq!(drain_interrupted_by(Pods::hang_up), (1, QUEUED - 1));
}
