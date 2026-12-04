// Launches one new instance of an app that drives itself, and measures what
// the app costs between two moments after launch: processor time, wake-ups
// and energy, as the system accounts them to the process.
//
// usage: measure <app bundle> <from seconds> <to seconds> [--env K=V]... -- <arguments>...
//
// It reads the list of windows (owner and order) and the process's own
// accounting; it never reads the screen and moves nothing.

import AppKit
import Darwin

func now() -> Double { Double(DispatchTime.now().uptimeNanoseconds) / 1e9 }

func allPids() -> [pid_t] {
    let count = proc_listallpids(nil, 0)
    var pids = [pid_t](repeating: 0, count: Int(count) + 256)
    let filled = proc_listallpids(&pids, Int32(pids.count * MemoryLayout<pid_t>.size))
    return Array(pids.prefix(Int(max(filled, 0))))
}

func parent(of pid: pid_t) -> pid_t? {
    var info = proc_bsdinfo()
    let size = Int32(MemoryLayout<proc_bsdinfo>.size)
    guard proc_pidinfo(pid, PROC_PIDTBSDINFO, 0, &info, size) == size else { return nil }
    return pid_t(info.pbi_ppid)
}

func path(of pid: pid_t) -> String {
    var buffer = [CChar](repeating: 0, count: 4096)
    let length = proc_pidpath(pid, &buffer, UInt32(buffer.count))
    return length > 0 ? String(cString: buffer) : ""
}

/// The process and everything it started, directly or not.
func tree(of root: pid_t) -> [pid_t] {
    var children: [pid_t: [pid_t]] = [:]
    for pid in allPids() where pid > 0 {
        if let parent = parent(of: pid) { children[parent, default: []].append(pid) }
    }
    var found: [pid_t] = [], queue = [root]
    while let pid = queue.popLast() {
        found.append(pid)
        queue.append(contentsOf: children[pid] ?? [])
    }
    return found
}

var timebase = mach_timebase_info_data_t()
mach_timebase_info(&timebase)

/// Processor seconds used so far and the memory footprint, in bytes.
func usage(of pid: pid_t) -> (cpu: Double, footprint: UInt64)? {
    var info = rusage_info_v4()
    let result = withUnsafeMutablePointer(to: &info) {
        $0.withMemoryRebound(to: rusage_info_t?.self, capacity: 1) { proc_pid_rusage(pid, RUSAGE_INFO_V4, $0) }
    }
    guard result == 0 else { return nil }
    let ticks = Double(info.ri_user_time + info.ri_system_time)
    return (ticks * Double(timebase.numer) / Double(timebase.denom) / 1e9, info.ri_phys_footprint)
}

func total(of root: pid_t) -> (cpu: Double, footprint: UInt64, processes: Int) {
    var cpu = 0.0, footprint: UInt64 = 0, processes = 0
    for pid in tree(of: root) {
        if let used = usage(of: pid) {
            cpu += used.cpu
            footprint += used.footprint
            processes += 1
        }
    }
    return (cpu, footprint, processes)
}


struct Reading {
    var cpu = 0.0, wakeups = 0.0, energy = 0.0, footprint = 0.0
}

/// What the system has charged the process and its children so far.
func reading(of root: pid_t) -> Reading {
    var sum = Reading()
    for pid in tree(of: root) {
        var info = rusage_info_v6()
        let result = withUnsafeMutablePointer(to: &info) {
            $0.withMemoryRebound(to: rusage_info_t?.self, capacity: 1) { proc_pid_rusage(pid, RUSAGE_INFO_V6, $0) }
        }
        guard result == 0 else { continue }
        sum.cpu += Double(info.ri_user_time + info.ri_system_time) * Double(timebase.numer) / Double(timebase.denom) / 1e9
        sum.wakeups += Double(info.ri_pkg_idle_wkups + info.ri_interrupt_wkups)
        sum.energy += Double(info.ri_energy_nj) / 1e9
        sum.footprint += Double(info.ri_phys_footprint) / 1_048_576
    }
    return sum
}

var arguments = Array(CommandLine.arguments.dropFirst())
guard arguments.count >= 3, let from = Double(arguments[1]), let to = Double(arguments[2]) else { exit(2) }
let app = URL(fileURLWithPath: arguments[0]).standardizedFileURL
var environment: [String: String] = [:]
var appArguments: [String] = []
var index = 3
while index < arguments.count {
    if arguments[index] == "--env", index + 1 < arguments.count {
        let pair = arguments[index + 1].split(separator: "=", maxSplits: 1).map(String.init)
        if pair.count == 2 { environment[pair[0]] = pair[1] }
        index += 2
    } else if arguments[index] == "--" {
        appArguments = Array(arguments[(index + 1)...])
        break
    } else {
        index += 1
    }
}

let before = Set(allPids())
let configuration = NSWorkspace.OpenConfiguration()
configuration.createsNewApplicationInstance = true
configuration.activates = true
configuration.addsToRecentItems = false
configuration.arguments = appArguments
if !environment.isEmpty { configuration.environment = environment }
let appPath = app.path
let launched = now()
NSWorkspace.shared.openApplication(at: app, configuration: configuration) { _, _ in }

func layerZeroWindows() -> [pid_t] {
    let options: CGWindowListOption = [.optionOnScreenOnly, .excludeDesktopElements]
    let windows = CGWindowListCopyWindowInfo(options, kCGNullWindowID) as? [[String: Any]] ?? []
    return windows.filter { ($0[kCGWindowLayer as String] as? Int) == 0 }.compactMap { $0[kCGWindowOwnerPID as String] as? pid_t }
}

var owner: pid_t = 0
while owner == 0 && now() - launched < 30 {
    owner = layerZeroWindows().first(where: { !before.contains($0) && path(of: $0).hasPrefix(appPath + "/") }) ?? 0
    usleep(5000)
}
guard owner != 0 else { exit(1) }
// From the launch to the app's first window on screen.
let windowAfter = now() - launched

func wait(until moment: Double) { while now() - launched < moment { usleep(20_000) } }

// The window must be in front for the whole stretch, or the app is not
// being measured at work.
var inFront = 0, checks = 0
wait(until: from)
let first = reading(of: owner), firstAt = now()
// Memory is read twenty times a second and given as a range: the graphics
// driver lends a process that is drawing some 98 MB of working memory and
// takes it back about a second after the last frame, so a single reading
// says only which of the two moments it fell on.
var least = first.footprint, most = first.footprint, glance = 0
while now() - launched < to {
    if glance % 5 == 0 {
        checks += 1
        if layerZeroWindows().first == owner { inFront += 1 }
    }
    glance += 1
    let footprint = reading(of: owner).footprint
    if footprint > 0 { least = min(least, footprint); most = max(most, footprint) }
    usleep(50_000)
}
let last = reading(of: owner), span = now() - firstAt

// The app quits by itself when its scenario is over; one that does not is
// asked to.
let family = tree(of: owner)
if let running = NSRunningApplication(processIdentifier: owner) {
    let waited = now()
    while !running.isTerminated && now() - waited < 8 { usleep(100_000) }
    if !running.isTerminated { running.terminate(); usleep(1_500_000) }
    if !running.isTerminated { running.forceTerminate() }
}
for pid in family where pid != owner && !before.contains(pid) && path(of: pid).hasPrefix(appPath + "/") {
    kill(pid, SIGTERM)
}

func rounded(_ value: Double, _ places: Double) -> Double { (value * places).rounded() / places }
let result: [String: Any] = [
    "cpu_percent": rounded((last.cpu - first.cpu) / span * 100, 100),
    "wakeups_per_s": rounded((last.wakeups - first.wakeups) / span, 10),
    "milliwatts": rounded((last.energy - first.energy) / span * 1000, 10),
    "memory_mb": rounded(last.footprint, 10),
    "memory_least_mb": rounded(least, 10),
    "memory_most_mb": rounded(most, 10),
    "in_front": checks > 0 ? rounded(Double(inFront) / Double(checks), 100) : 0,
    "window_after_s": rounded(windowAfter, 1000),
]
let data = try JSONSerialization.data(withJSONObject: result, options: [.sortedKeys])
print(String(data: data, encoding: .utf8)!)
