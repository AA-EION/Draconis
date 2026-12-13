import Foundation

/// Release versions in SemVer order: `0.14.3 < 0.15.0-dev.2 < 0.15.0-dev.10 < 0.15.0`.
public enum AppVersion {
    public static func isNewer(_ candidate: String, than current: String) -> Bool {
        compare(candidate, current) == .orderedDescending
    }

    public static func compare(_ a: String, _ b: String) -> ComparisonResult {
        let (coreA, preA) = split(a), (coreB, preB) = split(b)
        for i in 0..<max(coreA.count, coreB.count) {
            let x = i < coreA.count ? coreA[i] : 0, y = i < coreB.count ? coreB[i] : 0
            if x != y { return x < y ? .orderedAscending : .orderedDescending }
        }
        switch (preA, preB) {
        case (nil, nil): return .orderedSame
        case (nil, _): return .orderedDescending
        case (_, nil): return .orderedAscending
        case let (pa?, pb?):
            for (x, y) in zip(pa, pb) where x != y {
                switch (Int(x), Int(y)) {
                case let (m?, n?): return m < n ? .orderedAscending : .orderedDescending
                case (_?, nil): return .orderedAscending
                case (nil, _?): return .orderedDescending
                case (nil, nil): return x < y ? .orderedAscending : .orderedDescending
                }
            }
            return pa.count == pb.count ? .orderedSame : (pa.count < pb.count ? .orderedAscending : .orderedDescending)
        }
    }

    static func split(_ version: String) -> ([Int], [String]?) {
        let trimmed = version.hasPrefix("v") ? String(version.dropFirst()) : version
        let parts = trimmed.split(separator: "-", maxSplits: 1).map(String.init)
        let core = (parts.first ?? "").split(separator: ".").map { Int($0) ?? 0 }
        return (core, parts.count > 1 ? parts[1].split(separator: ".").map(String.init) : nil)
    }
}
