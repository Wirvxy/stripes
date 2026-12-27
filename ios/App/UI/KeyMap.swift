// Windows virtual keys and sticky modifiers. No UIKit, so it can be unit-tested.
import Foundation

enum VirtualKey {
    static let backspace: UInt16 = 0x08
    static let tab: UInt16 = 0x09
    static let enter: UInt16 = 0x0D
    static let escape: UInt16 = 0x1B
    static let space: UInt16 = 0x20
    static let pageUp: UInt16 = 0x21
    static let pageDown: UInt16 = 0x22
    static let end: UInt16 = 0x23
    static let home: UInt16 = 0x24
    static let left: UInt16 = 0x25
    static let up: UInt16 = 0x26
    static let right: UInt16 = 0x27
    static let down: UInt16 = 0x28
    static let delete: UInt16 = 0x2E
    static let f1: UInt16 = 0x70
    static let leftShift: UInt16 = 0xA0
    static let leftControl: UInt16 = 0xA2
    static let leftAlt: UInt16 = 0xA4
    static let leftWindows: UInt16 = 0x5B
}

enum KeyMap {
    /// Characters that are always sent as keys.
    static func control(_ c: Character) -> UInt16? {
        switch c {
        case "\n", "\r", "\r\n": return VirtualKey.enter
        case "\t": return VirtualKey.tab
        default: return nil
        }
    }

    /// The key for a character in a shortcut such as Ctrl+C. Punctuation follows the US layout.
    static func shortcut(_ c: Character) -> UInt16? {
        if let ascii = c.asciiValue {
            switch ascii {
            case 0x30...0x39: return UInt16(ascii)
            case 0x41...0x5A: return UInt16(ascii)
            case 0x61...0x7A: return UInt16(ascii - 0x20)
            default: break
            }
        }
        switch c {
        case " ": return VirtualKey.space
        case ";": return 0xBA
        case "=", "+": return 0xBB
        case ",": return 0xBC
        case "-": return 0xBD
        case ".": return 0xBE
        case "/": return 0xBF
        case "`": return 0xC0
        case "[": return 0xDB
        case "\\": return 0xDC
        case "]": return 0xDD
        case "'": return 0xDE
        default: return nil
        }
    }
}

enum ModifierKey: Int, CaseIterable {
    case control, alt, shift, windows

    var virtualKey: UInt16 {
        switch self {
        case .control: return VirtualKey.leftControl
        case .alt: return VirtualKey.leftAlt
        case .shift: return VirtualKey.leftShift
        case .windows: return VirtualKey.leftWindows
        }
    }

    var title: String {
        switch self {
        case .control: return "Ctrl"
        case .alt: return "Alt"
        case .shift: return "Shift"
        case .windows: return "Win"
        }
    }

    var spokenName: String {
        switch self {
        case .control: return "Control"
        case .alt: return "Alt"
        case .shift: return "Shift"
        case .windows: return "Windows"
        }
    }
}

/// One tap holds a modifier for the next key or click, a double tap locks it, another tap lets go.
/// The key is really held down on the PC meanwhile, so Alt+Tab and Ctrl+click work too.
struct ModifierState: Equatable {
    enum Level: Equatable { case off, once, locked }
    enum Change: Equatable { case press, release, none }

    static let doubleTapTime = 0.4

    private var levels: [ModifierKey: Level] = [:]
    private var tapped: [ModifierKey: TimeInterval] = [:]

    init() {}

    func level(_ key: ModifierKey) -> Level {
        levels[key] ?? .off
    }

    func isOn(_ key: ModifierKey) -> Bool {
        level(key) != .off
    }

    /// Letters must then go as keys, not as text.
    var makesShortcuts: Bool {
        isOn(.control) || isOn(.alt) || isOn(.windows)
    }

    mutating func tap(_ key: ModifierKey, at time: TimeInterval) -> Change {
        let previous = tapped[key]
        tapped[key] = time
        switch level(key) {
        case .off:
            levels[key] = .once
            return .press
        case .once:
            if let previous, time - previous < Self.doubleTapTime {
                levels[key] = .locked
                return .none
            }
            levels[key] = .off
            return .release
        case .locked:
            levels[key] = .off
            return .release
        }
    }

    /// Call after a key or click. Returns the modifiers to let go of.
    mutating func consume() -> [ModifierKey] {
        let done = ModifierKey.allCases.filter { level($0) == .once }
        for key in done { levels[key] = .off }
        return done
    }

    mutating func reset() {
        levels.removeAll()
        tapped.removeAll()
    }
}
