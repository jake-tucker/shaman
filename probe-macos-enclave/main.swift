import Foundation

let helper = Bundle.main.bundleURL
    .appendingPathComponent("Contents/Helpers/shaman")
let proc = Process()
proc.executableURL = helper
try proc.run()
proc.waitUntilExit()
exit(proc.terminationStatus)
