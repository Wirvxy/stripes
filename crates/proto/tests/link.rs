//! Whole-protocol behaviour over a bad network.
mod common;
use common::*;
use proto::client::Client;
use proto::server::now_us;
use proto::wire::*;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::Arc;
use std::time::{Duration, Instant};

const BAD: Rules = Rules { drop: 0.05, duplicate: 0.05, delay_us: (500, 4000), blackhole: false };

/// Streams numbered pictures until told to stop; returns how many were sent in this session.
fn stream(h: &Host, stop: Arc<AtomicBool>, gap: Duration) -> std::thread::JoinHandle<u32> {
    let server = h.server.clone();
    std::thread::spawn(move || {
        let s = server.wait_session();
        let mut n = 0;
        while !stop.load(Relaxed) && s.alive() {
            let key = s.take_key_request();
            n += 1;
            let len = if key { 60_000 } else { 500 + (n as usize * 7919) % 25_000 };
            server.send_frame(&s, picture(n, len), key, false, now_us(), 0);
            std::thread::sleep(gap);
        }
        n
    })
}

#[test]
fn video_arrives_intact_and_in_order_over_a_bad_link() {
    let h = host();
    let relay = Relay::new(h.addr, BAD);
    let mut c = Client::connect(&[relay.addr], &h.psk, Duration::from_secs(5)).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let t = stream(&h, stop.clone(), Duration::from_millis(8));
    let (mut out, mut got, start) = (Vec::new(), Vec::new(), Instant::now());
    while start.elapsed() < Duration::from_secs(5) {
        c.poll(&mut out);
        for f in out.drain(..) {
            assert_eq!(f.data, picture(f.frame, f.data.len()), "frame {} damaged", f.frame);
            got.push((f.frame, f.flags & FLAG_KEY != 0));
        }
    }
    stop.store(true, Relaxed);
    let sent = t.join().unwrap();
    for w in got.windows(2) {
        assert!(w[1].0 == w[0].0 + 1 || (w[1].0 > w[0].0 && w[1].1), "{:?} then {:?}", w[0], w[1]);
    }
    assert!(got.len() as u32 * 10 >= sent * 9, "only {} of {sent} frames shown", got.len());
}

#[test]
fn input_is_applied_exactly_once_in_order() {
    let h = host();
    let rules = Rules { drop: 0.25, duplicate: 0.25, delay_us: (0, 8000), blackhole: false };
    let relay = Relay::new(h.addr, rules);
    let mut c = Client::connect(&[relay.addr], &h.psk, Duration::from_secs(5)).unwrap();
    let mut out = Vec::new();
    for i in 0..400u16 {
        c.move_to(i, i);
        c.event(if i % 2 == 0 { EV_KEY_DOWN } else { EV_KEY_UP }, i, 0);
        c.poll(&mut out);
    }
    let end = Instant::now() + Duration::from_secs(8);
    while c.state.input_ack < 400 && Instant::now() < end {
        c.poll(&mut out);
    }
    assert_eq!(h.log.events(), (1..=400).collect::<Vec<_>>());
    let last = h.log.calls().into_iter().rev().find(|c| matches!(c, Call::Move(..)));
    assert_eq!(last, Some(Call::Move(399, 399)), "the cursor must end where the phone put it");
}

#[test]
fn long_text_ends_with_the_cursor_in_place() {
    // More events than fit in one packet: later packets carry events from before the last move.
    let h = host();
    let p = Raw::connect(&h);
    let ev = |id| Event { id, kind: EV_BUTTON_DOWN, code: 0, value: 0, x: 10, y: 10 };
    let send = |a: u32, b: u32| {
        let mut m = Vec::new();
        Input { cursor_seq: 5, x: 900, y: 900, events: (a..=b).map(ev).collect() }.write(&mut m);
        p.send(&m);
    };
    send(1, 70);
    send(71, 80);
    wait("80 events", Duration::from_secs(2), || h.log.events().len() == 80);
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(h.log.calls().last(), Some(&Call::Move(900, 900)));
}

#[test]
fn phone_can_change_network_without_reconnecting() {
    let h = host();
    let relay = Relay::new(h.addr, Rules::default());
    let mut c = Client::connect(&[relay.addr], &h.psk, Duration::from_secs(5)).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let t = stream(&h, stop.clone(), Duration::from_millis(8));
    let mut out = Vec::new();
    for round in 0..4 {
        let (start, before) = (Instant::now(), out.len());
        while start.elapsed() < Duration::from_millis(500) {
            c.poll(&mut out);
        }
        assert!(out.len() > before + 20, "round {round}: only {} frames", out.len() - before);
        relay.roam();
    }
    stop.store(true, Relaxed);
    t.join().unwrap();
    assert_eq!(h.log.sessions(), [Call::Up]);
}

#[test]
fn second_phone_takes_over_and_held_keys_are_released_first() {
    let h = host();
    let a = Raw::connect(&h);
    let mut m = Vec::new();
    Input { events: vec![Event { id: 1, kind: EV_KEY_DOWN, code: 65, value: 0, x: 0, y: 0 }], ..Default::default() }.write(&mut m);
    a.send(&m);
    wait("key down", Duration::from_secs(1), || h.log.events().len() == 1);
    let old = h.server.session().unwrap();
    let mut b = Raw::connect(&h);
    assert!(!old.alive());
    assert_eq!(h.log.sessions(), [Call::Up, Call::Down, Call::Up]);
    // The first phone's keys are dead now.
    m[9] = 2; // event id
    a.send(&m);
    b.feedback(Feedback::default());
    assert!(b.recv(500).is_some());
    assert_eq!(h.log.events(), [1]);
}

#[test]
fn vanished_phone_times_out_and_can_return() {
    let h = host();
    let relay = Relay::new(h.addr, Rules::default());
    let mut c = Client::connect(&[relay.addr], &h.psk, Duration::from_secs(5)).unwrap();
    let mut out = Vec::new();
    let start = Instant::now();
    while start.elapsed() < Duration::from_millis(200) {
        c.poll(&mut out);
    }
    relay.rules.lock().unwrap().blackhole = true;
    let gone = Instant::now();
    wait("timeout", Duration::from_secs(5), || h.log.sessions() == [Call::Up, Call::Down]);
    assert!(gone.elapsed() > Duration::from_secs(2), "gave up too early: {:?}", gone.elapsed());
    assert!(h.server.session().is_none());
    relay.rules.lock().unwrap().blackhole = false;
    let _c = Client::connect(&[relay.addr], &h.psk, Duration::from_secs(5)).unwrap();
    wait("reconnect", Duration::from_secs(2), || h.log.sessions() == [Call::Up, Call::Down, Call::Up]);
}

#[test]
fn bye_ends_the_session_once() {
    let h = host();
    let c = Client::connect(&[h.addr], &h.psk, Duration::from_secs(5)).unwrap();
    wait("up", Duration::from_secs(1), || h.log.sessions() == [Call::Up]);
    c.bye();
    wait("down", Duration::from_secs(1), || h.log.sessions().len() == 2);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(h.log.sessions(), [Call::Up, Call::Down]);
}

#[test]
fn cursor_shape_survives_loss() {
    let h = host();
    let bgra = picture(1, 64 * 64 * 4);
    h.server.set_cursor_shape(CursorShape { id: 0, width: 64, height: 64, hot_x: 1, hot_y: 2, bgra: bgra.clone() });
    for _ in 0..8 {
        let relay = Relay::new(h.addr, Rules { drop: 0.3, ..Default::default() });
        let mut c = Client::connect(&[relay.addr], &h.psk, Duration::from_secs(5)).unwrap();
        let (mut out, end) = (Vec::new(), Instant::now() + Duration::from_millis(700));
        while Instant::now() < end {
            c.poll(&mut out);
            if c.has_shape() {
                assert!(c.shape.bgra == bgra, "reported complete with a hole in it");
            }
        }
        assert!(c.has_shape());
    }
}

#[test]
fn stopping_ends_everything_at_once() {
    let h = host();
    let mut c = Client::connect(&[h.addr], &h.psk, Duration::from_secs(5)).unwrap();
    let mut out = Vec::new();
    wait("the session", Duration::from_secs(2), || {
        c.poll(&mut out);
        h.server.session().is_some()
    });
    let s = h.server.session().unwrap();
    let server = h.server.clone();
    let start = Instant::now();
    h.server.stop();
    assert!(!s.alive() && server.next_session().is_none());
    wait("the goodbye", Duration::from_secs(1), || h.log.0.lock().unwrap().iter().any(|c| matches!(c, Call::Down)));
    assert!(start.elapsed() < Duration::from_millis(600) && h.server.session().is_none());
}

#[test]
fn a_waiting_thread_is_released_by_stop() {
    let h = host();
    let server = h.server.clone();
    let t = std::thread::spawn(move || server.next_session().is_none());
    std::thread::sleep(Duration::from_millis(50));
    h.server.stop();
    wait("the thread", Duration::from_secs(1), || t.is_finished());
    assert!(t.join().unwrap());
}

#[test]
fn a_closed_host_lets_nobody_in_until_it_opens() {
    let h = host();
    let mut c = Client::connect(&[h.addr], &h.psk, Duration::from_secs(5)).unwrap();
    let mut out = Vec::new();
    wait("the session", Duration::from_secs(2), || {
        c.poll(&mut out);
        h.server.session().is_some()
    });
    h.server.set_open(false);
    wait("the end", Duration::from_secs(1), || {
        c.poll(&mut out);
        h.server.session().is_none()
    });
    assert!(Client::connect(&[h.addr], &h.psk, Duration::from_millis(700)).is_err());
    h.server.set_open(true);
    assert!(Client::connect(&[h.addr], &h.psk, Duration::from_secs(5)).is_ok());
}
