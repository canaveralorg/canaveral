import SwiftUI

/// Pairs with a booted Canaveral USB installer and follows its installation status.
public struct ManageInstallationView: View {
    private enum PairingMethod: Hashable { case manual, link }

    @State private var model = InstallModel()
    @State private var method: PairingMethod = .manual
    @State private var address = ""
    @State private var code = ""
    @State private var link = ""
    @State private var pairingIssue: PairingError?

    public init() {}

    public var body: some View {
        let revision = model.revision
        Form {
            if model.paired {
                installation
            } else {
                pairing
            }
        }
        .formStyle(.grouped)
        .navigationTitle("Manage installation")
        .onOpenURL { url in
            guard url.scheme?.lowercased() == "canaveral", url.host?.lowercased() == "usb" else {
                return
            }
            pair { try Pairing(link: url.absoluteString) }
        }
        .task(id: revision) { await model.run(revision: revision) }
    }

    private var pairing: some View {
        Section("Pair with the USB installer") {
            Text("Boot the target from the Canaveral USB drive. Scan its QR code or enter the details shown on its console.")
            Picker("Pairing method", selection: $method) {
                Text("Address and code").tag(PairingMethod.manual)
                Text("Pairing link").tag(PairingMethod.link)
            }
            if method == .manual {
                TextField("Private IPv4 address", text: $address, prompt: Text("192.168.1.20:9443"))
                    .autocorrectionDisabled()
                    #if os(iOS)
                    .textInputAutocapitalization(.never)
                    .keyboardType(.numbersAndPunctuation)
                    #endif
                SecureField("Pairing code", text: $code)
            } else {
                SecureField("Pairing link", text: $link)
            }
            if let pairingIssue {
                Text(pairingIssue.localizedDescription)
            }
            Button("Pair installer") {
                pair {
                    switch method {
                    case .manual: try Pairing(address: address, code: code)
                    case .link: try Pairing(link: link)
                    }
                }
            }
            .disabled(method == .manual ? address.isEmpty || code.isEmpty : link.isEmpty)
        }
    }

    private var installation: some View {
        Section("Installer status") {
            if !model.stopped {
                Text(statusMessage)
                if let disk = model.progress.request?.disk ?? model.progress.status?.disk {
                    LabeledContent("Disk ID", value: disk)
                }
            }
            if let issue = model.connectionIssue {
                Text(issue.localizedDescription)
            }
            if model.progress.canChooseDisk, !model.stopped, let status = model.progress.status {
                diskChoice(status.disks)
            }
            if model.canReset {
                Button(model.progress.canLeaveUnacknowledgedRequest ? "Disconnect and pair again" : "Change installer") {
                    model.reset()
                }
            }
        }
    }

    @ViewBuilder
    private func diskChoice(_ disks: [InstallerStatus.Disk]) -> some View {
        if disks.isEmpty {
            Text("The installer found no available disks.")
        } else {
            Picker("Installation disk", selection: Binding(
                get: { model.progress.selection?.id },
                set: { model.select($0) }
            )) {
                Text("Choose a disk").tag(nil as String?)
                ForEach(disks) { disk in
                    Text(verbatim: "\(disk.model) · \(disk.serial) · \(disk.bytes.formatted()) bytes · \(disk.id)")
                        .tag(Optional(disk.id))
                }
            }
            Text("Confirming on the target will erase the selected disk.")
            Button("Request installation") { model.requestInstall() }
                .disabled(model.progress.selection == nil || model.connectionIssue != nil)
        }
    }

    private var statusMessage: LocalizedStringKey {
        switch model.progress.status?.state {
        case nil:
            "Connecting to the installer…"
        case .ready:
            switch model.progress.request {
            case nil: "Ready to install."
            case .queued: "Requesting installation…"
            case .uncertain: "Check the target console. If no request arrived, disconnect and pair again. Disconnecting won’t cancel an installation."
            case .accepted: "Request accepted. Check the target console for the confirmation prompt."
            }
        case .confirm:
            "Confirm the disk erase and installation on the target machine’s local console."
        case .writing:
            "Writing Canaveral to disk. Leave the target powered on."
        case .complete:
            "Disk verified. Power off, remove the USB drive and boot the installed disk."
        case .failed:
            "Installation failed. Check the target console for details."
        case .cancelled:
            "Installation cancelled."
        }
    }

    private func pair(_ parse: () throws -> Pairing) {
        guard !model.paired else { return }
        defer {
            code = ""
            link = ""
        }
        do {
            model.pair(try parse())
            pairingIssue = nil
        } catch {
            pairingIssue = error as? PairingError ?? .invalidLink
        }
    }
}
