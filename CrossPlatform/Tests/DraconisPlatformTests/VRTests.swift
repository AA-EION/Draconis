import DraconisCore
import Foundation
import Testing
@testable import DraconisPlatform

@Suite(.serialized) struct VRTests {
    @Test func automaticPicksWiVRnFirstAndRecommendsItOnNVIDIA() {
        let both: Set<VRRuntimeID> = [.wivrn, .steamVR]
        let nvidia = VRRuntimes.choose(preference: .automatic, installed: both, gpu: .nvidia)
        #expect(nvidia?.runtime == .wivrn && nvidia?.recommended == true)
        #expect(nvidia?.reason.contains("NVIDIA") == true)
        let amd = VRRuntimes.choose(preference: .automatic, installed: both, gpu: .amd)
        #expect(amd?.runtime == .wivrn && amd?.recommended == false)
        #expect(VRRuntimes.choose(preference: .automatic, installed: [.steamVR], gpu: .nvidia)?.runtime == .steamVR)
        #expect(VRRuntimes.choose(preference: .automatic, installed: [.steamVR, .monado], gpu: .amd)?.runtime == .steamVR)
        #expect(VRRuntimes.choose(preference: .automatic, installed: [.monado], gpu: .amd)?.runtime == .monado)
        #expect(VRRuntimes.choose(preference: .automatic, installed: [], gpu: .nvidia) == nil)
    }

    // WiVRn points active_runtime.json at itself only while a headset is connected.
    @Test func manualPreferenceWinsOverActiveRuntimeJSON() {
        #expect(VRRuntimes.choose(preference: .wivrn, installed: [.wivrn, .steamVR], gpu: .amd,
                                  activeHint: VRRuntimes.hint("SteamVR"))?.runtime == .wivrn)
        #expect(VRRuntimes.choose(preference: .steamVR, installed: [.wivrn, .steamVR], gpu: .nvidia,
                                  activeHint: VRRuntimes.hint("WiVRn"))?.runtime == .steamVR)
        #expect(VRRuntimes.choose(preference: .monado, installed: [], gpu: .amd)?.runtime == .monado)
        #expect(VRRuntimes.hint("SteamVR") == .steamVR)
        #expect(VRRuntimes.hint("Meta Quest Link") == nil)
    }

    @Test func gpuVendorFromPCIIDs() {
        #expect(GPUVendor.from(vendorIDs: ["0x8086\n", "0x10de\n"]) == .nvidia)
        #expect(GPUVendor.from(vendorIDs: ["0x1002\n"]) == .amd)
        #expect(GPUVendor.from(vendorIDs: []) == .other)
    }

    @Test func busctlOutput() {
        #expect(WiVRnBus.parseBool("b true\n") == true)
        #expect(WiVRnBus.parseBool("b false\n") == false)
        #expect(WiVRnBus.parseBool("Failed to get property HeadsetConnected on interface io.github.wivrn.Server: The name is not activatable") == nil)
        #expect(WiVRnBus.parseBool("") == nil)
        #expect(WiVRnBus.parseString("s \"VR_OVERRIDE=/run/host/usr/lib/xrizer %command%\"\n") == "VR_OVERRIDE=/run/host/usr/lib/xrizer %command%")
        #expect(WiVRnBus.parseString("s \"A=\\\"x\\\" %command%\"") == "A=\"x\" %command%")
        #expect(WiVRnBus.parseString("b true") == nil)
    }

    static let realCommand = "PRESSURE_VESSEL_IMPORT_OPENXR_1_RUNTIMES=1 VR_OVERRIDE=/run/host/usr/lib/xrizer PRESSURE_VESSEL_FILESYSTEMS_RW=/var/lib/flatpak/app/io.github.wivrn.wivrn %command%"
    static let maliciousCommand = "A=1;rm -rf ~ B=$(touch /tmp/draconis-pwned) C=\"x\" D=`id` E='y' LD_PRELOAD=/tmp/x.so BASH_ENV=/tmp/x lower=1 F=ok %command%"

    @Test func steamCommandKeepsOnlySafePairs() {
        #expect(WiVRnBus.steamEnvironment(Self.realCommand).map { "\($0.key)=\($0.value)" } == [
            "PRESSURE_VESSEL_IMPORT_OPENXR_1_RUNTIMES=1", "VR_OVERRIDE=/run/host/usr/lib/xrizer",
            "PRESSURE_VESSEL_FILESYSTEMS_RW=/var/lib/flatpak/app/io.github.wivrn.wivrn",
        ])
        #expect(WiVRnBus.steamEnvironment(Self.maliciousCommand).map { "\($0.key)=\($0.value)" } == ["F=ok"])
    }

    #if !os(Windows)
    // The launch wrapper parses SteamCommand itself; it must accept exactly what the Swift parser does.
    @Test func wrapperParsesSteamCommandTheSameWay() throws {
        let wrapper = URL(fileURLWithPath: #filePath).deletingLastPathComponent()
            .appendingPathComponent("../../Sources/DraconisEngine/Resources/draconis-steam-launch").standardized
        for command in [Self.realCommand, Self.maliciousCommand] {
            let process = Process()
            let pipe = Pipe()
            process.executableURL = URL(fileURLWithPath: "/bin/bash")
            process.arguments = [wrapper.path, "--wivrn-env", command]
            process.standardOutput = pipe
            try process.run()
            let out = String(decoding: pipe.fileHandleForReading.readDataToEndOfFile(), as: UTF8.self)
            process.waitUntilExit()
            #expect(out.split(separator: "\n").map(String.init) == WiVRnBus.steamEnvironment(command).map { "\($0.key)=\($0.value)" })
        }
        #expect(!FileManager.default.fileExists(atPath: "/tmp/draconis-pwned"))
    }
    #endif

    @Test func launchSteps() throws {
        let data = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        let saved = CorePaths.dataDirectory
        CorePaths.dataDirectory = data
        defer { CorePaths.dataDirectory = saved; try? FileManager.default.removeItem(at: data) }
        let log = LinuxSteamVR.launchLog
        try "[10:00:00] ---- old run\n[10:00:01] EA app signed in.\n".write(to: log, atomically: true, encoding: .utf8)
        let start = LinuxSteamVR.launchLogSize()
        #expect(LinuxSteamVR.launchStep(since: start) == nil)
        let handle = try FileHandle(forWritingTo: log)
        try handle.seekToEnd()
        try handle.write(contentsOf: Data("[10:01:00] Starting the EA app...\n".utf8))
        #expect(LinuxSteamVR.launchStep(since: start) == .startingEA)
        try handle.write(contentsOf: Data("[10:01:30] EA app signed in.\n[10:01:32] Launching Titanfall 2 VR from /g\n".utf8))
        #expect(LinuxSteamVR.launchStep(since: start) == .starting)
        try handle.write(contentsOf: Data("[10:01:33] ERROR: Steam didn't run Titanfall 2 with Proton (x)\n".utf8))
        try handle.close()
        #expect(LinuxSteamVR.launchStep(since: start) == .failed("Steam didn't run Titanfall 2 with Proton (x)"))
    }
}
