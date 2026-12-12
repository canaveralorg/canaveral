struct InstallerStatus: Decodable, Equatable, Sendable {
    enum State: String, Decodable, Sendable {
        case ready, confirm, writing, complete, failed, cancelled

        var terminal: Bool {
            switch self {
            case .complete, .failed, .cancelled: true
            case .ready, .confirm, .writing: false
            }
        }
    }

    struct Disk: Decodable, Equatable, Identifiable, Sendable {
        let id: String
        let model: String
        let serial: String
        let bytes: UInt64
    }

    let state: State
    let disks: [Disk]
    let disk: String?
}

struct InstallProgress {
    enum Request: Equatable {
        case queued(String)
        case uncertain(String)
        case accepted(String)

        var disk: String {
            switch self {
            case let .queued(disk), let .uncertain(disk), let .accepted(disk): disk
            }
        }
    }

    private(set) var status: InstallerStatus?
    private(set) var selection: InstallerStatus.Disk?
    private(set) var request: Request?

    var canChooseDisk: Bool { status?.state == .ready && request == nil }

    var canLeaveUnacknowledgedRequest: Bool {
        guard case .uncertain = request else { return false }
        return status?.state == .ready
    }

    mutating func receive(_ status: InstallerStatus) throws {
        if status.state != .ready, let request,
           !Self.sameID(status.disk, request.disk) {
            throw InstallerError.differentDisk
        }
        self.status = status
        if let selection, !canChooseDisk || !status.disks.contains(where: {
            Self.sameID($0.id, selection.id) && $0 == selection
        }) {
            self.selection = nil
        }
    }

    mutating func select(_ diskID: String?) {
        selection = canChooseDisk ? status?.disks.first { Self.sameID(diskID, $0.id) } : nil
    }

    mutating func queueInstall() -> Bool {
        guard canChooseDisk, let selection else { return false }
        request = .queued(selection.id)
        self.selection = nil
        return true
    }

    mutating func takeInstallRequest() -> String? {
        guard case let .queued(disk) = request else { return nil }
        // Only a status fetched after this POST may allow pairing again.
        status = nil
        request = .uncertain(disk)
        return disk
    }

    mutating func acknowledgeInstall() {
        guard case let .uncertain(disk) = request else { return }
        request = .accepted(disk)
    }

    private static func sameID(_ lhs: String?, _ rhs: String) -> Bool {
        lhs?.utf8.elementsEqual(rhs.utf8) == true
    }
}
