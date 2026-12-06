// The least an AppKit application can do: start, and put an empty window on
// screen. scripts/versus.sh measures it beside the editors, as the time and
// memory the system itself takes for any application with a window, below
// which none of them can go.
//
// With BARE_LOG naming a file, each launch adds a line to it: how long after
// the process started each moment came, in milliseconds.

import AppKit
import Darwin

/// Milliseconds since the system started this process.
func age() -> Double {
    var info = proc_bsdinfo()
    proc_pidinfo(getpid(), PROC_PIDTBSDINFO, 0, &info, Int32(MemoryLayout<proc_bsdinfo>.size))
    var now = timeval()
    gettimeofday(&now, nil)
    return (Double(now.tv_sec) - Double(info.pbi_start_tvsec)) * 1000
        + (Double(now.tv_usec) - Double(info.pbi_start_tvusec)) / 1000
}

var marks: [(String, Double)] = [("main", age())]

final class Delegate: NSObject, NSApplicationDelegate {
    var window: NSWindow!

    func applicationWillFinishLaunching(_: Notification) { marks.append(("launching", age())) }

    func applicationDidFinishLaunching(_: Notification) {
        marks.append(("launched", age()))
        window = NSWindow(
            contentRect: NSRect(x: 200, y: 200, width: 1100, height: 720),
            styleMask: [.titled, .closable, .resizable], backing: .buffered, defer: false)
        window.animationBehavior = .none
        window.makeKeyAndOrderFront(nil)
        marks.append(("window shown", age()))
        NSApp.activate(ignoringOtherApps: true)
        guard let file = ProcessInfo.processInfo.environment["BARE_LOG"] else { return }
        let line = marks.map { "\($0.0) \(String(format: "%.1f", $0.1))" }.joined(separator: ", ") + "\n"
        if let handle = FileHandle(forWritingAtPath: file) {
            handle.seekToEndOfFile()
            handle.write(line.data(using: .utf8)!)
        } else {
            try? line.write(toFile: file, atomically: true, encoding: .utf8)
        }
    }
}

let app = NSApplication.shared
marks.append(("application made", age()))
let delegate = Delegate()
app.delegate = delegate
app.setActivationPolicy(.regular)
app.run()
