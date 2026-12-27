import SwiftUI
import UIKit

private struct SessionContainer: UIViewControllerRepresentable {
    let target: SessionTarget
    let model: SessionModel
    let stream: StreamSettings
    let input: InputOptions

    func makeUIViewController(context: Context) -> SessionViewController {
        let c = SessionViewController(target: target, stream: stream, input: input, model: model)
        model.controller = c
        return c
    }

    func updateUIViewController(_ c: SessionViewController, context: Context) {
        c.apply(stream: stream, input: input)
    }

    static func dismantleUIViewController(_ c: SessionViewController, coordinator: ()) {
        c.shutDown()
    }
}

/// The remote screen with everything that floats over it.
struct SessionScreen: View {
    let target: SessionTarget

    @EnvironmentObject private var prefs: Preferences
    @Environment(\.dismiss) private var dismiss
    @StateObject private var model = SessionModel()
    @State private var controlsShown = true
    @State private var showSettings = false
    @State private var takesLong = false
    /// Changes with every use of the controls and restarts the hide timer.
    @State private var activity = 0

    init(target: SessionTarget) {
        self.target = target
    }

    var body: some View {
        ZStack {
            Color.black.ignoresSafeArea()
            SessionContainer(target: target, model: model, stream: prefs.stream, input: prefs.input)
                .ignoresSafeArea()
            statusMarker
            connectionPanel
            VStack(spacing: 8) {
                controls
                if statsShown {
                    StatsView(model: model.stats)
                }
                Spacer(minLength: 0)
            }
            .padding(.top, 6)
            .padding(.horizontal, 8)
        }
        .ignoresSafeArea(.keyboard)
        .statusBarHidden()
        // Do not hide the home indicator as well: iOS then ignores this for the bottom edge, and one
        // swipe up from there would leave the app.
        .defersSystemGestures(on: .all)
        .sheet(isPresented: $showSettings, onDismiss: { activity += 1 }) {
            SettingsView()
                .environmentObject(prefs)
        }
        .onChange(of: model.status) { _ in
            takesLong = false
            controlsShown = true
            activity += 1
        }
        .task(id: activity) {
            try? await Task.sleep(nanoseconds: 4_000_000_000)
            guard !Task.isCancelled, mayHideControls else { return }
            withAnimation(.easeOut(duration: 0.2)) { controlsShown = false }
        }
        .task(id: model.status.uiKey) {
            guard model.status != .connected else { return }
            try? await Task.sleep(nanoseconds: 8_000_000_000)
            if !Task.isCancelled { takesLong = true }
        }
    }

    private var statsShown: Bool { prefs.showStats || target.isTest }

    private var mayHideControls: Bool {
        model.status == .connected && !showSettings && !target.isTest && !UIAccessibility.isVoiceOverRunning
    }

    /// Lets VoiceOver and the UI tests read the connection state at any time.
    private var statusMarker: some View {
        VStack {
            Color.clear
                .frame(width: 44, height: 4)
                .accessibilityElement()
                .accessibilityLabel("Connection")
                .accessibilityValue(model.status.uiKey)
                .accessibilityIdentifier("status")
            Spacer()
        }
        .allowsHitTesting(false)
    }

    // MARK: Controls

    @ViewBuilder private var controls: some View {
        if controlsShown {
            HStack(spacing: 2) {
                ControlButton(title: model.keyboardShown ? "Hide keyboard" : "Show keyboard", symbol: "keyboard", on: model.keyboardShown, id: "keyboardButton") {
                    used()
                    model.controller?.toggleKeyboard()
                }
                ControlButton(
                    title: prefs.mode == .trackpad ? "Switch to direct touch" : "Switch to trackpad",
                    symbol: prefs.mode == .trackpad ? "rectangle.and.hand.point.up.left" : "hand.tap",
                    on: false,
                    id: "modeButton"
                ) {
                    used()
                    prefs.mode = prefs.mode == .trackpad ? .touch : .trackpad
                    let message = prefs.mode == .trackpad ? "Trackpad" : "Direct touch"
                    UIAccessibility.post(notification: .announcement, argument: message)
                }
                ControlButton(title: "Statistics", symbol: "speedometer", on: prefs.showStats, id: "statsButton") {
                    used()
                    prefs.showStats.toggle()
                }
                ControlButton(title: "Settings", symbol: "gearshape", on: false, id: "settingsButton") {
                    used()
                    showSettings = true
                }
                ControlButton(title: "Disconnect", symbol: "xmark", on: false, id: "disconnectButton") {
                    dismiss()
                }
            }
            .padding(.horizontal, 6)
            .background(.ultraThinMaterial, in: Capsule())
            .environment(\.colorScheme, .dark)
            .dynamicTypeSize(...DynamicTypeSize.accessibility1)
            .transition(.opacity)
        } else {
            Button {
                withAnimation(.easeOut(duration: 0.15)) { controlsShown = true }
                used()
            } label: {
                Capsule()
                    .fill(.white.opacity(0.35))
                    .frame(width: 44, height: 5)
                    .shadow(radius: 1)
                    .padding(.horizontal, 14)
                    .padding(.top, 4)
                    .padding(.bottom, 20)
                    .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .accessibilityLabel("Show controls")
            .accessibilityIdentifier("controlsHandle")
        }
    }

    private func used() {
        activity += 1
    }

    // MARK: Connection state

    @ViewBuilder private var connectionPanel: some View {
        switch model.status {
        case .connected:
            EmptyView()
        case .connecting:
            if takesLong {
                HelpPanel(title: "Can't reach \(target.name) yet", message: nil, busy: true, retry: nil, close: { dismiss() })
            } else {
                BusyPill(text: "Connecting to \(target.name)…")
            }
        case .reconnecting:
            if takesLong {
                HelpPanel(title: "Lost the connection to \(target.name)", message: nil, busy: true, retry: nil, close: { dismiss() })
            } else {
                BusyPill(text: "Reconnecting…")
            }
        case .failed(let reason):
            HelpPanel(title: "Can't connect to \(target.name)", message: reason, busy: false, retry: { model.controller?.retry() }, close: { dismiss() })
        }
    }
}

private struct ControlButton: View {
    let title: String
    let symbol: String
    let on: Bool
    let id: String
    let action: () -> Void

    var body: some View {
        Button(action: action) {
            Image(systemName: symbol)
                .font(.body.weight(.medium))
                .foregroundStyle(on ? Color.accentColor : Color.white)
                .frame(minWidth: 46, minHeight: 44)
                .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityLabel(title)
        .accessibilityIdentifier(id)
        .accessibilityAddTraits(on ? .isSelected : [])
    }
}

private struct StatsView: View {
    @ObservedObject var model: StatsModel

    var body: some View {
        if let stats = model.latest {
            Text(line(stats))
                .font(.caption.monospacedDigit())
                .foregroundStyle(.white)
                .multilineTextAlignment(.center)
                .padding(.horizontal, 10)
                .padding(.vertical, 4)
                .background(.black.opacity(0.55), in: RoundedRectangle(cornerRadius: 10))
                .allowsHitTesting(false)
                .accessibilityIdentifier("stats")
        }
    }

    private func line(_ stats: SessionStats) -> String {
        let delay = stats.captureToDisplayMs.map { String(format: "%.0f ms PC to phone", $0) } ?? "– PC to phone"
        return String(format: "%.0f fps · %.1f Mbit/s · %.1f ms round trip · ", stats.fps, stats.mbps, stats.roundTripMs) + delay
    }
}

private struct BusyPill: View {
    let text: String

    var body: some View {
        HStack(spacing: 10) {
            ProgressView().tint(.white)
            Text(text).foregroundStyle(.white)
        }
        .padding(.horizontal, 18)
        .padding(.vertical, 12)
        .background(.black.opacity(0.65), in: Capsule())
        .allowsHitTesting(false)
        .accessibilityElement(children: .combine)
    }
}

/// Explains what to check when the PC does not answer.
private struct HelpPanel: View {
    let title: String
    let message: String?
    let busy: Bool
    let retry: (() -> Void)?
    let close: () -> Void

    var body: some View {
        // Scrolls only when it does not fit, such as in landscape or with large text.
        ViewThatFits(in: .vertical) {
            content
            ScrollView { content }
        }
        .frame(maxWidth: 420)
        .background(.regularMaterial, in: RoundedRectangle(cornerRadius: 18))
        .padding(.horizontal, 16)
        .padding(.top, 64)
        .padding(.bottom, 16)
    }

    private var content: some View {
        VStack(alignment: .leading, spacing: 14) {
            HStack(spacing: 10) {
                if busy { ProgressView() }
                Text(title)
                    .font(.headline)
                    .accessibilityAddTraits(.isHeader)
            }
            if let message { Text(message) }
            VStack(alignment: .leading, spacing: 10) {
                check("desktopcomputer", "The PC is on and Stripes is running on it.")
                check("wifi", "Both are on the same Wi-Fi. Away from home, the VPN is on for both.")
                check("network", "Local Network is allowed for Stripes in the iPhone's Settings.")
                check("lock.shield", "Windows Firewall lets Stripes through on private networks.")
            }
            .font(.subheadline)
            ViewThatFits(in: .horizontal) {
                HStack { buttons }
                VStack(alignment: .leading) { buttons }
            }
            .buttonStyle(.bordered)
        }
        .padding(20)
    }

    @ViewBuilder private var buttons: some View {
        if let retry {
            Button("Try again", action: retry).buttonStyle(.borderedProminent)
        }
        Button("Open Settings") { openAppSettings() }
        Button("Close", action: close)
    }

    private func check(_ symbol: String, _ text: String) -> some View {
        Label(text, systemImage: symbol)
    }
}
