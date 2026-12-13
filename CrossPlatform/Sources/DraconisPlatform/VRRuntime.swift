import DraconisCore
import Foundation

/// The OpenXR runtimes Draconis can start and wait for before a VR launch.
public enum VRRuntimeID: String, Codable, CaseIterable, Sendable {
    case steamVR = "steamvr", wivrn, monado

    public var name: String {
        switch self {
        case .steamVR: return "SteamVR"
        case .wivrn: return "WiVRn"
        case .monado: return "Monado"
        }
    }
}

/// Settings → VR runtime. `automatic` picks from what's installed.
public enum VRRuntimePreference: String, Codable, CaseIterable, Sendable {
    case automatic, steamVR = "steamvr", wivrn, monado

    public var runtime: VRRuntimeID? { VRRuntimeID(rawValue: rawValue) }
}

public enum VRRuntimeState: String, Codable, Sendable {
    case notInstalled, stopped, waitingForHeadset, ready
}

public enum GPUVendor: String, Sendable {
    case nvidia, amd, intel, other

    /// From PCI vendor IDs (`/sys/class/drm/card*/device/vendor`); any NVIDIA card counts.
    public static func from(vendorIDs: [String]) -> GPUVendor {
        let ids = Set(vendorIDs.map { $0.trimmingCharacters(in: .whitespacesAndNewlines).lowercased() })
        if ids.contains("0x10de") { return .nvidia }
        if ids.contains("0x1002") { return .amd }
        if ids.contains("0x8086") { return .intel }
        return .other
    }

    public static func detect() -> GPUVendor {
        #if os(Linux)
        let drm = URL(fileURLWithPath: "/sys/class/drm")
        let cards = (try? FileManager.default.contentsOfDirectory(atPath: drm.path))?.filter { $0.hasPrefix("card") && !$0.contains("-") } ?? []
        return from(vendorIDs: cards.compactMap { try? String(contentsOf: drm.appendingPathComponent("\($0)/device/vendor"), encoding: .utf8) })
        #else
        return .other
        #endif
    }
}

public protocol VRRuntimeBackend: Sendable {
    var id: VRRuntimeID { get }
    func isInstalled() -> Bool
    func state() async -> VRRuntimeState
    func start() async throws
    /// Automatic mode picks the installed backend with the highest score.
    func score(gpu: GPUVendor) -> Int
}

/// Which runtime a VR launch uses, and why (one line for the VR card).
public struct VRRuntimeChoice: Equatable, Sendable {
    public var runtime: VRRuntimeID
    public var reason: String
    /// WiVRn on an NVIDIA GPU: shown more prominently.
    public var recommended: Bool
}

public enum VRRuntimes {
    /// A manual preference always wins; `active_runtime.json` only breaks ties in automatic mode.
    public static func choose(preference: VRRuntimePreference, installed: Set<VRRuntimeID>, gpu: GPUVendor,
                              activeHint: VRRuntimeID? = nil) -> VRRuntimeChoice? {
        if let runtime = preference.runtime {
            return VRRuntimeChoice(runtime: runtime, reason: "\(runtime.name), chosen in Settings.", recommended: false)
        }
        let scored = installed.map { ($0, score($0, gpu: gpu) + ($0 == activeHint ? 1 : 0)) }
        guard let best = scored.max(by: { $0.1 < $1.1 })?.0 else { return nil }
        let reason: String
        switch best {
        case .wivrn where gpu == .nvidia:
            reason = "WiVRn, recommended with NVIDIA: it reprojects on the headset, where SteamVR's reprojection struggles on Linux."
        case .wivrn:
            reason = "WiVRn, because it's installed: it streams to the headset without SteamVR."
        case .steamVR:
            reason = "SteamVR, because WiVRn isn't installed. Meta Quest: connect with Steam Link."
        case .monado:
            reason = "Monado, the runtime that's installed."
        }
        return VRRuntimeChoice(runtime: best, reason: reason, recommended: best == .wivrn && gpu == .nvidia)
    }

    static func score(_ id: VRRuntimeID, gpu: GPUVendor) -> Int {
        switch id {
        case .wivrn: return gpu == .nvidia ? 100 : 90
        case .steamVR: return 50
        case .monado: return 20
        }
    }

    /// The system's active OpenXR runtime, read from `active_runtime.json` (Linux) or the registry (Windows).
    public static func activeOpenXR() -> String? {
        #if os(Windows)
        return WindowsRegistry.string(.localMachine, #"SOFTWARE\Khronos\OpenXR\1"#, "ActiveRuntime")
            .flatMap { runtimeName(URL(fileURLWithPath: $0)) }
        #else
        let config = ProcessInfo.processInfo.environment["XDG_CONFIG_HOME"].map { URL(fileURLWithPath: $0) }
            ?? CorePaths.home.appendingPathComponent(".config")
        return [config.appendingPathComponent("openxr/1/active_runtime.json"), URL(fileURLWithPath: "/etc/xdg/openxr/1/active_runtime.json")]
            .first { FileManager.default.fileExists(atPath: $0.path) }
            .flatMap(runtimeName)
        #endif
    }

    public static func hint(_ activeOpenXR: String?) -> VRRuntimeID? {
        guard let name = activeOpenXR?.lowercased() else { return nil }
        return VRRuntimeID.allCases.first { name.contains($0.rawValue) }
    }

    static func runtimeName(_ json: URL) -> String? {
        guard let data = try? Data(contentsOf: json),
              let object = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
              let runtime = object["runtime"] as? [String: Any] else { return nil }
        if let name = runtime["name"] as? String, !name.isEmpty { return name }
        let library = (runtime["library_path"] as? String ?? "").lowercased()
        if library.contains("steamvr") || library.contains("vrclient") { return "SteamVR" }
        if library.contains("wivrn") { return "WiVRn" }
        if library.contains("monado") { return "Monado" }
        if library.contains("oculus") { return "Meta Quest Link" }
        if library.contains("virtualdesktop") { return "Virtual Desktop" }
        return json.deletingPathExtension().lastPathComponent
    }
}

// MARK: - SteamVR

public struct SteamVRBackend: VRRuntimeBackend {
    public static let appID = "250820"
    public let id = VRRuntimeID.steamVR
    let steam: SteamInstall?

    public init(steam: SteamInstall?) { self.steam = steam }

    public func isInstalled() -> Bool {
        steam?.libraries().contains {
            FileManager.default.fileExists(atPath: $0.appendingPathComponent("steamapps/appmanifest_\(Self.appID).acf").path)
        } ?? false
    }

    public func isRunning() -> Bool {
        #if os(Windows)
        let out = (try? Spawner.capture(#"C:\Windows\System32\tasklist.exe"#, ["/FI", "IMAGENAME eq vrserver.exe", "/NH"])) ?? ""
        return out.localizedCaseInsensitiveContains("vrserver.exe")
        #else
        return HostProcesses.anyCommandLine(containing: ["vrserver", "vrcompositor"])
        #endif
    }

    public func state() async -> VRRuntimeState {
        if isRunning() { return .ready }
        return isInstalled() ? .stopped : .notInstalled
    }

    public func start() async throws {
        guard let steam else { throw LaunchFailureMessage("Steam isn't installed, so SteamVR can't start.") }
        #if os(Windows)
        try Spawner.launch(steam.root.appendingPathComponent("steam.exe").path, ["steam://run/\(Self.appID)"])
        #else
        guard let command = LaunchPlanner.steamCommand(kind: steam.kind.rawValue) else { throw LaunchPlanner.PlanError.noSteam }
        try Spawner.launch(command[0], Array(command.dropFirst()) + ["steam://run/\(Self.appID)"])
        #endif
    }

    public func score(gpu: GPUVendor) -> Int { VRRuntimes.score(id, gpu: gpu) }
}

// MARK: - WiVRn

/// WiVRn's server on the session bus (v26.9+): `io.github.wivrn.Server`.
public enum WiVRnBus {
    public static let name = "io.github.wivrn.Server", path = "/io/github/wivrn/Server"
    public static let flatpakID = "io.github.wivrn.wivrn"

    static func arguments(_ property: String) -> [String] {
        ["--user", "--timeout=2", "get-property", name, path, name, property]
    }

    /// `busctl get-property` prints `b true`; anything else is no answer.
    public static func parseBool(_ output: String) -> Bool? {
        switch output.trimmingCharacters(in: .whitespacesAndNewlines) {
        case "b true": return true
        case "b false": return false
        default: return nil
        }
    }

    /// `s "…"` with busctl's C escapes.
    public static func parseString(_ output: String) -> String? {
        let text = output.trimmingCharacters(in: .whitespacesAndNewlines)
        guard text.hasPrefix("s \""), text.hasSuffix("\""), text.count >= 4 else { return nil }
        var result = "", escaped = false
        for c in text.dropFirst(3).dropLast() {
            if escaped { result.append(c); escaped = false } else if c == "\\" { escaped = true } else { result.append(c) }
        }
        return result
    }

    /// The `KEY=VALUE` pairs of WiVRn's `SteamCommand`, nothing else: keys
    /// `[A-Z_][A-Z0-9_]*`, values of path-like characters. Quotes, `$`,
    /// `;`, backticks and the like drop the pair, and so do variables that
    /// would run code (`LD_*`, `BASH_ENV`…). The wrapper applies the same
    /// rules (`draconis-steam-launch --wivrn-env`).
    public static func steamEnvironment(_ command: String) -> [(key: String, value: String)] {
        let safeValue = CharacterSet(charactersIn: "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789_./:,+@%=-")
        return command.split(whereSeparator: \.isWhitespace).compactMap { part in
            let token = String(part)
            guard let eq = token.firstIndex(of: "=") else { return nil }
            let key = String(token[..<eq]), value = String(token[token.index(after: eq)...])
            guard let first = key.unicodeScalars.first, first == "_" || ("A"..."Z").contains(first),
                  key.unicodeScalars.allSatisfy({ $0 == "_" || ("A"..."Z").contains($0) || ("0"..."9").contains($0) }),
                  value.unicodeScalars.allSatisfy(safeValue.contains),
                  !key.hasPrefix("LD_"), !["BASH_ENV", "ENV", "PATH", "HOME", "SHELL", "IFS", "PS4"].contains(key) else { return nil }
            return (key, value)
        }
    }

    static func get(_ property: String) async -> String? {
        guard let busctl = Executables.find("busctl"),
              let result = try? await Spawner.output(busctl.path, arguments(property)), result.status == 0 else { return nil }
        return result.output
    }

    public static func headsetConnected() async -> Bool? { await get("HeadsetConnected").flatMap(parseBool) }
    public static func steamCommand() async -> String? { await get("SteamCommand").flatMap(parseString) }
}

public struct WiVRnBackend: VRRuntimeBackend {
    public let id = VRRuntimeID.wivrn
    public init() {}

    static func userUnit(_ name: String) -> Bool {
        let config = ProcessInfo.processInfo.environment["XDG_CONFIG_HOME"].map { URL(fileURLWithPath: $0) }
            ?? CorePaths.home.appendingPathComponent(".config")
        let dirs = [config.appendingPathComponent("systemd/user").path, "/etc/systemd/user", "/usr/lib/systemd/user",
                    "/usr/local/lib/systemd/user", "/lib/systemd/user"]
        return dirs.contains { FileManager.default.fileExists(atPath: "\($0)/\(name).service") }
            || (Spawner.inFlatpak && Executables.find("systemctl") != nil && hostUnitExists(name))
    }

    static func hostUnitExists(_ name: String) -> Bool {
        let out = (try? Spawner.capture("/usr/bin/flatpak-spawn", ["--host", "systemctl", "--user", "cat", "\(name).service"])) ?? ""
        return !out.isEmpty
    }

    static func flatpakInstalled(_ app: String) -> Bool {
        let home = CorePaths.home
        return [home.appendingPathComponent(".local/share/flatpak/app/\(app)").path, "/var/lib/flatpak/app/\(app)"]
            .contains { FileManager.default.fileExists(atPath: $0) }
    }

    var native: Bool { Executables.find("wivrn-server") != nil }

    public func isInstalled() -> Bool { native || Self.flatpakInstalled(WiVRnBus.flatpakID) }

    /// Ready only with a headset connected; a server on the bus without one is waiting.
    public func state() async -> VRRuntimeState {
        switch await WiVRnBus.headsetConnected() {
        case true?: return .ready
        case false?: return .waitingForHeadset
        case nil: return isInstalled() ? .stopped : .notInstalled
        }
    }

    /// The user unit for native installs; the Flatpak's dashboard starts its own server.
    public func start() async throws {
        if native, Self.userUnit("wivrn"), let systemctl = Executables.find("systemctl") {
            try await Spawner.run(systemctl.path, ["--user", "start", "wivrn"])
        } else if Self.flatpakInstalled(WiVRnBus.flatpakID), let flatpak = Executables.find("flatpak") {
            try Spawner.launch(flatpak.path, ["run", WiVRnBus.flatpakID])
        } else if let dashboard = Executables.find("wivrn-dashboard") {
            try Spawner.launch(dashboard.path, [])
        } else if let server = Executables.find("wivrn-server") {
            try Spawner.launch(server.path, [])
        } else {
            throw LaunchFailureMessage("WiVRn isn't installed. Install it (wivrn.github.io), or pick another VR runtime in Settings.")
        }
    }

    public func score(gpu: GPUVendor) -> Int { VRRuntimes.score(id, gpu: gpu) }
}

// MARK: - Monado

public struct MonadoBackend: VRRuntimeBackend {
    public let id = VRRuntimeID.monado
    public init() {}

    public func isInstalled() -> Bool { Executables.find("monado-service") != nil || WiVRnBackend.userUnit("monado") }

    public func state() async -> VRRuntimeState {
        if HostProcesses.named("monado-service") { return .ready }
        return isInstalled() ? .stopped : .notInstalled
    }

    public func start() async throws {
        guard WiVRnBackend.userUnit("monado"), let systemctl = Executables.find("systemctl") else {
            throw LaunchFailureMessage("Monado isn't running. Start monado-service, then launch again.")
        }
        try await Spawner.run(systemctl.path, ["--user", "start", "monado"])
    }

    public func score(gpu: GPUVendor) -> Int { VRRuntimes.score(id, gpu: gpu) }
}
