//! Compares the regular per-packet sender and the Windows segmented sender on loopback.
use super::*;
use crate::assembler::Assembler;

#[test]
fn rejected_batch_disables_segmentation() {
    let (srv, s) = setup();
    if !srv.segment.load(Relaxed) {
        return;
    }
    // The test socket is IPv4 only, so this send will fail before anything leaves the PC.
    *s.peer.write().unwrap() = "[::1]:47800".parse().unwrap();
    srv.send_batch(&s, &[0; 2 * MAX_DATAGRAM]);
    assert!(!srv.segment.load(Relaxed));
    assert_eq!(s.bytes.load(Relaxed), (2 * MAX_DATAGRAM) as u64);
}

struct Path {
    server: Arc<Server>,
    session: Arc<Session>,
    receiver: UdpSocket,
    rx: Opener,
    assembler: Assembler,
    sent: Vec<Duration>,
    total: Vec<Duration>,
}

impl Path {
    fn new(segmented: bool) -> Self {
        let (mut server, session) = setup();
        if !segmented {
            // Same unconfigured socket as before UDP segmentation was added.
            Arc::get_mut(&mut server).unwrap().sock = bind_udp("127.0.0.1:0".parse().unwrap()).unwrap();
            server.segment.store(false, Relaxed);
        }
        assert_eq!(server.segment.load(Relaxed), segmented, "Windows UDP segmentation required");
        let receiver = bind_udp("127.0.0.1:0".parse().unwrap()).unwrap();
        receiver.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
        *session.peer.write().unwrap() = receiver.local_addr().unwrap();
        Self { server, session, receiver, rx: Opener::new(&[2; 32]), assembler: Assembler::default(), sent: Vec::new(), total: Vec::new() }
    }

    fn measure(&mut self, id: u32, data: &[u8], record: bool) {
        let input = data.to_vec();
        let count = data.len().div_ceil(SHARD);
        let mut packet = [0; MAX_DATAGRAM];
        let mut out = Vec::new();
        let start = Instant::now();
        self.server.send_frame(&self.session, input, id == 1, false, 0, 0);
        let sent = start.elapsed();
        // No feedback means the initial parity ratio stays at one packet per ten.
        for _ in 0..count + count.div_ceil(10) {
            let (n, _) = self.receiver.recv_from(&mut packet).unwrap();
            let (_, m) = self.rx.open(&mut packet[..n]).unwrap();
            assert_eq!(m[0], MSG_VIDEO);
            let mut r = Reader::new(&m[1..]);
            let h = VideoHeader::read(&mut r).unwrap();
            assert_eq!(h.frame, id);
            self.assembler.shard(h, r.rest(), 0, &mut out);
        }
        let total = start.elapsed();
        assert!(out.len() == 1 && out[0].data == data);
        if record {
            self.sent.push(sent);
            self.total.push(total);
        }
    }
}

#[test]
#[ignore = "manual: cargo test --release -p proto --lib paired_video_send -- --ignored --nocapture"]
fn paired_video_send() {
    fn summary(samples: &mut [Duration]) -> String {
        samples.sort_unstable();
        let us = |p: usize| samples[(samples.len() - 1) * p / 100].as_secs_f64() * 1e6;
        format!("{:.1}/{:.1}", us(50), us(95))
    }
    println!("round,bytes,mode,sender_us_median/p95,send_then_receive_us_median/p95");
    for round in 1..=3 {
        for size in [1_000, 10_417, 31_250, 83_333, 300_000] {
            let mut paths = [Path::new(false), Path::new(true)];
            let mut data = vec![0; size];
            for id in 1..=160 {
                // Alternate AB and BA every pair to share scheduling and thermal effects.
                data[0] = id as u8;
                let first = (id + round) as usize % 2;
                for i in [first, 1 - first] {
                    paths[i].measure(id, &data, id > 32);
                }
            }
            assert!(paths[1].server.segment.load(Relaxed), "segmentation failed during this measurement");
            for (name, mut p) in ["single", "segmented"].into_iter().zip(paths) {
                println!("{round},{size},{name},{},{}", summary(&mut p.sent), summary(&mut p.total));
            }
        }
    }
}
