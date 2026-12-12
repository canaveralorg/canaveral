import Foundation
import Observation

@MainActor
@Observable
final class InstallModel {
    private var installer: USBInstaller?
    private(set) var progress = InstallProgress()
    private(set) var revision = UUID()
    private(set) var connectionIssue: InstallerError?
    private(set) var stopped = false

    var paired: Bool { installer != nil }

    var canReset: Bool {
        stopped || progress.status?.state.terminal == true || progress.canLeaveUnacknowledgedRequest ||
            (progress.request == nil && (progress.status == nil || progress.canChooseDisk))
    }

    func pair(_ pairing: Pairing) {
        guard installer == nil else { return }
        installer = USBInstaller(pairing: pairing)
        revision = UUID()
    }

    func reset() {
        guard canReset else { return }
        installer = nil
        progress = InstallProgress()
        connectionIssue = nil
        stopped = false
        revision = UUID()
    }

    func select(_ diskID: String?) {
        progress.select(diskID)
    }

    func requestInstall() {
        guard !stopped, connectionIssue == nil, progress.queueInstall() else { return }
        revision = UUID()
    }

    func run(revision: UUID) async {
        guard current(revision), !stopped, progress.status?.state.terminal != true,
              let installer else { return }

        if let disk = progress.takeInstallRequest() {
            let accepted = (try? await installer.requestInstall(on: disk)) == true
            guard current(revision) else { return }
            if accepted {
                progress.acknowledgeInstall()
            }
        }

        while current(revision) {
            do {
                let status = try await installer.status()
                guard current(revision) else { return }
                try progress.receive(status)
                connectionIssue = nil
                if status.state.terminal { return }
            } catch {
                guard current(revision) else { return }
                let issue = error as? InstallerError ?? .invalidStatus
                connectionIssue = issue
                if issue != .unavailable {
                    stopped = true
                    return
                }
            }
            // A cancellation from the hosting view is checked before the next request.
            try? await Task.sleep(for: .seconds(2))
        }
    }

    private func current(_ revision: UUID) -> Bool {
        self.revision == revision && !Task.isCancelled
    }
}
