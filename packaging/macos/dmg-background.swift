import AppKit

let width = 560
let height = 264
guard let bitmap = NSBitmapImageRep(
    bitmapDataPlanes: nil, pixelsWide: width * 2, pixelsHigh: height * 2,
    bitsPerSample: 8, samplesPerPixel: 4, hasAlpha: true, isPlanar: false,
    colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0
), let context = NSGraphicsContext(bitmapImageRep: bitmap) else { exit(1) }
bitmap.size = NSSize(width: width, height: height)

NSGraphicsContext.saveGraphicsState()
NSGraphicsContext.current = context
let scale = NSAffineTransform()
scale.scale(by: 2)
scale.concat()
NSColor(srgbRed: 0.95, green: 0.97, blue: 1.0, alpha: 1).setFill()
NSRect(x: 0, y: 0, width: width, height: height).fill()

let arrow = NSBezierPath()
let centerY = CGFloat(height - 124)
arrow.move(to: NSPoint(x: 251, y: centerY))
arrow.line(to: NSPoint(x: 309, y: centerY))
arrow.move(to: NSPoint(x: 296, y: centerY + 13))
arrow.line(to: NSPoint(x: 309, y: centerY))
arrow.line(to: NSPoint(x: 296, y: centerY - 13))
arrow.lineWidth = 4
arrow.lineCapStyle = .round
arrow.lineJoinStyle = .round
NSColor(srgbRed: 0.06, green: 0.35, blue: 0.85, alpha: 1).setStroke()
arrow.stroke()
NSGraphicsContext.restoreGraphicsState()

guard let png = bitmap.representation(using: .png, properties: [:]) else { exit(1) }
try png.write(to: URL(fileURLWithPath: CommandLine.arguments[1]))
