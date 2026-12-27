import UIKit

/// Invisible view that owns the iOS keyboard and the bar of PC keys above it.
final class KeyInputView: UIView, UIKeyInput {
    var onText: ((String) -> Void)?
    var onBackspace: (() -> Void)?
    var onActive: ((Bool) -> Void)?

    let bar = KeyBar()

    // UITextInputTraits: send exactly what was typed.
    var autocorrectionType: UITextAutocorrectionType = .no
    var autocapitalizationType: UITextAutocapitalizationType = .none
    var spellCheckingType: UITextSpellCheckingType = .no
    var smartQuotesType: UITextSmartQuotesType = .no
    var smartDashesType: UITextSmartDashesType = .no
    var smartInsertDeleteType: UITextSmartInsertDeleteType = .no
    var keyboardType: UIKeyboardType = .default
    var returnKeyType: UIReturnKeyType = .default

    override init(frame: CGRect) {
        super.init(frame: frame)
        accessibilityIdentifier = "keyInput"
        accessibilityLabel = "Typing on the PC"
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) {
        fatalError("init(coder:) is not used")
    }

    override var canBecomeFirstResponder: Bool { true }
    override var inputAccessoryView: UIView? { bar }

    /// Always true, or iOS would stop sending backspace.
    var hasText: Bool { true }

    func insertText(_ text: String) {
        onText?(text)
    }

    func deleteBackward() {
        onBackspace?()
    }

    @discardableResult
    override func becomeFirstResponder() -> Bool {
        let ok = super.becomeFirstResponder()
        if ok {
            isAccessibilityElement = true
            onActive?(true)
        }
        return ok
    }

    @discardableResult
    override func resignFirstResponder() -> Bool {
        let ok = super.resignFirstResponder()
        if ok {
            isAccessibilityElement = false
            bar.stopRepeating()
            onActive?(false)
        }
        return ok
    }
}

/// Hands touches to the keys at once; a normal scroll view holds them back for 150 ms. When a touch
/// turns into a swipe, the key gets a "cancelled" and the row scrolls.
private final class KeyRow: UIScrollView {
    override init(frame: CGRect) {
        super.init(frame: frame)
        delaysContentTouches = false
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) {
        fatalError("init(coder:) is not used")
    }

    override func touchesShouldCancel(in view: UIView) -> Bool { true }
}

/// Scrollable row of keys that the iOS keyboard does not have.
final class KeyBar: UIInputView {
    var onKeyDown: ((UInt16) -> Void)?
    var onKeyUp: ((UInt16) -> Void)?
    var onModifier: ((ModifierKey) -> Void)?
    var onHide: (() -> Void)?

    private struct Key {
        let title: String?
        let symbol: String?
        let spoken: String
        let code: UInt16
        let repeats: Bool

        static func text(_ title: String, _ spoken: String, _ code: UInt16, repeats: Bool = false) -> Key {
            Key(title: title, symbol: nil, spoken: spoken, code: code, repeats: repeats)
        }

        static func arrow(_ symbol: String, _ spoken: String, _ code: UInt16) -> Key {
            Key(title: nil, symbol: symbol, spoken: spoken, code: code, repeats: true)
        }
    }

    private static let leading: [Key] = [
        .text("Esc", "Escape", VirtualKey.escape),
        .text("Tab", "Tab", VirtualKey.tab),
    ]

    private static let trailing: [Key] = [
        .arrow("arrow.left", "Left arrow", VirtualKey.left),
        .arrow("arrow.up", "Up arrow", VirtualKey.up),
        .arrow("arrow.down", "Down arrow", VirtualKey.down),
        .arrow("arrow.right", "Right arrow", VirtualKey.right),
        .text("Del", "Delete", VirtualKey.delete, repeats: true),
        .text("Home", "Home", VirtualKey.home),
        .text("End", "End", VirtualKey.end),
        .text("PgUp", "Page up", VirtualKey.pageUp),
        .text("PgDn", "Page down", VirtualKey.pageDown),
    ]

    private static let functionKeys: [Key] = (0..<12).map { (n: Int) -> Key in
        Key.text("F\(n + 1)", "F \(n + 1)", VirtualKey.f1 + UInt16(n))
    }

    private let stack = UIStackView()
    private var modifierButtons: [ModifierKey: UIButton] = [:]
    private var held: UInt16?
    /// Touched, but not pressed on the PC yet: it may still become a swipe along the row.
    private var touched: (code: UInt16, start: CGPoint, since: TimeInterval)?
    private var repeatTimer: Timer?

    /// By now a swipe has moved the finger at least `swipeSlop` points.
    private static let pressDelay = 0.07
    private static let swipeSlop: CGFloat = 2
    /// For a finger that did move, and for Delete, where a mistake costs more than the wait.
    private static let carefulDelay = 0.15

    init() {
        super.init(frame: CGRect(x: 0, y: 0, width: 320, height: 50), inputViewStyle: .keyboard)
        allowsSelfSizing = true
        translatesAutoresizingMaskIntoConstraints = false

        stack.axis = .horizontal
        stack.spacing = 6
        stack.translatesAutoresizingMaskIntoConstraints = false

        let scroll = KeyRow()
        scroll.showsHorizontalScrollIndicator = false
        scroll.alwaysBounceHorizontal = true
        scroll.translatesAutoresizingMaskIntoConstraints = false
        scroll.addSubview(stack)
        addSubview(scroll)

        let hide = makeButton(title: nil, symbol: "keyboard.chevron.compact.down", spoken: "Hide keyboard")
        hide.accessibilityIdentifier = "hideKeyboardButton"
        hide.translatesAutoresizingMaskIntoConstraints = false
        hide.addTarget(self, action: #selector(hideTapped), for: .touchUpInside)
        addSubview(hide)

        for key in Self.leading { stack.addArrangedSubview(makeKey(key)) }
        for modifier in ModifierKey.allCases {
            let b = makeButton(title: modifier.title, symbol: nil, spoken: modifier.spokenName)
            b.tag = modifier.rawValue
            b.accessibilityHint = "Holds the key for the next key or click. Double-tap quickly to lock it."
            b.addTarget(self, action: #selector(modifierTapped(_:)), for: .touchUpInside)
            modifierButtons[modifier] = b
            stack.addArrangedSubview(b)
        }
        for key in Self.trailing + Self.functionKeys { stack.addArrangedSubview(makeKey(key)) }

        let guide = safeAreaLayoutGuide
        NSLayoutConstraint.activate([
            scroll.leadingAnchor.constraint(equalTo: guide.leadingAnchor, constant: 6),
            scroll.trailingAnchor.constraint(equalTo: hide.leadingAnchor, constant: -6),
            scroll.topAnchor.constraint(equalTo: topAnchor, constant: 4),
            // With a hardware keyboard the bar sits at the bottom edge, on the home indicator.
            scroll.bottomAnchor.constraint(equalTo: guide.bottomAnchor, constant: -4),
            hide.trailingAnchor.constraint(equalTo: guide.trailingAnchor, constant: -6),
            hide.centerYAnchor.constraint(equalTo: scroll.centerYAnchor),
            hide.heightAnchor.constraint(equalTo: scroll.heightAnchor),
            stack.leadingAnchor.constraint(equalTo: scroll.contentLayoutGuide.leadingAnchor),
            stack.trailingAnchor.constraint(equalTo: scroll.contentLayoutGuide.trailingAnchor),
            stack.topAnchor.constraint(equalTo: scroll.contentLayoutGuide.topAnchor),
            stack.bottomAnchor.constraint(equalTo: scroll.contentLayoutGuide.bottomAnchor),
            stack.heightAnchor.constraint(equalTo: scroll.frameLayoutGuide.heightAnchor),
            stack.heightAnchor.constraint(greaterThanOrEqualToConstant: 42),
        ])
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) {
        fatalError("init(coder:) is not used")
    }

    func show(_ state: ModifierState) {
        for (modifier, button) in modifierButtons {
            let level = state.level(modifier)
            var c = button.configuration ?? .gray()
            c.baseBackgroundColor = level == .off ? nil : .tintColor
            c.baseForegroundColor = level == .off ? .label : .white
            c.image = level == .locked ? UIImage(systemName: "lock.fill") : nil
            button.configuration = c
            switch level {
            case .off: button.accessibilityValue = "Off"
            case .once: button.accessibilityValue = "On for the next key"
            case .locked: button.accessibilityValue = "Locked"
            }
        }
    }

    /// Also lets go of the key that is being held.
    func stopRepeating() {
        repeatTimer?.invalidate()
        repeatTimer = nil
        touched = nil
        if let code = held {
            held = nil
            onKeyUp?(code)
        }
    }

    private func makeButton(title: String?, symbol: String?, spoken: String) -> UIButton {
        var c = UIButton.Configuration.gray()
        c.title = title
        c.image = symbol.flatMap { UIImage(systemName: $0) }
        c.imagePadding = 4
        c.preferredSymbolConfigurationForImage = UIImage.SymbolConfiguration(textStyle: .footnote)
        c.baseForegroundColor = .label
        c.contentInsets = NSDirectionalEdgeInsets(top: 8, leading: 12, bottom: 8, trailing: 12)
        c.titleTextAttributesTransformer = UIConfigurationTextAttributesTransformer { attributes in
            var a = attributes
            let font = UIFont.systemFont(ofSize: 16, weight: .medium)
            a.font = UIFontMetrics(forTextStyle: .body).scaledFont(for: font, maximumPointSize: 26)
            return a
        }
        let b = UIButton(configuration: c)
        b.accessibilityLabel = spoken
        b.setContentHuggingPriority(.required, for: .horizontal)
        b.setContentCompressionResistancePriority(.required, for: .horizontal)
        return b
    }

    private func makeKey(_ key: Key) -> UIButton {
        let b = makeButton(title: key.title, symbol: key.symbol, spoken: key.spoken)
        b.tag = Int(key.code)
        if key.repeats {
            b.addTarget(self, action: #selector(repeatingDown(_:event:)), for: .touchDown)
            b.addTarget(self, action: #selector(repeatingMoved(_:event:)), for: [.touchDragInside, .touchDragOutside])
            b.addTarget(self, action: #selector(repeatingUp), for: [.touchUpInside, .touchUpOutside])
            b.addTarget(self, action: #selector(repeatingCancelled), for: .touchCancel)
        } else {
            b.addTarget(self, action: #selector(keyTapped(_:)), for: .touchUpInside)
        }
        return b
    }

    @objc private func keyTapped(_ sender: UIButton) {
        let code = UInt16(sender.tag)
        onKeyDown?(code)
        onKeyUp?(code)
    }

    @objc private func repeatingDown(_ sender: UIButton, event: UIEvent) {
        stopRepeating()
        let code = UInt16(sender.tag)
        let start = event.touches(for: sender)?.first?.location(in: self) ?? .zero
        touched = (code: code, start: start, since: ProcessInfo.processInfo.systemUptime)
        schedule(after: code == VirtualKey.delete ? Self.carefulDelay : Self.pressDelay, #selector(pressTouched))
    }

    @objc private func repeatingMoved(_ sender: UIButton, event: UIEvent) {
        guard let touched, let p = event.touches(for: sender)?.first?.location(in: self),
              distance(touched.start, p) >= Self.swipeSlop else { return }
        let waited = ProcessInfo.processInfo.systemUptime - touched.since
        schedule(after: max(Self.carefulDelay - waited, 0.001), #selector(pressTouched))
    }

    @objc private func repeatingUp() {
        // A tap shorter than the delay.
        pressTouched()
        stopRepeating()
    }

    @objc private func repeatingCancelled() {
        stopRepeating()
    }

    @objc private func pressTouched() {
        guard let code = touched?.code else { return }
        touched = nil
        held = code
        onKeyDown?(code)
        schedule(after: 0.4, #selector(repeatFired(_:)))
    }

    private func schedule(after interval: TimeInterval, _ action: Selector, repeats: Bool = false) {
        repeatTimer?.invalidate()
        let t = Timer(timeInterval: interval, target: self, selector: action, userInfo: nil, repeats: repeats)
        RunLoop.main.add(t, forMode: .common)
        repeatTimer = t
    }

    /// Repeated key-down without key-up is what a real keyboard sends while a key is held.
    @objc private func repeatFired(_ timer: Timer) {
        guard let code = held else { return }
        onKeyDown?(code)
        if timer.timeInterval == 0 {
            schedule(after: 0.045, #selector(repeatFired(_:)), repeats: true)
        }
    }

    @objc private func modifierTapped(_ sender: UIButton) {
        if let modifier = ModifierKey(rawValue: sender.tag) { onModifier?(modifier) }
    }

    @objc private func hideTapped() {
        onHide?()
    }
}
