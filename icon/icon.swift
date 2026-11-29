// Draws the dterm app icon as a 1024px PNG. Usage: swift icon.swift out.png
import AppKit

let size: CGFloat = 1024
let rep = NSBitmapImageRep(
    bitmapDataPlanes: nil, pixelsWide: Int(size), pixelsHigh: Int(size), bitsPerSample: 8,
    samplesPerPixel: 4, hasAlpha: true, isPlanar: false, colorSpaceName: .deviceRGB,
    bytesPerRow: 0, bitsPerPixel: 0)!
NSGraphicsContext.current = NSGraphicsContext(bitmapImageRep: rep)
let ctx = NSGraphicsContext.current!.cgContext

func rgb(_ r: CGFloat, _ g: CGFloat, _ b: CGFloat, _ a: CGFloat = 1) -> CGColor {
    CGColor(srgbRed: r / 255, green: g / 255, blue: b / 255, alpha: a)
}
func gradient(_ colors: [CGColor], _ stops: [CGFloat]) -> CGGradient {
    CGGradient(colorsSpace: CGColorSpace(name: CGColorSpace.sRGB), colors: colors as CFArray, locations: stops)!
}

// Standard macOS icon shape: 824pt tile centred in the canvas.
let tile = CGRect(x: 100, y: 100, width: 824, height: 824)
let shape = CGPath(roundedRect: tile, cornerWidth: 186, cornerHeight: 186, transform: nil)

// Soft drop shadow.
ctx.saveGState()
ctx.setShadow(offset: CGSize(width: 0, height: -14), blur: 36, color: rgb(0, 40, 80, 0.45))
ctx.addPath(shape)
ctx.setFillColor(rgb(20, 120, 200))
ctx.fillPath()
ctx.restoreGState()

ctx.saveGState()
ctx.addPath(shape)
ctx.clip()

// Sky to sea to meadow.
ctx.drawLinearGradient(
    gradient([rgb(8, 92, 190), rgb(22, 160, 235), rgb(40, 205, 215), rgb(120, 225, 130)], [0, 0.42, 0.72, 1]),
    start: CGPoint(x: 512, y: tile.maxY), end: CGPoint(x: 512, y: tile.minY), options: [])

// Glow rising from the bottom.
ctx.drawRadialGradient(
    gradient([rgb(230, 255, 210, 0.75), rgb(230, 255, 210, 0)], [0, 1]),
    startCenter: CGPoint(x: 512, y: 60), startRadius: 0,
    endCenter: CGPoint(x: 512, y: 60), endRadius: 560, options: [])

// Bubbles.
func bubble(_ x: CGFloat, _ y: CGFloat, _ r: CGFloat) {
    let c = CGPoint(x: x, y: y)
    ctx.drawRadialGradient(
        gradient([rgb(255, 255, 255, 0.02), rgb(255, 255, 255, 0.10), rgb(255, 255, 255, 0.55)], [0, 0.78, 1]),
        startCenter: c, startRadius: 0, endCenter: c, endRadius: r, options: [])
    ctx.setFillColor(rgb(255, 255, 255, 0.75))
    ctx.fillEllipse(in: CGRect(x: x - r * 0.55, y: y + r * 0.30, width: r * 0.42, height: r * 0.26))
}
bubble(800, 255, 80)
bubble(640, 215, 40)
bubble(835, 455, 30)
bubble(250, 235, 54)

// Prompt: chevron and cursor.
ctx.saveGState()
ctx.setShadow(offset: CGSize(width: 0, height: -10), blur: 24, color: rgb(0, 50, 110, 0.55))
ctx.setStrokeColor(rgb(255, 255, 255))
ctx.setLineWidth(74)
ctx.setLineCap(.square)
ctx.setLineJoin(.miter)
ctx.move(to: CGPoint(x: 290, y: 640))
ctx.addLine(to: CGPoint(x: 460, y: 512))
ctx.addLine(to: CGPoint(x: 290, y: 384))
ctx.strokePath()
ctx.setFillColor(rgb(255, 255, 255))
ctx.fill(CGRect(x: 520, y: 347, width: 220, height: 74))
ctx.restoreGState()

// Gloss across the upper half.
ctx.saveGState()
ctx.addEllipse(in: CGRect(x: -140, y: 560, width: 1304, height: 760))
ctx.clip()
ctx.drawLinearGradient(
    gradient([rgb(255, 255, 255, 0.62), rgb(255, 255, 255, 0.10)], [0, 1]),
    start: CGPoint(x: 512, y: tile.maxY), end: CGPoint(x: 512, y: 560), options: [])
ctx.restoreGState()
ctx.restoreGState()

// Glass rim.
let rim = CGPath(roundedRect: tile.insetBy(dx: 5, dy: 5), cornerWidth: 181, cornerHeight: 181, transform: nil)
ctx.addPath(rim)
ctx.setStrokeColor(rgb(255, 255, 255, 0.55))
ctx.setLineWidth(6)
ctx.strokePath()

let out = CommandLine.arguments.count > 1 ? CommandLine.arguments[1] : "icon.png"
try! rep.representation(using: .png, properties: [:])!.write(to: URL(fileURLWithPath: out))
