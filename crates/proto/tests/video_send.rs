//! Verify every UDP segment, including short tails followed by parity and the next frame.
mod common;
use common::{host, picture, Raw};
use proto::assembler::Assembler;
use proto::wire::{Reader, VideoHeader, MAX_DATAGRAM, MSG_VIDEO, SHARD};
use std::time::Duration;

/// Use a fresh session per size. With only the opening feedback the sender keeps its initial
/// parity setting (one packet per ten data packets).
fn stream(size: usize) {
    let h = host();
    let mut phone = Raw::connect(&h);
    phone.sock.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
    let session = h.server.wait_session();
    let mut assembler = Assembler::default();
    let mut packet = [0; MAX_DATAGRAM + 1];
    let mut frames = Vec::new();
    let count = size.div_ceil(SHARD);
    let packets = count + count.div_ceil(10);
    for id in 1..=2 {
        let expected = picture(id, size);
        let mut seen = vec![false; packets];
        h.server.send_frame(&session, expected.clone(), id == 1, false, 0, 0);
        for _ in 0..packets {
            let (n, _) = phone.sock.recv_from(&mut packet).expect("missing video packet");
            assert!(n <= MAX_DATAGRAM);
            let (_, m) = phone.rx.open(&mut packet[..n]).expect("one independent datagram");
            assert_eq!(m[0], MSG_VIDEO);
            let mut r = Reader::new(&m[1..]);
            let header = VideoHeader::read(&mut r).unwrap();
            assert_eq!(header.frame, id);
            assert!(!std::mem::replace(&mut seen[header.shard as usize], true));
            assembler.shard(header, r.rest(), 0, &mut frames);
        }
        assert_eq!(frames.len(), 1);
        assert!(frames.pop().unwrap().data == expected, "frame {id} differs for {size} bytes");
    }
    h.server.stop();
}

#[test]
fn video_datagrams_survive_full_and_short_tails() {
    for size in [1, SHARD, SHARD + 1, SHARD * 16, SHARD * 16 + 1, SHARD * 35 + 27] {
        stream(size);
    }
}
