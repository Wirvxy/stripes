//! What somebody on the same network, or a broken phone, can and cannot do.
mod common;
use common::*;
use proto::client::Client;
use proto::crypto::{random, ClientHandshake};
use proto::server::now_us;
use proto::wire::*;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[test]
fn wrong_key_gets_silence() {
    let h = host();
    let (sock, hs) = (local(), ClientHandshake::new(&random::<32>()));
    sock.send_to(&hs.hello, h.addr).unwrap();
    assert!(recv(&sock, 300).is_none(), "the host must not reveal itself");
    assert!(Client::connect(&[h.addr], &random::<32>(), Duration::from_millis(400)).is_err());
    assert!(h.log.calls().is_empty());
}

#[test]
fn a_replaced_key_locks_out_everybody_who_knew_the_old_one() {
    let h = host();
    let mut p = Raw::connect(&h);
    let s = h.server.session().unwrap();
    // This phone has shaken hands, but not yet sent anything.
    let (waiting, hs) = (local(), ClientHandshake::new(&h.psk));
    waiting.send_to(&hs.hello, h.addr).unwrap();
    assert!(recv(&waiting, 1000).is_some());

    let key = random::<32>();
    h.server.set_key(key);
    wait("the old phone to be cut off", Duration::from_secs(1), || h.server.session().is_none());
    assert!(!s.alive());
    p.drain(50);
    p.feedback(Feedback::default());
    assert!(p.recv(300).is_none(), "the old session must be dead");
    assert!(Client::connect(&[h.addr], &h.psk, Duration::from_millis(400)).is_err(), "the old key must not work");
    assert_eq!(h.log.calls(), [Call::Up, Call::Down]);

    let c = Client::connect(&[h.addr], &key, Duration::from_secs(2));
    assert!(c.is_ok(), "the new key must work at once");
    wait("the new session", Duration::from_secs(1), || h.log.sessions() == [Call::Up, Call::Down, Call::Up]);
}

#[test]
fn garbage_and_mutated_packets_do_nothing() {
    let h = host();
    let mut p = Raw::connect(&h);
    let evil = local();
    let mut rng = Rng(0xbad_5eed);
    let mut m = Vec::new();
    Input { events: vec![Event { id: 1, kind: EV_KEY_DOWN, code: 65, value: 0, x: 0, y: 0 }], ..Default::default() }.write(&mut m);
    let hello = ClientHandshake::new(&h.psk).hello.to_vec();
    for i in 0..10_000u32 {
        let pkt = if i % 2 == 0 {
            let mut v: Vec<u8> = (0..rng.below(1400)).map(|_| rng.next() as u8).collect();
            if let Some(b) = v.first_mut() {
                *b = rng.below(5) as u8;
            }
            v
        } else {
            let mut v = if i % 4 == 1 { p.seal(&m) } else { hello.clone() };
            if rng.chance(0.2) {
                v.truncate(rng.below(v.len() as u64) as usize);
            } else {
                let at = rng.below(v.len() as u64) as usize;
                v[at] ^= 1 << rng.below(8);
            }
            v
        };
        let _ = evil.send_to(&pkt, h.addr);
        if i % 500 == 0 {
            p.feedback(Feedback::default());
            std::thread::sleep(Duration::from_millis(1));
        }
    }
    p.drain(100);
    p.feedback(Feedback::default());
    assert!(p.recv(1000).is_some(), "the real phone must still be served");
    assert!(recv(&evil, 50).is_none(), "the attacker must get no answer");
    assert_eq!(h.log.calls(), [Call::Up]);
}

#[test]
fn malformed_messages_from_a_paired_phone_do_not_crash() {
    let h = host();
    let mut p = Raw::connect(&h);
    let s = h.server.session().unwrap();
    for _ in 0..70 {
        h.server.send_frame(&s, picture(1, 3000), false, false, now_us(), 0);
    }
    let mut rng = Rng(0xfeed);
    let kinds = [MSG_VIDEO, MSG_CURSOR_SHAPE, MSG_STATE, MSG_FEEDBACK, MSG_INPUT, 0, 0xFF];
    for i in 0..10_000 {
        let mut v = vec![kinds[rng.below(7) as usize]];
        let fill = rng.below(3);
        v.extend((0..rng.below(1100)).map(|_| match fill {
            0 => 0xFF,
            1 => 0,
            _ => rng.next() as u8,
        }));
        p.send(&v);
        if i % 100 == 0 {
            p.drain(1);
        }
    }
    p.drain(100);
    let mut q = Raw::connect(&h);
    q.feedback(Feedback::default());
    assert!(q.recv(1000).is_some());
}

#[test]
fn replayed_hello_cannot_push_out_a_connecting_phone() {
    let h = host();
    // An earlier, finished session whose HELLO somebody recorded.
    let old = ClientHandshake::new(&h.psk);
    let recorded = old.hello;
    let sock = local();
    sock.send_to(&recorded, h.addr).unwrap();
    let w = recv(&sock, 1000).unwrap();
    let r = Raw::finish(sock, h.addr, old, &h.psk, &w);
    r.feedback(Feedback::default());
    r.send(&[MSG_BYE]);
    wait("first session over", Duration::from_secs(1), || h.log.sessions().len() == 2);

    let mut phone = Raw::handshake(&h);
    let evil = local();
    for _ in 0..20 {
        evil.send_to(&recorded, h.addr).unwrap();
    }
    std::thread::sleep(Duration::from_millis(50));
    phone.feedback(Feedback::default());
    assert!(phone.recv(1000).is_some(), "the real phone was locked out by a replay");
}

#[test]
fn withheld_first_packet_cannot_displace_a_newer_session() {
    let h = host();
    let a = Raw::handshake(&h);
    let mut m = Vec::new();
    Feedback::default().write(&mut m);
    let withheld = a.seal(&m);
    let mut b = Raw::connect(&h);
    a.sock.send_to(&withheld, h.addr).unwrap();
    std::thread::sleep(Duration::from_millis(50));
    b.feedback(Feedback::default());
    assert!(b.recv(500).is_some());
    assert_eq!(h.log.sessions(), [Call::Up]);
}

#[test]
fn same_hello_over_several_routes_gets_one_answer() {
    let h = host();
    let hs = ClientHandshake::new(&h.psk);
    let (a, b) = (local(), local());
    a.send_to(&hs.hello, h.addr).unwrap();
    let wa = recv(&a, 1000).unwrap();
    b.send_to(&hs.hello, h.addr).unwrap();
    assert_eq!(recv(&b, 1000).unwrap(), wa);
}

#[test]
fn late_packet_does_not_move_the_stream_back() {
    let h = host();
    let mut p = Raw::connect(&h);
    let mut m = Vec::new();
    Feedback::default().write(&mut m);
    let stale = p.seal(&m);
    p.feedback(Feedback::default());
    p.drain(100);
    let elsewhere = local();
    elsewhere.send_to(&stale, h.addr).unwrap();
    std::thread::sleep(Duration::from_millis(50));
    p.drain(20);
    h.server.set_cursor_pos(true, 1, 2);
    assert!(p.recv(500).is_some(), "the stream followed an old packet to another address");
}

#[test]
fn one_feedback_cannot_trigger_a_flood() {
    let h = host();
    let mut p = Raw::connect(&h);
    let s = h.server.session().unwrap();
    for id in 1..=20u32 {
        h.server.send_frame(&s, picture(id, 200 * SHARD), false, false, now_us(), 0);
        p.drain(5);
    }
    std::thread::sleep(Duration::from_millis(50));
    p.drain(50);
    let nacks: Vec<_> = (0..180).map(|i| (1 + i % 20, ALL_SHARDS)).collect();
    p.feedback(Feedback { nacks: nacks.clone(), ..Default::default() });
    let first = p.drain(100).len();
    assert!(first <= 1100, "{first} datagrams for one request");
    // Asking for the same shard again and again gets it once.
    std::thread::sleep(Duration::from_millis(500));
    p.feedback(Feedback { nacks: vec![(20, 3); 180], rtt_us: 20_000, ..Default::default() });
    let video = p.drain(100).iter().filter(|m| m[0] == MSG_VIDEO).count();
    assert_eq!(video, 1);
}

#[test]
fn frames_are_announced_only_after_they_were_sent() {
    // Otherwise the phone asks again for data that is still on its way.
    let h = host();
    let mut p = Raw::connect(&h);
    let s = h.server.session().unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let (server, st) = (h.server.clone(), stop.clone());
    let video = std::thread::spawn(move || {
        let mut n = 0;
        while !st.load(Relaxed) {
            n += 1;
            server.send_frame(&s, picture(n, 150 * SHARD), false, false, now_us(), 0);
            std::thread::sleep(Duration::from_millis(4));
        }
    });
    let (end, mut seen, mut early) = (Instant::now() + Duration::from_secs(3), (0, 0), 0);
    // A full receive buffer drops packets; frames with a gap say nothing about the order.
    let (mut prev, mut gap) = (0, false);
    while Instant::now() < end {
        p.feedback(Feedback::default());
        while let Some((seq, m)) = p.recv_seq(1) {
            gap |= seq != prev + 1;
            prev = seq;
            let mut r = Reader::new(&m[1..]);
            match m[0] {
                // Loopback keeps the order, so a frame is out once its last shard is here.
                MSG_VIDEO => {
                    let h = VideoHeader::read(&mut r).unwrap();
                    seen = (h.frame, h.shard + 1);
                    gap &= h.shard != 0;
                }
                MSG_STATE => {
                    let last = State::read(&mut r).unwrap().last_frame;
                    early += (!gap) as u32 * (last > seen.0 || (last == seen.0 && last > 0 && seen.1 < 150)) as u32;
                }
                _ => {}
            }
            if Instant::now() > end {
                break;
            }
        }
    }
    stop.store(true, Relaxed);
    video.join().unwrap();
    assert!(seen.0 > 10);
    assert_eq!(early, 0, "states that announced a frame before all of it was sent");
}

#[test]
fn a_connecting_phone_cannot_be_turned_into_a_flooder() {
    // Somebody answers every HELLO with rubbish; that must not speed the phone up.
    let trap = local();
    let addr = trap.local_addr().unwrap();
    let t = std::thread::spawn(move || Client::connect(&[addr], &[7; 32], Duration::from_secs(6)).is_err());
    let (mut hellos, end) = (Vec::new(), Instant::now() + Duration::from_millis(6200));
    trap.set_read_timeout(Some(Duration::from_millis(100))).unwrap();
    let mut b = [0u8; 2048];
    while Instant::now() < end {
        if let Ok((n, from)) = trap.recv_from(&mut b) {
            hellos.push(b[..n].to_vec());
            let _ = trap.send_to(&[KIND_WELCOME; 84], from);
        }
    }
    assert!(t.join().unwrap());
    assert!(hellos.len() <= 62, "{} HELLOs in 6 s", hellos.len());
    // The host forgets unanswered handshakes, so the phone has to start a fresh one now and then.
    assert_ne!(hellos.first(), hellos.last());
}
