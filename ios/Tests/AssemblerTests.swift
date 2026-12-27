import XCTest
@testable import PCRemote

/// Port of the simulation in crates/proto/src/assembler.rs, with the same seed and the same limits.
final class AssemblerTests: XCTestCase {
    /// Byte i is i * 31 + frame * 7, which repeats every 256 bytes.
    private func payload(_ frame: UInt32, _ length: Int) -> Data {
        let block = Data((0..<256).map { UInt8(truncatingIfNeeded: $0 * 31 + Int(frame) * 7) })
        var out = Data(capacity: length + 256)
        while out.count < length {
            out.append(block)
        }
        return Data(out.prefix(length))
    }

    // MARK: Parity

    func testParityRepairsAnySingleLoss() {
        for length in [1, 500, Spec.shard, Spec.shard + 1, 5 * Spec.shard - 3, 23 * Spec.shard + 17] {
            for group in [1, 3, 10] {
                let frame = SplitFrame(frame: 1, flags: Spec.flagKey, data: payload(1, length), group: group)
                for lost in 0..<frame.count {
                    var assembler = FrameAssembler()
                    var out: [CompleteFrame] = []
                    for shard in 0..<frame.shards where shard != lost {
                        let (header, bytes) = frame.shard(shard)
                        out += assembler.shard(header, bytes, now: 100)
                    }
                    XCTAssertEqual(out.count, 1, "length \(length), group \(group), lost \(lost)")
                    XCTAssertEqual(out.first?.data, frame.data, "length \(length), group \(group), lost \(lost)")
                }
            }
        }
    }

    // MARK: Simulated network

    private struct Packet {
        let at: UInt64
        let order: Int
        let frame: UInt32
        let shard: UInt16
    }

    private struct Outcome {
        var frames: [CompleteFrame]
        var keyframes: Int
        var lost: UInt32
    }

    /// A lossy, reordering link to a host that answers repeat requests and keyframe requests.
    private func simulate(loss: Double, group: Int) -> Outcome {
        var rng = XorShift(state: 0x1234_5678_9abc_def1)
        var assembler = FrameAssembler()
        var out: [CompleteFrame] = []
        var sent: [SplitFrame] = []
        var air: [Packet] = []
        var order = 0
        let rtt: UInt64 = 6_000
        var keyframes = 0
        var lastKey: UInt64 = 0
        let total = 600

        func launch(_ at: UInt64, _ frame: UInt32, _ shard: UInt16) {
            air.append(Packet(at: at, order: order, frame: frame, shard: shard))
            order += 1
        }

        for ms in 0..<(total * 16 + 400) {
            let now = 1_000_000 + UInt64(ms) * 1000
            if ms % 16 == 0 && sent.count < total {
                let id = UInt32(sent.count + 1)
                // Same spacing as Server::on_message in crates/proto/src/server.rs.
                let key = assembler.wantKey && now - lastKey > 80_000 + 2 * rtt
                if key {
                    keyframes += 1
                    lastKey = now
                }
                let length = 1 + Int(rng.next() % (key ? 150_000 : 40_000))
                let frame = SplitFrame(frame: id, flags: key ? Spec.flagKey : 0, data: payload(id, length), group: group)
                for shard in 0..<frame.shards {
                    launch(now + rtt / 2 + rng.next() % 1500, id, shard)
                }
                sent.append(frame)
            }

            let due = air.filter { $0.at <= now }.sorted { ($0.at, $0.order) < ($1.at, $1.order) }
            if !due.isEmpty {
                air.removeAll { $0.at <= now }
            }
            for packet in due where !rng.chance(loss) {
                let (header, bytes) = sent[Int(packet.frame) - 1].shard(packet.shard)
                out += assembler.shard(header, bytes, now: now)
            }

            assembler.announce(last: UInt32(sent.count), now: now)
            for nack in assembler.nacks(now: now, rttUs: rtt, max: 180) {
                guard nack.frame >= 1, Int(nack.frame) <= sent.count else {
                    XCTFail("asked for frame \(nack.frame), which was never sent")
                    continue
                }
                if nack.shard == Spec.allShards {
                    for shard in 0..<sent[Int(nack.frame) - 1].count {
                        launch(now + rtt, nack.frame, shard)
                    }
                } else {
                    launch(now + rtt, nack.frame, nack.shard)
                }
            }
        }

        for frame in out {
            XCTAssertEqual(frame.data, sent[Int(frame.frame) - 1].data, "frame \(frame.frame) is corrupted")
        }
        for (a, b) in zip(out, out.dropFirst()) {
            XCTAssertTrue(b.frame == a.frame + 1 || b.flags & Spec.flagKey != 0,
                          "frame \(b.frame) cannot be decoded after frame \(a.frame)")
        }
        return Outcome(frames: out, keyframes: keyframes, lost: assembler.lost)
    }

    private func checkPerfect(_ o: Outcome) {
        XCTAssertEqual(o.frames.count, 600)
        XCTAssertEqual(o.keyframes, 1)
        XCTAssertEqual(o.lost, 0)
    }

    func testCleanLinkDeliversEverything() {
        checkPerfect(simulate(loss: 0, group: 0))
    }

    func testFivePercentLossWithoutParityNeedsNoKeyframe() {
        checkPerfect(simulate(loss: 0.05, group: 0))
    }

    func testFivePercentLossWithParityNeedsNoKeyframe() {
        checkPerfect(simulate(loss: 0.05, group: 5))
    }

    func testHeavyLossRecovers() {
        let o = simulate(loss: 0.30, group: 3)
        XCTAssertGreaterThan(o.frames.count, 500)
        XCTAssertGreaterThanOrEqual(o.frames.last?.frame ?? 0, 599)
    }

    // MARK: Single cases

    func testSinglePacketUpdatesCanUseParityFirst() throws {
        var assembler = FrameAssembler()
        for id in UInt32(1)...4 {
            let frame = SplitFrame(frame: id, flags: id == 1 ? Spec.flagKey : 0,
                                   data: payload(id, Spec.shard), group: 10)
            let (header, bytes) = frame.shard(1)
            let body = (Data(count: Spec.videoHeader) + bytes).dropFirst(Spec.videoHeader)
            let result = assembler.shard(header, body, now: UInt64(id))
            let picture = try XCTUnwrap(result.first)
            XCTAssertEqual(picture.frame, id)
            XCTAssertEqual(picture.data, frame.data)
            XCTAssertEqual(picture.data.startIndex, 0)
            XCTAssertTrue(feed(&assembler, frame, now: UInt64(id)).isEmpty, "late data and duplicate parity")
            XCTAssertFalse(assembler.wantKey)
            XCTAssertFalse(assembler.isWaiting)
        }
    }

    func testOrderedPrefixThenDuplicatesAndEarlyParity() {
        let frame = SplitFrame(frame: 1, flags: Spec.flagKey, data: payload(1, Spec.shard * 7 + 13), group: 4)
        var assembler = FrameAssembler()
        // Two groups (even and odd). Missing 3 and 7 in the odd group, 4 in the even group.
        for index in [UInt16(0), 1, 2, 1, 5, 5, 6] {
            let (h, bytes) = frame.shard(index)
            XCTAssertTrue(assembler.shard(h, bytes, now: 100).isEmpty)
        }
        XCTAssertEqual(assembler.nacks(now: 101, rttUs: 6000, max: 1).map { $0.shard }, [3])
        XCTAssertEqual(assembler.nacks(now: 102, rttUs: 6000, max: 20).map { $0.shard }, [4])
        for index in [UInt16(9), 8, 8] {
            let (h, bytes) = frame.shard(index)
            XCTAssertTrue(assembler.shard(h, bytes, now: 103).isEmpty)
        }
        // Repair shard 4, and wait for one more odd shard before rebuilding the short last one.
        XCTAssertEqual(assembler.nacks(now: 104, rttUs: 6000, max: 20).map { $0.shard }, [7])
        let (h, bytes) = frame.shard(3)
        XCTAssertEqual(assembler.shard(h, bytes, now: 105).map { $0.data }, [frame.data])
        XCTAssertFalse(assembler.isWaiting)
    }

    func testSlicedOrderedPacketsAndRepairOfShortTail() {
        var assembler = FrameAssembler()
        for id in UInt32(1)...3 {
            let frame = SplitFrame(frame: id, flags: id == 1 ? Spec.flagKey : 0,
                                   data: payload(id, Spec.shard * 3 + 7), group: 10)
            // Data slices from the reader have a nonzero startIndex. The second
            // frame loses its final seven bytes, so parity supplies that tail.
            var out: [CompleteFrame] = []
            for shard in 0..<frame.shards where !(id == 2 && shard == 3) {
                let (header, bytes) = frame.shard(shard)
                let body = (Data(count: Spec.videoHeader) + bytes).dropFirst(Spec.videoHeader)
                out += assembler.shard(header, body, now: UInt64(id))
            }
            XCTAssertEqual(out.map { $0.data }, [frame.data])
            XCTAssertEqual(out.first?.data.startIndex, 0)
        }
    }

    func testDecoderResetDiscardsPartiallyReceivedDelta() {
        var assembler = FrameAssembler()
        let key = SplitFrame(frame: 1, flags: Spec.flagKey, data: payload(1, 30), group: 0)
        XCTAssertEqual(feed(&assembler, key, now: 1).count, 1)
        let delta = SplitFrame(frame: 2, flags: 0, data: payload(2, Spec.shard + 5), group: 0)
        let (h, body) = delta.shard(0)
        XCTAssertTrue(assembler.shard(h, body, now: 2).isEmpty)
        assembler.requireKey()
        // Reuse the id and length to expose any lingering reference to the old prefix.
        let replacement = SplitFrame(frame: 2, flags: Spec.flagKey, data: payload(3, Spec.shard + 5), group: 0)
        XCTAssertEqual(feed(&assembler, replacement, now: 3).map { $0.data }, [replacement.data])
        XCTAssertFalse(assembler.isWaiting)
    }

    func testLateFrameReleasesAnOrderedBacklogAndKeepsTheNextGap() {
        var assembler = FrameAssembler()
        func send(_ id: UInt32) -> [UInt32] {
            let frame = SplitFrame(frame: id, flags: id == 1 ? Spec.flagKey : 0, data: payload(id, 30), group: 0)
            return feed(&assembler, frame, now: 1_000).map { $0.frame }
        }
        XCTAssertEqual(send(1), [1])
        for id in UInt32(3)...100 { XCTAssertTrue(send(id).isEmpty) }
        XCTAssertTrue(send(102).isEmpty)
        XCTAssertEqual(send(2), Array(UInt32(2)...100))
        XCTAssertEqual(assembler.nacks(now: 10_000, rttUs: 6000, max: 5).map { $0.frame }, [101])
        XCTAssertEqual(send(101), [101, 102])
        XCTAssertFalse(assembler.isWaiting)
        XCTAssertEqual(assembler.lost, 0)
    }

    private func feed(_ assembler: inout FrameAssembler, _ frame: SplitFrame, now: UInt64) -> [CompleteFrame] {
        var out: [CompleteFrame] = []
        for shard in 0..<frame.shards {
            let (header, bytes) = frame.shard(shard)
            out += assembler.shard(header, bytes, now: now)
        }
        return out
    }

    func testWaitsForAKeyframe() {
        var assembler = FrameAssembler()
        XCTAssertTrue(assembler.wantKey)
        let delta = SplitFrame(frame: 1, flags: 0, data: payload(1, 100), group: 0)
        XCTAssertTrue(feed(&assembler, delta, now: 1_000_000).isEmpty)
        let key = SplitFrame(frame: 2, flags: Spec.flagKey, data: payload(2, 100), group: 0)
        XCTAssertEqual(feed(&assembler, key, now: 1_016_000).map { $0.frame }, [2])
        XCTAssertFalse(assembler.wantKey)
    }

    /// When the screen stops changing after a lost frame, only the host's announcement reveals it.
    /// Quiet time is 3 ms plus a quarter round trip, and a repeat waits for the round trip plus 4 ms.
    func testLostLastFrameIsRequested() {
        var assembler = FrameAssembler()
        let key = SplitFrame(frame: 1, flags: Spec.flagKey, data: payload(1, 100), group: 0)
        XCTAssertEqual(feed(&assembler, key, now: 1_000_000).count, 1)
        assembler.announce(last: 2, now: 1_001_000)
        XCTAssertTrue(assembler.nacks(now: 1_005_400, rttUs: 6_000, max: 180).isEmpty, "may just be late")
        let nacks = assembler.nacks(now: 1_005_600, rttUs: 6_000, max: 180)
        XCTAssertEqual(nacks.map { $0.frame }, [2])
        XCTAssertEqual(nacks.map { $0.shard }, [Spec.allShards])
        XCTAssertTrue(assembler.nacks(now: 1_015_500, rttUs: 6_000, max: 180).isEmpty, "answer is still on its way")
        XCTAssertEqual(assembler.nacks(now: 1_015_700, rttUs: 6_000, max: 180).count, 1, "asks again")
    }

    func testGivesUpAndAsksForAKeyframe() {
        var assembler = FrameAssembler()
        let key = SplitFrame(frame: 1, flags: Spec.flagKey, data: payload(1, 100), group: 0)
        XCTAssertEqual(feed(&assembler, key, now: 1_000_000).count, 1)
        assembler.announce(last: 2, now: 1_001_000)
        _ = assembler.nacks(now: 1_004_000, rttUs: 6_000, max: 180)
        XCTAssertFalse(assembler.wantKey)
        _ = assembler.nacks(now: 1_200_000, rttUs: 6_000, max: 180)
        XCTAssertTrue(assembler.wantKey)
        XCTAssertEqual(assembler.lost, 1)
    }

    func testRejectsMalformedHeaders() {
        let good = VideoHeader(flags: 1, frame: 1, shard: 0, count: 1, parity: 0, len: 10, captureUs: 0, encodeUs: 0)
        var bad: [VideoHeader] = []
        func variant(_ change: (inout VideoHeader) -> Void) {
            var h = good
            change(&h)
            bad.append(h)
        }
        variant { $0.count = 0 }
        variant { $0.count = 2 }
        variant { $0.shard = 1 }
        variant { $0.len = 0 }
        variant { $0.len = UInt32.max }
        variant { $0.parity = 2 }
        variant { $0.frame = UInt32.max }

        var assembler = FrameAssembler()
        for header in bad {
            XCTAssertTrue(assembler.shard(header, Data(count: 10), now: 0).isEmpty)
        }
        XCTAssertTrue(assembler.shard(good, Data(count: 9), now: 0).isEmpty, "payload length must match")
        XCTAssertEqual(assembler.shard(good, Data(count: 10), now: 0).count, 1)
    }

    // MARK: Limits

    func testLateOldKeyframeIsNotShownAgain() {
        var assembler = FrameAssembler()
        let key = SplitFrame(frame: 1, flags: Spec.flagKey, data: payload(1, 100), group: 0)
        XCTAssertEqual(feed(&assembler, key, now: 1_000).count, 1)
        assembler.announce(last: 5, now: 2_000)
        _ = assembler.nacks(now: 500_000, rttUs: 0, max: 10)
        XCTAssertTrue(assembler.wantKey, "frame 2 never came")
        XCTAssertTrue(feed(&assembler, key, now: 500_100).isEmpty, "went back in time")
        XCTAssertTrue(assembler.wantKey)
    }

    func testKeepsOnlyWhatFollowsAnUnfinishedKeyframe() {
        var assembler = FrameAssembler()
        let key = SplitFrame(frame: 10, flags: Spec.flagKey, data: payload(10, Spec.shard + 5), group: 0)
        let before = SplitFrame(frame: 9, flags: 0, data: payload(9, 100), group: 0)
        let after = SplitFrame(frame: 11, flags: 0, data: payload(11, 100), group: 0)
        let (firstHeader, firstBytes) = key.shard(0)
        let (lastHeader, lastBytes) = key.shard(1)
        XCTAssertTrue(assembler.shard(firstHeader, firstBytes, now: 1_000).isEmpty)
        XCTAssertTrue(feed(&assembler, before, now: 1_100).isEmpty)
        XCTAssertTrue(feed(&assembler, after, now: 1_200).isEmpty)
        let out = assembler.shard(lastHeader, lastBytes, now: 1_300)
        XCTAssertEqual(out.map { $0.frame }, [10, 11])
        XCTAssertEqual(out.last?.data, after.data)
    }

    func testBigJumpAsksForAKeyframeInstead() {
        let key = SplitFrame(frame: 1, flags: Spec.flagKey, data: payload(1, 100), group: 0)

        var near = FrameAssembler()
        XCTAssertEqual(feed(&near, key, now: 1_000).count, 1)
        near.announce(last: 122, now: 2_000)
        XCTAssertFalse(near.wantKey)
        XCTAssertEqual(near.nacks(now: 10_000, rttUs: 0, max: 1000).count, 121)

        var far = FrameAssembler()
        XCTAssertEqual(feed(&far, key, now: 1_000).count, 1)
        far.announce(last: 123, now: 2_000)
        XCTAssertTrue(far.wantKey)
        XCTAssertEqual(far.lost, 1)
        XCTAssertTrue(far.nacks(now: 10_000, rttUs: 0, max: 1000).isEmpty)
    }

    func testJumpInFrameNumbersDoesNotEatMemory() {
        var assembler = FrameAssembler()
        assembler.announce(last: 300_000, now: 1_000)
        let key = SplitFrame(frame: 5, flags: Spec.flagKey, data: payload(5, 100), group: 0)
        XCTAssertEqual(feed(&assembler, key, now: 1_000).count, 1)
        XCTAssertTrue(assembler.wantKey, "300000 frames behind")
        XCTAssertTrue(assembler.nacks(now: 50_000, rttUs: 0, max: 1000).isEmpty, "no placeholders were made")
        // The last possible frame number must not overflow.
        let last = SplitFrame(frame: UInt32.max, flags: Spec.flagKey, data: payload(5, 100), group: 0)
        XCTAssertTrue(feed(&assembler, last, now: 60_000).isEmpty)
        _ = assembler.nacks(now: 70_000, rttUs: 0, max: 10)
    }

    /// Four unfinished frames of 8 MB fill the 32 MB limit; a fifth must not be stored.
    func testClaimedSizesAreLimitedInTotal() {
        var assembler = FrameAssembler()
        let key = SplitFrame(frame: 1, flags: Spec.flagKey, data: payload(1, 10), group: 0)
        XCTAssertEqual(feed(&assembler, key, now: 1).count, 1)
        let length = 8 << 20
        let count = UInt16((length + Spec.shard - 1) / Spec.shard)
        let bytes = Data(count: Spec.shard)
        for frame in UInt32(2)...6 {
            XCTAssertFalse(assembler.wantKey, "gave up before frame \(frame)")
            let header = VideoHeader(flags: 0, frame: frame, shard: 0, count: count, parity: 0, len: UInt32(length),
                                     captureUs: 0, encodeUs: 0)
            XCTAssertTrue(assembler.shard(header, bytes, now: 2).isEmpty)
        }
        XCTAssertTrue(assembler.wantKey)
        XCTAssertEqual(assembler.lost, 1)
        XCTAssertTrue(assembler.nacks(now: 10_000, rttUs: 0, max: 1000).isEmpty, "everything was let go")
    }

    func testKeyframeJumpReleasesTheOldMemoryBudget() {
        var assembler = FrameAssembler()
        let bytes = Data(count: Spec.shard)
        let size = 8 << 20
        let count = UInt16((size + Spec.shard - 1) / Spec.shard)
        for id in UInt32(1)...8 {
            if id == 1 || id == 5 {
                let key = SplitFrame(frame: id, flags: Spec.flagKey, data: payload(id, 10), group: 0)
                XCTAssertEqual(feed(&assembler, key, now: UInt64(id)).map { $0.frame }, [id])
            } else {
                // Three unfinished 8 MB frames either side of a keyframe jump.
                let h = VideoHeader(flags: 0, frame: id, shard: 0, count: count, parity: 0,
                                    len: UInt32(size), captureUs: 0, encodeUs: 0)
                XCTAssertTrue(assembler.shard(h, bytes, now: UInt64(id)).isEmpty)
            }
        }
        XCTAssertFalse(assembler.wantKey)
        XCTAssertEqual(assembler.lost, 0)
    }

    /// A slow but loss-free link must cause no repeat requests: they would double the load and
    /// choke it. 3 Mbit/s, 60 ms round trip, first frame 60 KB.
    func testSlowLinkWithoutLossIsNotFloodedWithRequests() {
        var assembler = FrameAssembler()
        let frames = (UInt32(1)...60).map { id in
            SplitFrame(frame: id, flags: id == 1 ? Spec.flagKey : 0, data: payload(id, id == 1 ? 60_000 : 5_000), group: 0)
        }
        var free: UInt64 = 0
        var air: [(at: UInt64, frame: Int, shard: UInt16)] = []
        for (i, frame) in frames.enumerated() {
            free = max(free, 1_000_000 + UInt64(i) * 16_667)
            for shard in 0..<frame.shards {
                free += 3_200
                air.append((at: free + 30_000, frame: i, shard: shard))
            }
        }
        var arrived = 0
        var delivered = 0
        var asked = 0
        for ms in 0..<2500 {
            let now = 1_000_000 + UInt64(ms) * 1000
            while arrived < air.count && air[arrived].at <= now {
                let packet = air[arrived]
                arrived += 1
                let (header, bytes) = frames[packet.frame].shard(packet.shard)
                delivered += assembler.shard(header, bytes, now: now).count
            }
            asked += assembler.nacks(now: now, rttUs: 60_000, max: 180).count
        }
        XCTAssertEqual(delivered, 60)
        XCTAssertEqual(asked, 0)
        XCTAssertEqual(assembler.lost, 0)
    }

    /// An arithmetic overflow would end the whole test run here. Shorter than the Rust version,
    /// because unoptimised Swift is much slower.
    func testRandomHeadersNeverCrash() {
        var rng = XorShift(state: 77)
        var assembler = FrameAssembler()
        let bases: [UInt32] = [1, 1_000, UInt32.max - 40]
        let rounds = 15_000
        for i in 0..<(bases.count * rounds) {
            let now = UInt64(i) * 300
            let base = bases[i / rounds]
            let length = 1 + Int(rng.next() % 5_000)
            let count = (length + Spec.shard - 1) / Spec.shard
            let parity = Int(rng.next() % UInt64(count + 1))
            let shard = Int(rng.next() % UInt64(count + parity))
            let key = rng.chance(0.1)
            let header = VideoHeader(flags: key ? Spec.flagKey : 0, frame: base &+ UInt32(rng.next() % 40),
                                     shard: UInt16(shard), count: UInt16(count), parity: UInt16(parity),
                                     len: UInt32(length), captureUs: 0, encodeUs: 0)
            let size = shard < count ? min(length - shard * Spec.shard, Spec.shard) : min(length, Spec.shard)
            _ = assembler.shard(header, Data(count: size), now: now)
            if i % 5 == 0 {
                _ = assembler.nacks(now: now, rttUs: rng.next() % 50_000, max: 180)
            }
            if i % 50 == 0 {
                assembler.announce(last: base &+ UInt32(rng.next() % 300), now: now)
            }
        }
    }
}
