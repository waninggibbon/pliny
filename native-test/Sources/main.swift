import AppKit

let usage = """
    Usage: native-test/run.sh <draft.md> [--faded] [--keep-all-layout]
           native-test/run.sh --self-test [checks] [mouse] [sweep] [scroll] [typing] [autocorrect] [--keep-all-layout] [--out <folder>] <draft.md>...
    """

final class AppDelegate: NSObject, NSApplicationDelegate {
    func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool { true }
}

setvbuf(stdout, nil, _IOLBF, 0)
var arguments = Array(CommandLine.arguments.dropFirst())
if let flag = arguments.firstIndex(of: "--keep-all-layout") {
    arguments.remove(at: flag)
    DraftView.keepsAllLayout = true
}
let app = NSApplication.shared
let delegate = AppDelegate()
app.mainMenu = mainMenu()

if arguments.first == "--self-test" {
    // An accessory app doesn't come to the front or show in the Dock.
    app.setActivationPolicy(.accessory)
    app.finishLaunching()
    exit(SelfTest(Array(arguments.dropFirst())).run())
}
guard let file = arguments.first(where: { !$0.hasPrefix("--") }) else {
    print(usage)
    exit(2)
}
app.setActivationPolicy(.regular)
app.delegate = delegate
let draftWindow: DraftWindow
do {
    draftWindow = try DraftWindow(file: URL(fileURLWithPath: file), mode: arguments.contains("--faded") ? .faded : .hidden)
} catch {
    print("Can't open \(file): \(error)")
    exit(1)
}
draftWindow.window.makeKeyAndOrderFront(nil)
app.activate()
app.run()
