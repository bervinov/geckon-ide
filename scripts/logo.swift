// Puts the logo on the app icon's square.
//
// Usage: swift scripts/logo.swift <logo.png> <icon.png>
//
// The logo is a picture on a transparent ground, trimmed to its shape
// (assets/logo.png). The icon is a 1024-pixel canvas with a dark violet
// rounded square in the 824-pixel middle that macOS icons use, and the logo
// in the middle of it; scripts/icon.swift keeps a picture of that shape as
// it is. Make the icon with:
//   swift scripts/logo.swift assets/logo.png assets/icon.png

import AppKit

func fail(_ message: String) -> Never {
    FileHandle.standardError.write((message + "\n").data(using: .utf8)!)
    exit(1)
}

let arguments = CommandLine.arguments
guard arguments.count == 3 else {
    FileHandle.standardError.write("usage: logo.swift <logo.png> <icon.png>\n".data(using: .utf8)!)
    exit(2)
}
guard let picture = NSImage(contentsOfFile: arguments[1]),
      let logo = picture.cgImage(forProposedRect: nil, context: nil, hints: nil) else {
    fail("could not read \(arguments[1])")
}

let canvas = 1024
let square = CGRect(x: 100, y: 100, width: 824, height: 824)
// How much of the square the logo's longer side takes.
let share: CGFloat = 0.68
let top = CGColor(srgbRed: 0x2b / 255, green: 0x20 / 255, blue: 0x50 / 255, alpha: 1)
let bottom = CGColor(srgbRed: 0x15 / 255, green: 0x0f / 255, blue: 0x26 / 255, alpha: 1)

guard let context = CGContext(
    data: nil,
    width: canvas,
    height: canvas,
    bitsPerComponent: 8,
    bytesPerRow: canvas * 4,
    space: CGColorSpace(name: CGColorSpace.sRGB)!,
    bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue
) else {
    fail("could not create a drawing surface")
}
context.interpolationQuality = .high

context.saveGState()
context.addPath(CGPath(roundedRect: square, cornerWidth: 185.4, cornerHeight: 185.4, transform: nil))
context.clip()
guard let ground = CGGradient(colorsSpace: nil, colors: [top, bottom] as CFArray, locations: [0, 1]) else {
    fail("could not make the ground")
}
// The drawing's y runs upwards: the lighter colour goes at the top.
context.drawLinearGradient(ground, start: CGPoint(x: 0, y: square.maxY), end: CGPoint(x: 0, y: square.minY), options: [])
context.restoreGState()

let longer = CGFloat(max(logo.width, logo.height))
let scale = square.width * share / longer
let (width, height) = (CGFloat(logo.width) * scale, CGFloat(logo.height) * scale)
context.draw(logo, in: CGRect(x: square.midX - width / 2, y: square.midY - height / 2, width: width, height: height))

guard let icon = context.makeImage(),
      let png = NSBitmapImageRep(cgImage: icon).representation(using: .png, properties: [:]) else {
    fail("could not encode the icon")
}
do {
    try png.write(to: URL(fileURLWithPath: arguments[2]))
} catch {
    fail("could not write \(arguments[2]): \(error.localizedDescription)")
}
