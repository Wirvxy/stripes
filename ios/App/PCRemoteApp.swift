import SwiftUI

@main
struct PCRemoteApp: App {
    @StateObject private var store = PCStore()
    @StateObject private var prefs = Preferences()

    var body: some Scene {
        WindowGroup {
            HomeView()
                .environmentObject(store)
                .environmentObject(prefs)
        }
    }
}
