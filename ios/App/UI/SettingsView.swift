import SwiftUI

struct SettingsView: View {
    @EnvironmentObject private var prefs: Preferences
    @Environment(\.dismiss) private var dismiss

    init() {}

    var body: some View {
        NavigationStack {
            Form {
                Section {
                    Picker("Quality limit", selection: $prefs.stream.maxKbps) {
                        Text("Automatic").tag(0)
                        Text("5 Mbit/s").tag(5_000)
                        Text("10 Mbit/s").tag(10_000)
                        Text("20 Mbit/s").tag(20_000)
                        Text("40 Mbit/s").tag(40_000)
                        Text("80 Mbit/s").tag(80_000)
                    }
                    Picker("Picture width limit", selection: $prefs.stream.maxWidth) {
                        Text("Same as the PC").tag(0)
                        Text("2560 pixels").tag(2_560)
                        Text("1920 pixels").tag(1_920)
                        Text("1280 pixels").tag(1_280)
                    }
                    Picker("Video format", selection: $prefs.stream.hevc) {
                        Text("H.264").tag(false)
                        Text("HEVC (H.265)").tag(true)
                    }
                } header: {
                    Text("Picture")
                } footer: {
                    Text("Automatic lowers the quality when the connection is slow. HEVC needs less data for the same picture, which helps on mobile data.")
                }

                Section("Pointer") {
                    Picker("One finger", selection: $prefs.mode) {
                        Text("Works like a trackpad").tag(PointerMode.trackpad)
                        Text("Points where you touch").tag(PointerMode.touch)
                    }
                    VStack(alignment: .leading) {
                        Text("Pointer speed")
                        Slider(value: $prefs.pointerSpeed, in: Preferences.speedRange, step: 0.1) {
                            Text("Pointer speed")
                        } minimumValueLabel: {
                            Image(systemName: "tortoise").accessibilityHidden(true)
                        } maximumValueLabel: {
                            Image(systemName: "hare").accessibilityHidden(true)
                        }
                    }
                    Toggle("Page follows the fingers when scrolling", isOn: $prefs.naturalScroll)
                }

                Section {
                    Toggle("Show statistics", isOn: $prefs.showStats)
                } footer: {
                    Text("Frames per second, data rate, network round trip, and the time from the PC screen to this screen.")
                }

                Section("Gestures") {
                    GestureRow(gesture: "Tap", result: "Left click")
                    GestureRow(gesture: "Tap with two fingers", result: "Right click")
                    GestureRow(gesture: "Drag with two fingers", result: "Scroll")
                    GestureRow(gesture: "Double-tap and hold", result: "Drag")
                    GestureRow(gesture: "Pinch", result: "Zoom the picture")
                }
            }
            .navigationTitle("Settings")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .confirmationAction) {
                    Button("Done") { dismiss() }
                }
            }
        }
    }
}

private struct GestureRow: View {
    let gesture: String
    let result: String

    var body: some View {
        ViewThatFits(in: .horizontal) {
            HStack {
                Text(gesture)
                Spacer()
                Text(result).foregroundStyle(.secondary)
            }
            VStack(alignment: .leading) {
                Text(gesture)
                Text(result).foregroundStyle(.secondary)
            }
        }
        .accessibilityElement(children: .combine)
    }
}
