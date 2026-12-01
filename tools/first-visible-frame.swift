import AppKit
import CoreGraphics
import CoreMedia
import ScreenCaptureKit

private func emit(_ payload: [String: Any]) {
    if let data = try? JSONSerialization.data(withJSONObject: payload) {
        FileHandle.standardOutput.write(data + Data([10]))
    }
}

// RGB matches are approximate to allow for color conversion. Require both adjacent
// solid colors, not one similar pixel from browser chrome or an existing page.
private struct Color {
    let r: Int
    let g: Int
    let b: Int

    func matches(_ pixel: UnsafePointer<UInt8>) -> Bool {
        abs(Int(pixel[2]) - r) <= 24 && abs(Int(pixel[1]) - g) <= 24 && abs(Int(pixel[0]) - b) <= 24
    }
}

private struct Marker {
    let name: String
    let left: Color
    let right: Color

    func matches(row: UnsafePointer<UInt8>, width: Int) -> Bool {
        // Sample at four-pixel spacing; six points of each color are required.
        var leftCount = 0
        var rightCount = 0
        var transition = false
        for x in stride(from: 0, to: width, by: 4) {
            let pixel = row.advanced(by: x * 4)
            if left.matches(pixel) {
                leftCount = rightCount == 0 && !transition ? leftCount + 1 : 1
                rightCount = 0
                transition = false
            } else if leftCount >= 6 && right.matches(pixel) {
                rightCount += 1
                if rightCount >= 6 { return true }
            } else if leftCount >= 6 && rightCount == 0 && !transition {
                transition = true // A single blended sample at the shared edge is OK.
            } else {
                leftCount = 0
                rightCount = 0
                transition = false
            }
        }
        return false
    }
}

private let markers = [
    Marker(name: "initial-css", left: Color(r: 148, g: 18, b: 199), right: Color(r: 25, g: 197, b: 142)),
    Marker(name: "final-css", left: Color(r: 211, g: 105, b: 23), right: Color(r: 39, g: 101, b: 217)),
]

private final class FrameOutput: NSObject, SCStreamOutput, SCStreamDelegate {
    private var seen = Set<String>()
    private var frameCount = 0
    private var previousFrame: UInt64?

    func stream(_ stream: SCStream, didStopWithError error: any Error) {
        emit(["event": "capture-error", "reason": error.localizedDescription])
    }

    func stream(_ stream: SCStream, didOutputSampleBuffer sample: CMSampleBuffer, of type: SCStreamOutputType) {
        let now = DispatchTime.now().uptimeNanoseconds
        guard type == .screen,
              let attachments = CMSampleBufferGetSampleAttachmentsArray(sample, createIfNecessary: false)
                as? [[SCStreamFrameInfo: Any]],
              let status = attachments.first?[.status] as? Int,
              status == SCFrameStatus.complete.rawValue,
              let buffer = sample.imageBuffer,
              CVPixelBufferGetPixelFormatType(buffer) == kCVPixelFormatType_32BGRA else { return }
        guard CVPixelBufferLockBaseAddress(buffer, .readOnly) == kCVReturnSuccess else { return }
        defer { CVPixelBufferUnlockBaseAddress(buffer, .readOnly) }
        guard let address = CVPixelBufferGetBaseAddress(buffer) else { return }
        let bytes = address.assumingMemoryBound(to: UInt8.self)
        let width = CVPixelBufferGetWidth(buffer)
        let height = CVPixelBufferGetHeight(buffer)
        let rowLength = CVPixelBufferGetBytesPerRow(buffer)
        frameCount += 1
        if frameCount == 1 {
            emit(["event": "capture-ready", "ns": now, "width": width, "height": height])
        }
        for marker in markers where !seen.contains(marker.name) {
            var matchingRows = 0
            for y in stride(from: 0, to: height, by: 4) {
                let row = bytes.advanced(by: y * rowLength)
                matchingRows = marker.matches(row: row, width: width) ? matchingRows + 1 : 0
                if matchingRows == 4 {
                    seen.insert(marker.name)
                    var data: [String: Any] = ["event": marker.name, "ns": now, "frame": frameCount]
                    if let previousFrame { data["previous_frame_ns"] = previousFrame }
                    emit(data)
                    break
                }
            }
        }
        previousFrame = now
    }
}

@main
private enum Capture {
    @MainActor static func main() async {
        // Preflight only; never request permission or open System Settings.
        guard CGPreflightScreenCaptureAccess() else {
            emit(["event": "capture-error", "reason": "macOS Screen & System Audio Recording permission is not available to the invoking process"])
            exit(2)
        }
        let args = CommandLine.arguments
        if args == [args[0], "--preflight"] {
            emit(["event": "preflight-ok"])
            return
        }
        guard args.count == 6, let pid = Int32(args[3]), let seconds = Double(args[5]) else { exit(64) }
        let phrase = args[1]
        let bundleID = args[2]
        let deadline = Date().addingTimeInterval(seconds)
        do {
            var selected: SCWindow?
            while Date() < deadline && selected == nil {
                let content = try await SCShareableContent.excludingDesktopWindows(true, onScreenWindowsOnly: true)
                let ownWindows = content.windows.filter {
                    $0.windowLayer == 0 && $0.frame.width > 320 && $0.frame.height > 240 &&
                        (pid == 0 || $0.owningApplication?.processID == pid) &&
                        (bundleID.isEmpty || $0.owningApplication?.bundleIdentifier == bundleID)
                }
                selected = ownWindows.first { $0.title?.contains(phrase) == true }
                // Otlyra's native title is fixed; a lone window in the fresh
                // child process is safe. Never use this fallback in Safari.
                if selected == nil && pid != 0 && ownWindows.count == 1 {
                    selected = ownWindows[0]
                }
                if selected == nil { try await Task.sleep(for: .milliseconds(50)) }
            }
            guard let window = selected, let owner = window.owningApplication?.processID else {
                emit(["event": "capture-error", "reason": "unique benchmark window not found"])
                exit(3)
            }
            if args[4] == "activate" {
                _ = NSRunningApplication(processIdentifier: owner)?.activate(options: [])
                let activationDeadline = Date().addingTimeInterval(2)
                while Date() < activationDeadline && NSWorkspace.shared.frontmostApplication?.processIdentifier != owner {
                    try await Task.sleep(for: .milliseconds(50))
                }
            }
            guard NSWorkspace.shared.frontmostApplication?.processIdentifier == owner else {
                emit(["event": "capture-error", "reason": "benchmark browser is not foreground"])
                exit(4)
            }
            let filter = SCContentFilter(desktopIndependentWindow: window)
            let config = SCStreamConfiguration()
            config.width = Int(filter.contentRect.width.rounded(.up))
            config.height = Int(filter.contentRect.height.rounded(.up))
            config.pixelFormat = kCVPixelFormatType_32BGRA
            config.colorSpaceName = CGColorSpace.sRGB
            config.minimumFrameInterval = CMTime(value: 1, timescale: 60)
            config.queueDepth = 4
            config.showsCursor = false
            config.ignoreShadowsSingleWindow = true
            let output = FrameOutput()
            let stream = SCStream(filter: filter, configuration: config, delegate: output)
            try stream.addStreamOutput(output, type: .screen, sampleHandlerQueue: DispatchQueue(label: "benchmark-pixels"))
            try await stream.startCapture()
            // The controller terminates this process when it has received the final marker.
            while Date() < deadline + 60 {
                try await Task.sleep(for: .milliseconds(200))
                if NSWorkspace.shared.frontmostApplication?.processIdentifier != owner {
                    emit(["event": "capture-error", "reason": "benchmark browser lost foreground"])
                    break
                }
            }
            try await stream.stopCapture()
        } catch {
            emit(["event": "capture-error", "reason": String(describing: error)])
            exit(1)
        }
    }
}
