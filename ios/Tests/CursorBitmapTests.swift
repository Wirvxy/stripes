import XCTest
@testable import PCRemote

/// Pieces are laid out as in CursorShape::chunks in crates/proto/src/wire.rs.
final class CursorBitmapTests: XCTestCase {
    private func piece(id: UInt32, width: UInt16, height: UInt16, offset: UInt32, _ bytes: Data) -> Reader {
        func little<T: FixedWidthInteger>(_ v: T) -> Data {
            withUnsafeBytes(of: v.littleEndian) { Data($0) }
        }
        var d = little(id)
        d += little(width)
        d += little(height)
        d += little(UInt16(3))
        d += little(UInt16(4))
        d += little(offset)
        d += bytes
        return Reader(d)
    }

    func testCollectsPiecesInAnyOrder() {
        // 20 x 30 pixels = 2400 bytes = 1100 + 1100 + 200.
        let image = patterned(2400)
        var bitmap = CursorBitmap()
        var last = piece(id: 7, width: 20, height: 30, offset: 2200, image.subdata(in: 2200..<2400))
        var first = piece(id: 7, width: 20, height: 30, offset: 0, image.subdata(in: 0..<1100))
        var again = first
        var middle = piece(id: 7, width: 20, height: 30, offset: 1100, image.subdata(in: 1100..<2200))
        XCTAssertFalse(bitmap.add(&last))
        XCTAssertFalse(bitmap.add(&first))
        XCTAssertFalse(bitmap.add(&again), "a repeated piece must not count twice")
        XCTAssertFalse(bitmap.isComplete)
        XCTAssertTrue(bitmap.add(&middle))
        XCTAssertTrue(bitmap.isComplete)
        XCTAssertEqual(bitmap.id, 7)
        XCTAssertEqual(bitmap.width, 20)
        XCTAssertEqual(bitmap.height, 30)
        XCTAssertEqual(bitmap.hotX, 3)
        XCTAssertEqual(bitmap.hotY, 4)
        XCTAssertEqual(bitmap.bgra, image)
    }

    func testRejectsPiecesThatDoNotFit() {
        var bitmap = CursorBitmap()
        var tooFar = piece(id: 1, width: 2, height: 2, offset: 8, Data(count: 9))
        XCTAssertFalse(bitmap.add(&tooFar))
        var wayOut = piece(id: 1, width: 2, height: 2, offset: UInt32.max, Data(count: 4))
        XCTAssertFalse(bitmap.add(&wayOut))
        var empty = piece(id: 1, width: 0, height: 0, offset: 0, Data(count: 4))
        XCTAssertFalse(bitmap.add(&empty))
        XCTAssertFalse(bitmap.isComplete)
    }
}
