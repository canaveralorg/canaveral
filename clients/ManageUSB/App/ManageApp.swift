import ManageUSB
import SwiftUI

@main
struct ManageApp: App {
    var body: some Scene {
        WindowGroup {
            NavigationStack {
                ManageInstallationView()
            }
            #if os(macOS)
            .frame(minWidth: 480, minHeight: 420)
            #endif
        }
    }
}
