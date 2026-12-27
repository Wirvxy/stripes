import SwiftUI
import UIKit

/// Pairing: scan the code from the PC screen, or paste it.
struct AddPCView: View {
    let onAdded: (PairedPC) -> Void

    @EnvironmentObject private var store: PCStore
    @Environment(\.dismiss) private var dismiss
    @State private var pasted = ""
    @State private var problem: String?
    @State private var camera: CameraProblem?
    @State private var replacement: (pc: PairedPC, code: PairingCode)?

    init(onAdded: @escaping (PairedPC) -> Void) {
        self.onAdded = onAdded
    }

    var body: some View {
        NavigationStack {
            Form {
                Section {
                    scanner
                } header: {
                    Text("Scan")
                } footer: {
                    Text("Start Stripes on your PC and point the camera at the code. To see the code again, click Show pairing code there.")
                }

                // Here and not at the end, where a small screen or the keyboard hides it.
                if let problem {
                    Section {
                        Label(problem, systemImage: "exclamationmark.triangle.fill")
                            .foregroundStyle(.red)
                            .accessibilityIdentifier("pairingProblem")
                    }
                }

                Section {
                    TextField("PCR1:…", text: $pasted, axis: .vertical)
                        .lineLimit(1...5)
                        .font(.body.monospaced())
                        .textInputAutocapitalization(.never)
                        .autocorrectionDisabled()
                        .accessibilityLabel("Pairing code")
                        .accessibilityIdentifier("pasteField")
                    PasteButton(payloadType: String.self) { strings in
                        let text = strings.first ?? ""
                        Task { @MainActor in
                            pasted = text
                            add(text)
                        }
                    }
                    Button("Add this PC") { add(pasted) }
                        .disabled(pasted.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                        .accessibilityIdentifier("addCodeButton")
                } header: {
                    Text("Or paste the code")
                } footer: {
                    Text("Anyone who has this code can control your PC. Don't share it.")
                }
            }
            .navigationTitle("Add a PC")
            .navigationBarTitleDisplayMode(.inline)
            .alert("Replace the saved pairing?", isPresented: Binding(
                get: { replacement != nil }, set: { if !$0 { replacement = nil } }
            ), presenting: replacement) { match in
                Button("Replace pairing", role: .destructive) { save(match.code, replacing: match.pc.id) }
                Button("Add as a separate PC") { save(match.code) }
                Button("Cancel", role: .cancel) {}
            } message: { match in
                Text("This looks like \(match.pc.name), but the code is different. Replace it only if you changed the code on that PC.")
            }
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Cancel") { dismiss() }
                }
            }
        }
    }

    @ViewBuilder private var scanner: some View {
        switch camera {
        case .none:
            QRScannerView(onCode: { add($0) }, onProblem: { camera = $0 })
                .frame(height: 260)
                .listRowInsets(EdgeInsets())
        case .some(.refused):
            VStack(alignment: .leading, spacing: 8) {
                Label("Camera access is off", systemImage: "video.slash")
                    .font(.headline)
                Text("Allow the camera for Stripes in Settings, or paste the code below.")
                Button("Open Settings") { openAppSettings() }
            }
        case .some(.unavailable):
            Label("No camera here. Paste the code instead.", systemImage: "video.slash")
        }
    }

    private func add(_ text: String) {
        guard replacement == nil else { return }
        do {
            let code = try PairingCode.parse(text)
            if let pc = store.possibleReplacement(for: code) {
                replacement = (pc, code)
            } else {
                save(code)
            }
        } catch {
            showProblem(error.localizedDescription)
        }
    }

    private func save(_ code: PairingCode, replacing id: UUID? = nil) {
        do {
            let pc = try store.add(code, replacing: id)
            problem = nil
            UINotificationFeedbackGenerator().notificationOccurred(.success)
            onAdded(pc)
            dismiss()
        } catch {
            showProblem("The PC could not be saved. \(error.localizedDescription)")
        }
    }

    private func showProblem(_ message: String) {
        problem = message
        UINotificationFeedbackGenerator().notificationOccurred(.error)
        UIAccessibility.post(notification: .announcement, argument: message)
    }
}

@MainActor
func openAppSettings() {
    if let url = URL(string: UIApplication.openSettingsURLString) {
        UIApplication.shared.open(url)
    }
}
