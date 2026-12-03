// SPDX-License-Identifier: GPL-3.0-or-later
//
// Redraw the macOS icon source as Apple's icon grid.
//
//   swift docs/brand/switch-logo/tools/mac-app-icon.swift
//   (cd apps/desktop && npx tauri icon src-tauri/app-icon.png)
//
// macOS 26 (Tahoe) and later draw every app icon inside the system squircle
// and normalize art that does not fill it. An `.icns` whose switch floats on a
// transparent canvas is not in that shape, so the system shrinks it and sets it
// on a grey plate, which is what users see in the Dock once the app is not
// running. Apple's grid, unchanged since Big Sur, is a 1024 px canvas holding
// an opaque 824 px rounded square inset 100 px with a 185.4 px corner radius;
// older macOS versions draw that shape as the familiar Mac app icon and Tahoe
// masks it to its own squircle without adding anything.
//
// The switch is a 48 px pixel-art sprite, so it is scaled by a whole number and
// centered on its opaque bounds, keeping every source pixel a square block.

import AppKit
import Foundation

private let canvas = 1024.0
private let inset = 100.0
private let plate = 824.0
private let cornerRadius = 185.4
// Share of the plate's inner box the art may fill. The pixel grid snaps to an
// even factor, so the drawn art lands at or just under this.
private let artFill = 0.90
// Keep the art this far inside the plate's edge so the corners stay clear.
private let platePadding = 12.0

private let repo = URL(fileURLWithPath: CommandLine.arguments[0])
    .deletingLastPathComponent()
    .appendingPathComponent("../../../..")
    .standardizedFileURL
private let logoSrc = repo.appendingPathComponent("docs/brand/switch-logo/assets/logo.png")
private let out = repo.appendingPathComponent("apps/desktop/src-tauri/app-icon.png")

private func fail(_ message: String) -> Never {
    FileHandle.standardError.write(Data("mac-app-icon: \(message)\n".utf8))
    exit(1)
}

guard let logo = NSImage(contentsOf: logoSrc) else {
    fail("cannot open \(logoSrc.path)")
}
guard let source = NSBitmapImageRep(data: logo.tiffRepresentation!) else {
    fail("cannot decode \(logoSrc.path)")
}

// Bounds of the pixels that are not fully transparent, so the sprite is
// centered by its artwork rather than by its canvas.
private let logoW = source.pixelsWide
private let logoH = source.pixelsHigh
private var x0 = logoW, y0 = logoH, x1 = -1, y1 = -1
for y in 0..<logoH {
    for x in 0..<logoW where (source.colorAt(x: x, y: y)?.alphaComponent ?? 0) > 0 {
        x0 = min(x0, x); y0 = min(y0, y)
        x1 = max(x1, x); y1 = max(y1, y)
    }
}
if x1 < 0 { fail("the logo has no opaque pixels") }

let artW = x1 - x0 + 1
let artH = y1 - y0 + 1
// Whole number: the sprite is pixel art, so every source pixel stays a square
// block. Even, because the sprite's vertical center sits on a half pixel of its
// canvas and only an even factor keeps that offset whole. The factor is capped
// by both the requested fill and the plate's inner box, so the art never runs
// into the plate edge.
let room = plate - 2 * platePadding
let fit = min(artFill * room / Double(artW), room / Double(artH))
var factor = max(2, Int(fit.rounded(.down)))
factor -= factor % 2

guard let rep = NSBitmapImageRep(
    bitmapDataPlanes: nil, pixelsWide: Int(canvas), pixelsHigh: Int(canvas),
    bitsPerSample: 8, samplesPerPixel: 4, hasAlpha: true, isPlanar: false,
    colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0
) else { fail("cannot allocate the canvas") }

NSGraphicsContext.saveGraphicsState()
NSGraphicsContext.current = NSGraphicsContext(bitmapImageRep: rep)
NSGraphicsContext.current?.imageInterpolation = .none

let shape = NSBezierPath(
    roundedRect: NSRect(x: inset, y: inset, width: plate, height: plate),
    xRadius: cornerRadius, yRadius: cornerRadius
)
let plateColor = NSColor.white
plateColor.setFill()
shape.fill()

let drawW = logo.size.width * CGFloat(factor)
let drawH = logo.size.height * CGFloat(factor)
let cx = (Double(x0) + Double(x1) + 1) / 2
// `y` counts rows from the top; the drawing origin comes from the bottom.
let cy = (Double(y0) + Double(y1) + 1) / 2
logo.draw(
    in: NSRect(
        x: canvas / 2 - cx * Double(factor),
        y: canvas / 2 - (Double(logoH) - cy) * Double(factor),
        width: drawW, height: drawH
    ),
    from: .zero, operation: .sourceOver, fraction: 1, respectFlipped: false,
    hints: [.interpolation: NSImageInterpolation.none.rawValue]
)

NSGraphicsContext.restoreGraphicsState()
try! rep.representation(using: .png, properties: [:])!.write(to: out)

print("wrote \(out.path): \(Int(canvas)) px canvas, \(Int(plate)) px plate, art \(artW * factor) px wide (\(factor)x)")
