import XCTest

/// Drives the real app in the simulator against crates/mockhost.
///
/// The CI job starts the mock host and passes its pairing code as TEST_RUNNER_PCR_PAIR. When these
/// tests are done, it checks the mock host's log for the clicks, moves and characters made here.
final class ConnectionUITests: XCTestCase {
    @MainActor private var app: XCUIApplication!

    override func setUpWithError() throws {
        continueAfterFailure = false
    }

    // MARK: Tests

    @MainActor
    func testControlThePC() throws {
        try connect()
        let screen = element("screen")
        XCTAssertTrue(screen.waitForExistence(timeout: 10), "the session screen is missing")
        attachScreenshot("1 connected")

        // The pauses keep one gesture from being read as part of the next, such as a double tap.
        screen.tap()
        pause(1.2)
        screen.twoFingerTap()
        pause(1.2)

        let from = screen.coordinate(withNormalizedOffset: CGVector(dx: 0.35, dy: 0.45))
        let to = screen.coordinate(withNormalizedOffset: CGVector(dx: 0.60, dy: 0.55))
        from.press(forDuration: 0.05, thenDragTo: to)
        pause(1.2)
        attachScreenshot("2 after gestures")

        button("keyboardButton").tap()
        typeHi()
        attachScreenshot("3 keyboard")

        waitForFrameRate(timeout: 20)
        attachScreenshot("4 statistics")
        XCTAssertEqual(statusValue(), "connected", "still connected after all input")
    }

    @MainActor
    func testDisconnectReturnsHome() throws {
        try connect()
        // Keep drawing past the early disconnects seen with a 60 fps stream.
        waitForFrameRate(timeout: 20)
        pause(15)
        XCTAssertEqual(app.state, .runningForeground)
        XCTAssertEqual(statusValue(), "connected")
        waitForFrameRate(timeout: 5)
        button("disconnectButton").tap()
        XCTAssertTrue(element("addButton").waitForExistence(timeout: 10), "the list of PCs should come back")
        let end = Date().addingTimeInterval(5)
        while element("screen").exists && Date() < end {
            pause(0.25)
        }
        XCTAssertFalse(element("screen").exists, "the session screen should be gone")
        attachScreenshot("5 disconnected")
    }

    // MARK: Connecting

    @MainActor
    private func connect() throws {
        guard let pair = ProcessInfo.processInfo.environment["PCR_PAIR"], !pair.isEmpty else {
            throw XCTSkip("PCR_PAIR is not set, so there is no host to connect to and nothing was tested")
        }
        app = XCUIApplication()
        app.launchEnvironment["PCR_PAIR"] = pair
        app.launch()
        allowLocalNetworkIfAsked()
        waitForStatus("connected", timeout: 40)
    }

    @MainActor
    private func allowLocalNetworkIfAsked() {
        let alert = XCUIApplication(bundleIdentifier: "com.apple.springboard").alerts.firstMatch
        guard alert.waitForExistence(timeout: 3) else { return }
        for title in ["Allow", "OK"] where alert.buttons[title].exists {
            alert.buttons[title].tap()
            return
        }
    }

    @MainActor
    private func statusValue() -> String {
        let status = element("status")
        guard status.exists else { return "missing" }
        return status.value as? String ?? "no value"
    }

    @MainActor
    private func waitForStatus(_ wanted: String, timeout: TimeInterval) {
        let end = Date().addingTimeInterval(timeout)
        var last = "never read"
        while Date() < end {
            last = statusValue()
            if last == wanted { return }
            pause(0.25)
        }
        attachScreenshot("status is \(last)")
        XCTFail("status is '\(last)', expected '\(wanted)' within \(Int(timeout)) s")
    }

    // MARK: Helpers

    @MainActor
    private func element(_ id: String) -> XCUIElement {
        app.descendants(matching: .any).matching(identifier: id).firstMatch
    }

    @MainActor
    private func button(_ id: String) -> XCUIElement {
        let b = element(id)
        XCTAssertTrue(b.waitForExistence(timeout: 5), "\(id) is missing")
        return b
    }

    private func pause(_ seconds: TimeInterval) {
        Thread.sleep(forTimeInterval: seconds)
    }

    @MainActor
    private func attachScreenshot(_ name: String) {
        let shot = XCTAttachment(screenshot: XCUIScreen.main.screenshot())
        shot.name = name
        shot.lifetime = .keepAlways
        add(shot)
    }

    /// Lower case matters: the CI job looks for exactly these two characters on the host.
    @MainActor
    private func typeHi() {
        let keyboard = app.keyboards.firstMatch
        guard keyboard.waitForExistence(timeout: 5) else {
            // No on-screen keyboard: the simulator is using the Mac's.
            app.typeText("hi")
            return
        }
        // A new simulator first shows a tip about sliding to type.
        let tip = app.buttons["Continue"]
        if tip.waitForExistence(timeout: 1) {
            tip.tap()
        }
        for letter in ["h", "i"] {
            let key = keyboard.keys[letter]
            XCTAssertTrue(key.waitForExistence(timeout: 5), "key '\(letter)' is not on the keyboard")
            key.tap()
        }
    }

    /// The statistics line starts with the frame rate: "60 fps · ...".
    @MainActor
    private func waitForFrameRate(timeout: TimeInterval) {
        let stats = element("stats")
        XCTAssertTrue(stats.waitForExistence(timeout: 10), "no statistics on screen")
        let end = Date().addingTimeInterval(timeout)
        var text = ""
        while Date() < end {
            text = stats.label
            if let rate = Int(text.prefix(while: { $0.isNumber })), rate > 0 {
                print("statistics in the simulator: \(text)")
                return
            }
            pause(0.5)
        }
        XCTFail("no video frames were shown; statistics: '\(text)'")
    }
}
