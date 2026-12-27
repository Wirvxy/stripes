import SwiftUI

/// Everything needed to open a session. Holds the key only while the session is open.
struct SessionTarget: Identifiable {
    let id: UUID
    let name: String
    let port: UInt16
    let key: Data
    let addresses: [String]
    /// Started by the UI tests: keeps the controls and statistics on screen.
    var isTest = false
}

struct HomeView: View {
    @EnvironmentObject private var store: PCStore
    @EnvironmentObject private var prefs: Preferences

    @State private var active: SessionTarget?
    @State private var adding = false
    @State private var justAdded: PairedPC?
    @State private var showSettings = false
    @State private var renaming: PairedPC?
    @State private var newName = ""
    @State private var deleting: PairedPC?
    @State private var missingKey: PairedPC?
    #if DEBUG
    @State private var usedLaunchCode = false
    #endif

    init() {}

    var body: some View {
        NavigationStack {
            Group {
                if store.pcs.isEmpty {
                    emptyState
                } else {
                    list
                }
            }
            .navigationTitle("Stripes")
            .toolbar {
                ToolbarItem(placement: .navigationBarLeading) {
                    Button { showSettings = true } label: {
                        Label("Settings", systemImage: "gearshape")
                    }
                }
                ToolbarItem(placement: .navigationBarTrailing) {
                    Button { adding = true } label: {
                        Label("Add a PC", systemImage: "plus")
                    }
                    .accessibilityIdentifier("addButton")
                }
            }
        }
        .sheet(isPresented: $adding, onDismiss: {
            // Connect straight away once the pairing sheet is gone.
            if let pc = justAdded {
                justAdded = nil
                open(pc)
            }
        }) {
            AddPCView { justAdded = $0 }
                .environmentObject(store)
        }
        .sheet(isPresented: $showSettings) {
            SettingsView()
                .environmentObject(prefs)
        }
        .fullScreenCover(item: $active) { target in
            SessionScreen(target: target)
                .environmentObject(prefs)
        }
        .alert("Rename PC", isPresented: isPresented($renaming), presenting: renaming) { pc in
            TextField("Name", text: $newName)
            Button("Cancel", role: .cancel) {}
            Button("Rename") {
                let name = newName.trimmingCharacters(in: .whitespacesAndNewlines)
                if !name.isEmpty { store.rename(pc.id, to: name) }
            }
        }
        .confirmationDialog("Remove this PC?", isPresented: isPresented($deleting), titleVisibility: .visible, presenting: deleting) { pc in
            Button("Remove \(pc.name)", role: .destructive) { store.remove(pc.id) }
        } message: { _ in
            Text("You need the code from the PC to add it again.")
        }
        .alert("Pair this PC again", isPresented: isPresented($missingKey), presenting: missingKey) { pc in
            Button("Remove \(pc.name)", role: .destructive) { store.remove(pc.id) }
            Button("Cancel", role: .cancel) {}
        } message: { _ in
            Text("Its key is not on this iPhone, which happens after restoring a backup. Remove it and scan the code again.")
        }
        .onAppear { openLaunchCode() }
    }

    private var emptyState: some View {
        ScrollView {
            VStack(spacing: 16) {
                Image(systemName: "desktopcomputer")
                    .font(.system(size: 56))
                    .foregroundStyle(.tint)
                    .accessibilityHidden(true)
                Text("Add your PC")
                    .font(.title2.bold())
                    .accessibilityAddTraits(.isHeader)
                Text("Start Stripes on your Windows PC. It shows a code. Scan that code here to connect.")
                    .foregroundStyle(.secondary)
                    .multilineTextAlignment(.center)
                Button { adding = true } label: {
                    Label("Scan the code", systemImage: "qrcode.viewfinder")
                        .padding(.horizontal, 8)
                }
                .buttonStyle(.borderedProminent)
                .controlSize(.large)
            }
            .padding(32)
            .frame(maxWidth: 480)
            .frame(maxWidth: .infinity)
        }
    }

    private var list: some View {
        List(store.pcs) { pc in
            Button { open(pc) } label: {
                HStack {
                    Label(pc.name, systemImage: "desktopcomputer")
                        .foregroundStyle(.primary)
                    Spacer()
                    Image(systemName: "chevron.forward")
                        .font(.footnote.bold())
                        .foregroundStyle(.tertiary)
                        .accessibilityHidden(true)
                }
            }
            .accessibilityHint("Connects to this PC")
            .swipeActions(edge: .trailing, allowsFullSwipe: false) {
                Button("Remove") { deleting = pc }.tint(.red)
                Button("Rename") { rename(pc) }.tint(.blue)
            }
            .contextMenu {
                Button { rename(pc) } label: { Label("Rename", systemImage: "pencil") }
                Button(role: .destructive) { deleting = pc } label: { Label("Remove", systemImage: "trash") }
            }
        }
    }

    private func rename(_ pc: PairedPC) {
        newName = pc.name
        renaming = pc
    }

    private func open(_ pc: PairedPC) {
        guard let key = store.key(for: pc.id) else {
            missingKey = pc
            return
        }
        active = SessionTarget(id: pc.id, name: pc.name, port: pc.port, key: key, addresses: pc.addresses)
    }

    private func openLaunchCode() {
        #if DEBUG
        guard !usedLaunchCode else { return }
        usedLaunchCode = true
        guard let text = ProcessInfo.processInfo.environment["PCR_PAIR"],
              let code = try? PairingCode.parse(text) else { return }
        active = SessionTarget(id: UUID(), name: code.name, port: code.port, key: code.key, addresses: code.addresses, isTest: true)
        #endif
    }
}

/// A Bool binding for alerts that are driven by an optional value.
@MainActor
private func isPresented<T>(_ value: Binding<T?>) -> Binding<Bool> {
    Binding(get: { value.wrappedValue != nil }, set: { if !$0 { value.wrappedValue = nil } })
}
