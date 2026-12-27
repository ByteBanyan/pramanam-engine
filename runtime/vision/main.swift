// pramanam-vision: read the text on an image with macOS Vision (on-device OCR).
//
// Usage: pramanam-vision <image.png>     or     pramanam-vision -   (image bytes on stdin)
// Prints one JSON object on stdout:
//   {"width": W, "height": H, "engine": "...", "runs": [{"text": "...", "x": 0.1, "y": 0.2,
//    "w": 0.3, "h": 0.02, "confidence": 0.98}, ...]}
// Boxes are fractions of the image, origin top-left. Nothing is written anywhere else and
// nothing leaves the machine. Language correction is off: numbers must come out as printed.

import Foundation
import Vision
import ImageIO

// End with the app that started this helper, even if it quits or crashes mid-request.
let parent = getppid()
let parentWatch = DispatchSource.makeProcessSource(identifier: parent, eventMask: .exit, queue: .global())
parentWatch.setEventHandler { exit(0) }
parentWatch.resume()
if getppid() != parent { exit(0) }

struct Run: Encodable {
    let text: String
    let x: Double
    let y: Double
    let w: Double
    let h: Double
    let confidence: Float
}

struct Output: Encodable {
    let width: Int
    let height: Int
    let engine: String
    let runs: [Run]
}

func fail(_ message: String) -> Never {
    FileHandle.standardError.write((message + "\n").data(using: .utf8)!)
    exit(1)
}

let args = CommandLine.arguments
guard args.count == 2 else { fail("usage: pramanam-vision <image> | -") }
// Reading from stdin keeps the page off the disk.
let source: CGImageSource?
if args[1] == "-" {
    let data = FileHandle.standardInput.readDataToEndOfFile()
    source = CGImageSourceCreateWithData(data as CFData, nil)
} else {
    source = CGImageSourceCreateWithURL(URL(fileURLWithPath: args[1]) as CFURL, nil)
}
guard let source, let image = CGImageSourceCreateImageAtIndex(source, 0, nil)
else { fail("cannot open image") }

// Flatten onto white: a transparent page would otherwise read as black on black.
guard let ctx = CGContext(data: nil, width: image.width, height: image.height, bitsPerComponent: 8,
                          bytesPerRow: 0, space: CGColorSpaceCreateDeviceRGB(),
                          bitmapInfo: CGImageAlphaInfo.noneSkipLast.rawValue)
else { fail("cannot draw image") }
ctx.setFillColor(CGColor(red: 1, green: 1, blue: 1, alpha: 1))
ctx.fill(CGRect(x: 0, y: 0, width: image.width, height: image.height))
ctx.draw(image, in: CGRect(x: 0, y: 0, width: image.width, height: image.height))
guard let flat = ctx.makeImage() else { fail("cannot draw image") }

let request = VNRecognizeTextRequest()
request.recognitionLevel = .accurate
request.usesLanguageCorrection = false
request.revision = VNRecognizeTextRequestRevision3
request.automaticallyDetectsLanguage = true

let handler = VNImageRequestHandler(cgImage: flat, options: [:])
do {
    try handler.perform([request])
} catch {
    fail("vision failed: \(error.localizedDescription)")
}

var runs: [Run] = []
for obs in request.results ?? [] {
    guard let best = obs.topCandidates(1).first else { continue }
    let b = obs.boundingBox // normalised, origin bottom-left
    runs.append(Run(text: best.string, x: b.minX, y: 1 - b.maxY, w: b.width, h: b.height,
                    confidence: best.confidence))
}

let os = ProcessInfo.processInfo.operatingSystemVersion
let out = Output(width: image.width, height: image.height,
                 engine: "macOS Vision text recognition rev3 (macOS \(os.majorVersion).\(os.minorVersion))",
                 runs: runs)
let data = try! JSONEncoder().encode(out)
FileHandle.standardOutput.write(data)
