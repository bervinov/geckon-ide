// Turns a square picture into a macOS app icon image.
//
// Usage: swift scripts/icon.swift <picture.png> <icon-1024.png>
//
// macOS shows an app icon as a rounded square that fills about four fifths
// of a 1024-pixel canvas, with the rest transparent.
//
// A picture that is already a rounded square on a plain background keeps its
// own outline: the background is found by its colour in a corner, the square
// and the radius of its corners are measured, and the picture is cut along
// them. A picture that fills its whole frame is cut to the outline Apple's
// own icons have.

import AppKit

func fail(_ message: String) -> Never {
    FileHandle.standardError.write((message + "\n").data(using: .utf8)!)
    exit(1)
}

let arguments = CommandLine.arguments
guard arguments.count == 3 else {
    FileHandle.standardError.write("usage: icon.swift <picture.png> <icon-1024.png>\n".data(using: .utf8)!)
    exit(2)
}
guard let picture = NSImage(contentsOfFile: arguments[1]),
      let source = picture.cgImage(forProposedRect: nil, context: nil, hints: nil) else {
    fail("could not read \(arguments[1])")
}

func surface(width: Int, height: Int) -> CGContext {
    guard let context = CGContext(
        data: nil,
        width: width,
        height: height,
        bitsPerComponent: 8,
        bytesPerRow: width * 4,
        space: CGColorSpaceCreateDeviceRGB(),
        bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue
    ) else {
        fail("could not create a drawing surface")
    }
    context.interpolationQuality = .high
    return context
}

// The picture's own pixels, to look for a plain background around its shape.
let (width, height) = (source.width, source.height)
let pixels = surface(width: width, height: height)
pixels.draw(source, in: CGRect(x: 0, y: 0, width: width, height: height))
guard let bytes = pixels.data?.bindMemory(to: UInt8.self, capacity: width * height * 4) else {
    fail("could not read the picture's pixels")
}
func colour(_ x: Int, _ y: Int) -> (Int, Int, Int) {
    let at = (y * width + x) * 4
    return (Int(bytes[at]), Int(bytes[at + 1]), Int(bytes[at + 2]))
}
let corner = colour(0, 0)
func isBackground(_ x: Int, _ y: Int) -> Bool {
    let (red, green, blue) = colour(x, y)
    return abs(red - corner.0) + abs(green - corner.1) + abs(blue - corner.2) < 48
}

// How far the background reaches in from the middle of the left edge, and
// from the corner along the diagonal.
var margin = 0
while margin < width / 4, isBackground(margin, height / 2) {
    margin += 1
}
var diagonal = 0
while diagonal < min(width, height) / 2, isBackground(diagonal, diagonal) {
    diagonal += 1
}

let canvas = 1024
// Apple's icon grid: an 824-point square in the middle of the canvas.
let square = CGRect(x: 100, y: 100, width: 824, height: 824)
let context = surface(width: canvas, height: canvas)

if diagonal > margin + 2 {
    // The picture has a rounded shape of its own. A corner of radius r meets
    // the diagonal at r * (1 - 1/sqrt(2)) from the corner of the square.
    let scale = square.width / CGFloat(width - 2 * margin)
    let radius = CGFloat(diagonal - margin) / (1 - 1 / 2.0.squareRoot()) * scale
    // Cut a little inside the outline, where its edge blends into the background.
    let fringe: CGFloat = 5
    let outline = square.insetBy(dx: fringe, dy: fringe)
    let corner = min(max(radius - fringe, 0), outline.width / 2)
    context.addPath(CGPath(roundedRect: outline, cornerWidth: corner, cornerHeight: corner, transform: nil))
    context.clip()
    let drawn = CGRect(
        x: square.minX - CGFloat(margin) * scale,
        y: square.minY - CGFloat(margin) * scale,
        width: CGFloat(width) * scale,
        height: CGFloat(height) * scale
    )
    context.draw(source, in: drawn)
} else {
    // The picture fills its frame: give it the corners Apple's icons have.
    context.addPath(CGPath(roundedRect: square, cornerWidth: 185.4, cornerHeight: 185.4, transform: nil))
    context.clip()
    context.draw(source, in: square)
}

guard let icon = context.makeImage(),
      let png = NSBitmapImageRep(cgImage: icon).representation(using: .png, properties: [:]) else {
    fail("could not encode the icon")
}
do {
    try png.write(to: URL(fileURLWithPath: arguments[2]))
} catch {
    fail("could not write \(arguments[2]): \(error.localizedDescription)")
}
