import XCTest
@testable import PCRemote

final class InputTapTests: XCTestCase {
    func testOrderedPairsReleaseOnlyTheTappedInput() {
        var buttons: Set<UInt16> = [MouseButton.left.rawValue, MouseButton.right.rawValue]
        var keys: Set<UInt16> = [0x10, 0x41] // Shift and A

        let click = InputTap.click(.right).events(heldButtons: &buttons, heldKeys: &keys)
        XCTAssertEqual(click.map { $0.kind }, [Wire.buttonDown, Wire.buttonUp])
        XCTAssertEqual(click.map { $0.code }, [1, 1])
        XCTAssertEqual(click.map { $0.value }, [0, 0])
        XCTAssertEqual(buttons, [MouseButton.left.rawValue])
        XCTAssertEqual(keys, [0x10, 0x41])

        let press = InputTap.press(0x41).events(heldButtons: &buttons, heldKeys: &keys)
        XCTAssertEqual(press.map { $0.kind }, [Wire.keyDown, Wire.keyUp])
        XCTAssertEqual(press.map { $0.code }, [0x41, 0x41])
        XCTAssertEqual(press.map { $0.value }, [0, 0])
        XCTAssertEqual(buttons, [MouseButton.left.rawValue])
        XCTAssertEqual(keys, [0x10])
    }
}
