// Launches one new instance of an app that drives itself, and measures what
// the app costs between two moments after launch: processor time, wake-ups
// and energy, as the system accounts them to the process.
//
// usage: measure <app bundle> <from seconds> <to seconds> [--env K=V]... -- <arguments>...
//        measure --watch <pid> <seconds>
//
// The second form launches nothing: it reads what a process that is already
// running, and all it started, cost over those seconds, or until it ends.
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
    var cpu = 0.0, wakeups = 0.0, energy = 0.0, footprint = 0.0, processes = 0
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
        sum.processes += 1
    }
    return sum
}

func rounded(_ value: Double, _ places: Double) -> Double { (value * places).rounded() / places }

/// The memory of each process of the tree, the largest first, under the
/// name of its program.
func breakdown(of root: pid_t) -> [[String: Any]] {
    var parts: [(name: String, megabytes: Double)] = []
    for pid in tree(of: root) {
        guard let used = usage(of: pid) else { continue }
        parts.append((URL(fileURLWithPath: path(of: pid)).lastPathComponent, Double(used.footprint) / 1_048_576))
    }
    return parts.sorted { $0.megabytes > $1.megabytes }.map { ["name": $0.name, "mb": rounded($0.megabytes, 10)] }
}

func printed(_ result: [String: Any]) {
    let data = try! JSONSerialization.data(withJSONObject: result, options: [.sortedKeys])
    print(String(data: data, encoding: .utf8)!)
}

var arguments = Array(CommandLine.arguments.dropFirst())
if arguments.count == 3, arguments[0] == "--watch", let pid = pid_t(arguments[1]), let seconds = Double(arguments[2]) {
    let first = reading(of: pid), firstAt = now()
    guard first.processes > 0 else { exit(1) }
    var least = first.footprint, most = first.footprint, processes = first.processes
    // Until the time is up or the process is gone, whichever comes first;
    // what it had cost when last seen is then what counts.
    var last = first, lastAt = firstAt
    while now() - firstAt < seconds {
        usleep(100_000)
        let glance = reading(of: pid)
        guard glance.processes > 0 else { break }
        least = min(least, glance.footprint)
        most = max(most, glance.footprint)
        processes = max(processes, glance.processes)
        last = glance
        lastAt = now()
    }
    let span = max(lastAt - firstAt, 0.001)
    printed([
        "cpu_percent": rounded((last.cpu - first.cpu) / span * 100, 100),
        "wakeups_per_s": rounded((last.wakeups - first.wakeups) / span, 10),
        "milliwatts": rounded((last.energy - first.energy) / span * 1000, 10),
        "joules": rounded(last.energy - first.energy, 100),
        "cpu_s": rounded(last.cpu - first.cpu, 100),
        "memory_least_mb": rounded(least, 10),
        "memory_most_mb": rounded(most, 10),
        "processes": processes,
        "breakdown": breakdown(of: pid),
    ])
    exit(0)
}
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

// From the first window on, the processor time charged so far is noted
// twenty times a second: from that comes the moment the app goes quiet.
var samples: [(at: Double, cpu: Double)] = []
var mostProcesses = 0
func glanced() -> Reading {
    let glance = reading(of: owner)
    samples.append((now() - launched, glance.cpu))
    mostProcesses = max(mostProcesses, glance.processes)
    return glance
}

// The window must be in front for the whole stretch, or the app is not
// being measured at work.
var inFront = 0, checks = 0
while now() - launched < from - 0.05 {
    _ = glanced()
    usleep(50_000)
}
while now() - launched < from { usleep(5_000) }
let first = glanced(), firstAt = now()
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
    let footprint = glanced().footprint
    if footprint > 0 { least = min(least, footprint); most = max(most, footprint) }
    usleep(50_000)
}
let last = glanced(), span = now() - firstAt
let parts = breakdown(of: owner)

// Quiet: the first moment after which a whole second cost less than a
// twentieth of a second of one processor. -1 when no such moment came.
var quietAfter = -1.0
var ahead = 0
for (index, sample) in samples.enumerated() {
    while ahead < samples.count && samples[ahead].at < sample.at + 1 { ahead += 1 }
    guard ahead < samples.count else { break }
    if samples[ahead].cpu - sample.cpu < 0.05 && index > 0 {
        quietAfter = sample.at
        break
    }
}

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

let result: [String: Any] = [
    "cpu_percent": rounded((last.cpu - first.cpu) / span * 100, 100),
    "wakeups_per_s": rounded((last.wakeups - first.wakeups) / span, 10),
    "milliwatts": rounded((last.energy - first.energy) / span * 1000, 10),
    "memory_mb": rounded(last.footprint, 10),
    "memory_least_mb": rounded(least, 10),
    "memory_most_mb": rounded(most, 10),
    "in_front": checks > 0 ? rounded(Double(inFront) / Double(checks), 100) : 0,
    "window_after_s": rounded(windowAfter, 1000),
    "quiet_after_s": rounded(quietAfter, 100),
    "cpu_s_at_from": rounded(first.cpu, 100),
    "cpu_s_at_to": rounded(last.cpu, 100),
    "joules_at_from": rounded(first.energy, 100),
    "joules_at_to": rounded(last.energy, 100),
    "processes": mostProcesses,
    "breakdown": parts,
]
printed(result)
