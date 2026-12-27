import XCTest
@testable import PCRemote

final class AnnexBTests: XCTestCase {
    private func units(_ bytes: [UInt8]) -> [Range<Int>] {
        bytes.withUnsafeBytes { (p: UnsafeRawBufferPointer) in AnnexB.units(p) }
    }

    func testFindsUnits() {
        XCTAssertEqual(units([0, 0, 0, 1, 0x67, 9, 0, 0, 1, 0x68, 0, 0, 0, 1, 0x65, 1, 1]), [4..<6, 9..<10, 14..<17])
        XCTAssertEqual(units([0, 0, 1, 7, 0, 0]), [3..<4], "zeros at the end belong to no unit")
        XCTAssertEqual(units([0, 0, 1, 0, 0, 1, 5]), [6..<7], "an empty unit does not count")
        XCTAssertEqual(units([1, 2, 3]), [])
        XCTAssertEqual(units([0, 0, 1]), [])
        XCTAssertEqual(units([1]), [])
        XCTAssertEqual(units([]), [])
    }

    func testStartCodesAtEveryVectorBoundary() {
        for n in 0..<64 {
            let padding = [UInt8](repeating: 1, count: n)
            let payload: [UInt8] = [0, 0, 1, 0x65, 0, 0, 3, 1, 0, 0, 0, 1, 0x41]
            let bytes = padding + payload + [UInt8](repeating: 0, count: 32)
            XCTAssertEqual(units(bytes), [(n+3)..<(n+8), (n+12)..<(n+13)])
        }
    }

    /// Compares with the plainest possible search, on bytes that are full of near misses.
    func testAgreesWithASimpleSearch() {
        var rng = XorShift(state: 4242)
        for _ in 0..<2000 {
            let bytes = (0..<Int(rng.next() % 40)).map { _ in [0, 0, 0, 1, 1, 2, 255][Int(rng.next() % 7)] as UInt8 }
            var starts: [Int] = []
            for i in 0..<max(0, bytes.count - 2) where bytes[i] == 0 && bytes[i + 1] == 0 && bytes[i + 2] == 1 {
                starts.append(i)
            }
            var want: [Range<Int>] = []
            for (n, start) in starts.enumerated() {
                var end = n + 1 < starts.count ? starts[n + 1] : bytes.count
                while end > start + 3, bytes[end - 1] == 0 { end -= 1 }
                if end > start + 3 { want.append((start + 3)..<end) }
            }
            XCTAssertEqual(units(bytes), want, "\(bytes)")
        }
    }
}
