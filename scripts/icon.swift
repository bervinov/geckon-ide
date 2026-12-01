// Turns a square picture into a macOS app icon image.
//
// Usage: swift scripts/icon.swift <picture.png> <icon-1024.png>
//
// macOS draws app icons as a rounded square that fills about four fifths of a
// 1024-pixel canvas, with the rest transparent. The picture is scaled into
// that square and cut to its rounded outline, which also removes whatever
// background the picture has in its corners.

import AppKit

let arguments = CommandLine.arguments
guard arguments.count == 3 else {
    FileHandle.standardError.write("usage: icon.swift <picture.png> <icon-1024.png>\n".data(using: .utf8)!)
    exit(2)
}
guard let picture = NSImage(contentsOfFile: arguments[1]),
      let source = picture.cgImage(forProposedRect: nil, context: nil, hints: nil) else {
    FileHandle.standardError.write("could not read \(arguments[1])\n".data(using: .utf8)!)
    exit(1)
}

let canvas = 1024
// Apple's icon grid: an 824-point square with corners of radius 185.4.
let square = CGRect(x: 100, y: 100, width: 824, height: 824)
let radius: CGFloat = 185.4
// The picture is drawn a little larger than the square, so that a thin
// margin around its own rounded square falls outside the cut.
let overdraw: CGFloat = 1.03

guard let context = CGContext(
    data: nil,
    width: canvas,
    height: canvas,
    bitsPerComponent: 8,
    bytesPerRow: 0,
    space: CGColorSpaceCreateDeviceRGB(),
    bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue
) else {
    FileHandle.standardError.write("could not create the drawing surface\n".data(using: .utf8)!)
    exit(1)
}
context.interpolationQuality = .high
context.addPath(CGPath(roundedRect: square, cornerWidth: radius, cornerHeight: radius, transform: nil))
context.clip()
let side = square.width * overdraw
let drawn = CGRect(x: square.midX - side / 2, y: square.midY - side / 2, width: side, height: side)
context.draw(source, in: drawn)

guard let icon = context.makeImage(),
      let png = NSBitmapImageRep(cgImage: icon).representation(using: .png, properties: [:]) else {
    FileHandle.standardError.write("could not encode the icon\n".data(using: .utf8)!)
    exit(1)
}
do {
    try png.write(to: URL(fileURLWithPath: arguments[2]))
} catch {
    FileHandle.standardError.write("could not write \(arguments[2]): \(error.localizedDescription)\n".data(using: .utf8)!)
    exit(1)
}
