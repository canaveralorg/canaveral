import Foundation
#if os(macOS)
import Darwin

public enum NativeLeaseClock {
    /// Continuous Mach time includes system sleep, unlike awake-only uptime.
    public static func now() -> Double {
        var scale = mach_timebase_info_data_t()
        mach_timebase_info(&scale)
        return Double(mach_continuous_time()) * Double(scale.numer) / Double(scale.denom) / 1_000_000_000
    }
}
#endif
