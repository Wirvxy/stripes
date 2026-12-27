import Foundation
import SwiftUI

/// How the session screen turns touches into input.
struct InputOptions: Equatable {
    var mode: PointerMode
    var naturalScroll: Bool
    var pointerSpeed: Double
}

/// User settings, shared by all PCs. Nothing secret goes in here.
@MainActor
final class Preferences: ObservableObject {
    private enum Key {
        static let stream = "stream"
        static let mode = "pointerMode"
        static let natural = "naturalScroll"
        static let speed = "pointerSpeed"
        static let stats = "showStats"
    }

    static let speedRange: ClosedRange<Double> = 0.5...3

    private let defaults: UserDefaults

    @Published var stream: StreamSettings {
        didSet {
            if let data = try? JSONEncoder().encode(stream) { defaults.set(data, forKey: Key.stream) }
        }
    }
    @Published var mode: PointerMode {
        didSet { defaults.set(mode.rawValue, forKey: Key.mode) }
    }
    @Published var naturalScroll: Bool {
        didSet { defaults.set(naturalScroll, forKey: Key.natural) }
    }
    @Published var pointerSpeed: Double {
        didSet { defaults.set(pointerSpeed, forKey: Key.speed) }
    }
    @Published var showStats: Bool {
        didSet { defaults.set(showStats, forKey: Key.stats) }
    }

    init(defaults: UserDefaults = .standard) {
        self.defaults = defaults
        let saved = defaults.data(forKey: Key.stream).flatMap { try? JSONDecoder().decode(StreamSettings.self, from: $0) }
        stream = saved ?? StreamSettings()
        mode = defaults.string(forKey: Key.mode).flatMap(PointerMode.init(rawValue:)) ?? .trackpad
        naturalScroll = defaults.object(forKey: Key.natural) as? Bool ?? true
        let speed = defaults.object(forKey: Key.speed) as? Double ?? 1
        pointerSpeed = min(max(speed, Self.speedRange.lowerBound), Self.speedRange.upperBound)
        showStats = defaults.bool(forKey: Key.stats)
    }

    var input: InputOptions {
        InputOptions(mode: mode, naturalScroll: naturalScroll, pointerSpeed: pointerSpeed)
    }
}
