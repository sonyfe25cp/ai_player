// swift scripts/mac/tools/make-icon.swift /path/to/Xideng.icns
import AppKit

private let rgb = CGColorSpace(name: CGColorSpace.sRGB)!
private func point(_ x: CGFloat, _ y: CGFloat) -> CGPoint { CGPoint(x: x, y: y) }

private func color(_ hex: Int, _ alpha: CGFloat = 1) -> CGColor {
    CGColor(
        colorSpace: rgb,
        components: [
            CGFloat(hex >> 16) / 255,
            CGFloat(hex >> 8 & 255) / 255, CGFloat(hex & 255) / 255, alpha,
        ])!
}

private func path(_ x: CGFloat, _ y: CGFloat) -> CGMutablePath {
    let path = CGMutablePath()
    path.move(to: point(x, y))
    return path
}

extension CGMutablePath {
    fileprivate func line(_ x: CGFloat, _ y: CGFloat) -> Self {
        addLine(to: point(x, y))
        return self
    }
    fileprivate func curve(_ a: CGFloat, _ b: CGFloat, _ c: CGFloat, _ d: CGFloat, _ x: CGFloat, _ y: CGFloat) -> Self {
        addCurve(to: point(x, y), control1: point(a, b), control2: point(c, d))
        return self
    }
    fileprivate func closed() -> Self {
        closeSubpath()
        return self
    }
}

private func oval(_ x: CGFloat, _ y: CGFloat, _ w: CGFloat, _ h: CGFloat) -> CGPath {
    CGPath(ellipseIn: CGRect(x: x - w / 2, y: y - h / 2, width: w, height: h), transform: nil)
}

// The Lantern palette and golden orbit come from src/desktop/avatar.rs.
// Work in a 128-point, top-down coordinate system and rasterize each icon size.
private func render(_ pixels: Int) -> Data {
    let scale = CGFloat(pixels) / 128
    let tiny = pixels <= 32
    let canvas = CGContext(
        data: nil, width: pixels, height: pixels, bitsPerComponent: 8,
        bytesPerRow: 0, space: rgb, bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)!
    canvas.translateBy(x: 0, y: CGFloat(pixels))
    canvas.scaleBy(x: scale, y: -scale)
    canvas.setLineCap(.round)
    canvas.setLineJoin(.round)

    func fill(_ path: CGPath, _ tint: CGColor) {
        canvas.addPath(path)
        canvas.setFillColor(tint)
        canvas.fillPath()
    }
    func stroke(_ path: CGPath, _ width: CGFloat, _ tint: CGColor) {
        canvas.addPath(path)
        canvas.setStrokeColor(tint)
        canvas.setLineWidth(width)
        canvas.strokePath()
    }
    func shade(_ path: CGPath, _ colors: [Int], _ from: CGPoint, _ to: CGPoint) {
        let gradient = CGGradient(colorsSpace: rgb, colors: colors.map { color($0) } as CFArray, locations: nil)!
        canvas.saveGState()
        canvas.addPath(path)
        canvas.clip()
        canvas.drawLinearGradient(
            gradient, start: from, end: to, options: [.drawsBeforeStartLocation, .drawsAfterEndLocation])
        canvas.restoreGState()
    }
    func glow(_ x: CGFloat, _ y: CGFloat, _ radius: CGFloat, _ hex: Int, _ intensity: CGFloat) {
        let colors = [color(hex, intensity), color(hex, intensity * 0.38), color(hex, 0)]
        let gradient = CGGradient(colorsSpace: rgb, colors: colors as CFArray, locations: [0, 0.43, 1])!
        canvas.drawRadialGradient(
            gradient, startCenter: point(x, y), startRadius: 0,
            endCenter: point(x, y), endRadius: radius, options: [])
    }
    func star(_ x: CGFloat, _ y: CGFloat, _ r: CGFloat) {
        canvas.saveGState()
        canvas.translateBy(x: x, y: y)
        canvas.scaleBy(x: r * 0.8, y: r)
        let sparkle = path(0, -1).curve(0.14, -0.29, 0.2, -0.15, 1, 0)
            .curve(0.2, 0.15, 0.14, 0.29, 0, 1).curve(-0.14, 0.29, -0.2, 0.15, -1, 0)
            .curve(-0.2, -0.15, -0.14, -0.29, 0, -1).closed()
        fill(sparkle, color(0xffedb2))
        canvas.restoreGState()
    }

    // Leave optical padding for the Dock and soften the corners into a continuous curve.
    let tile = path(47, 12).line(81, 12).curve(106, 12, 115.5, 21.5, 115.5, 46.5)
        .line(115.5, 80.5).curve(115.5, 105.5, 106, 115, 81, 115)
        .line(47, 115).curve(22, 115, 12.5, 105.5, 12.5, 80.5)
        .line(12.5, 46.5).curve(12.5, 21.5, 22, 12, 47, 12).closed()
    canvas.saveGState()
    canvas.setShadow(offset: CGSize(width: 0, height: -2 * scale), blur: 3 * scale, color: color(0x001322, 0.42))
    fill(tile, color(0x10202b))
    canvas.restoreGState()
    canvas.addPath(tile)
    canvas.clip()
    shade(tile, [0x254b49, 0x102d32, 0x091822], point(24, 12), point(84, 108))
    glow(60, 56, 55, 0xffdd8b, 0.34)
    if !tiny {
        stroke(oval(62, 65, 86, 86), 0.37, color(0xe0ba6e, 0.47))
        for (x, y, r) in [(28.0, 37.0, 3.8), (91, 33, 4.9), (103, 55, 2.4), (21, 72, 2.4)] {
            glow(x, y, 2.6 * r, 0xffc563, 0.24)
            star(x, y, r)
        }
    }

    // Cloak and folds.
    let cloak = path(59, 73).curve(38, 74, 29, 89, 26, 101)
        .curve(34, 110, 77, 111, 94, 103).curve(91, 87, 79, 74, 59, 73).closed()
    shade(cloak, [0x5e9a7b, 0x316958, 0x193f3a], point(25, 87), point(80, 106))
    fill(path(59, 83).line(52, 108).line(78, 108).line(68, 87).closed(), color(0x0c302e, 0.65))
    fill(path(35, 105).curve(39, 99, 41, 95, 48, 93).line(44, 107).closed(), color(0x193f3a, 0.35))
    stroke(cloak, 0.9, color(0xe0ba6e, 0.58))

    // Hood. The right fold catches the warm light of the lantern.
    let hood = path(59, 22).curve(62, 20, 66, 22, 70, 25)
        .curve(85, 35, 95, 48, 95, 65).curve(95, 78, 84, 89, 67, 92)
        .curve(63, 93, 60, 94, 58, 94).curve(41, 92, 24, 84, 24, 66)
        .curve(24, 45, 43, 30, 59, 22).closed()
    shade(hood, [0x99c994, 0x56987b, 0x2f695d, 0x1f4542], point(38, 26), point(64, 91))
    fill(
        path(62, 22).curve(50, 39, 31, 44, 28, 66)
            .curve(27, 47, 45, 31, 62, 22).closed(), color(0xeaffbd, 0.23))
    fill(
        path(66, 24).curve(82, 44, 95, 63, 79, 85)
            .curve(102, 72, 96, 44, 66, 24).closed(), color(0x103334, 0.22))
    stroke(hood, tiny ? 2 : 1.2, color(0xf1d99c))
    let face = path(59, 42).curve(73, 42, 85, 56, 84, 69)
        .curve(83, 81, 71, 86, 59, 86).curve(45, 86, 34, 80, 34, 68)
        .curve(34, 54, 46, 42, 59, 42).closed()
    stroke(face, 4.9, color(0x102e2b, 0.55))
    shade(face, [0x091622, 0x101d27, 0x273030], point(54, 51), point(71, 86))
    stroke(face, 1.1, color(0xfbd489, 0.88))
    glow(59, 34, 9, 0xffdf83, 0.35)
    star(59, 34, tiny ? 6 : 4.9)
    for eyeX: CGFloat in [48, 70] {
        glow(eyeX, 64, 10, 0xffb937, 0.26)
        let eye = oval(eyeX, 64, tiny ? 8 : 5.7, tiny ? 10 : 8.6)
        shade(eye, [0xfffddd, 0xffcc65], point(eyeX, 60), point(eyeX, 68))
    }
    if !tiny {
        stroke(path(55, 74).curve(57, 76.7, 61, 76.7, 63, 74), 1.9, color(0xf3cf83))
        fill(oval(58, 94, 7, 7), color(0x1a3935))
        shade(oval(58, 94, 5.5, 5.5), [0xffedaa, 0xd7a04c], point(56, 92), point(60, 96))
    }

    // A brass lantern and its reflection on the cloak.
    glow(90, 88, 36, 0xffac30, 0.48)
    glow(92, 89, 20, 0xffba29, 0.72)
    let loop = path(85, 80).curve(80, 62, 104, 62, 99, 80)
    stroke(loop, 4.8, color(0x6b481f))
    stroke(loop, 2.6, color(0xffdf90))
    let glass = path(81, 81).line(103, 81).line(101, 100).line(83, 100).closed()
    stroke(glass, 4.5, color(0x8c5621))
    shade(glass, [0xffb525, 0xffec7c, 0xffc03b], point(92, 82), point(92, 99))
    stroke(glass, 1.7, color(0xffe099))
    let cap = path(79, 81).curve(79, 79, 87, 75, 92, 74)
        .curve(97, 75, 105, 79, 105, 81).curve(105, 83, 79, 83, 79, 81).closed()
    let foot = CGPath(
        roundedRect: CGRect(x: 80.5, y: 98.5, width: 23, height: 5.3), cornerWidth: 2.65, cornerHeight: 2.65,
        transform: nil)
    for piece in [cap, foot] {
        stroke(piece, 2, color(0x764b24))
        shade(piece, [0xc58739, 0xffffc2, 0xf5bc50, 0xc57d28], point(80, 76), point(104, 83))
    }
    glow(92, 91, 18, 0xffdf47, 0.68)
    glow(92, 91, 10, 0xffffcf, 1)
    star(92, 90.5, 7.9)
    stroke(tile, 1.6, color(0xecfff3, 0.19))
    return NSBitmapImageRep(cgImage: canvas.makeImage()!).representation(using: .png, properties: [:])!
}

guard CommandLine.arguments.count == 2, CommandLine.arguments[1].hasSuffix(".icns") else {
    FileHandle.standardError.write(Data("用法：swift make-icon.swift /path/to/Xideng.icns\n".utf8))
    exit(2)
}
let output = URL(fileURLWithPath: CommandLine.arguments[1])
let files = FileManager.default
let iconset = files.temporaryDirectory.appendingPathComponent(UUID().uuidString + ".iconset")
try files.createDirectory(at: iconset, withIntermediateDirectories: false)
defer { try? files.removeItem(at: iconset) }
for size in [16, 32, 128, 256, 512] {
    for scale in [1, 2] {
        let name = "icon_\(size)x\(size)\(scale == 2 ? "@2x" : "").png"
        try render(size * scale).write(to: iconset.appendingPathComponent(name))
    }
}
let convert = Process()
convert.executableURL = URL(fileURLWithPath: "/usr/bin/iconutil")
convert.arguments = ["-c", "icns", iconset.path, "-o", output.path]
try convert.run()
convert.waitUntilExit()
if convert.terminationStatus != 0 { throw CocoaError(.fileWriteUnknown) }
