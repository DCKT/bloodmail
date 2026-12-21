import CoreGraphics
import Foundation
import ImageIO

let iconset = URL(fileURLWithPath: CommandLine.arguments[1], isDirectory: true)
let sizes = [16, 32, 128, 256, 512]
let space = CGColorSpace(name: CGColorSpace.sRGB)!
let logoURL = URL(fileURLWithPath: CommandLine.arguments[2])
guard let source = CGImageSourceCreateWithURL(logoURL as CFURL, nil),
      let logo = CGImageSourceCreateImageAtIndex(source, 0, nil),
      logo.width == logo.height else {
    fatalError("Expected a square app logo at \(logoURL.path)")
}

for size in sizes {
    for scale in [1, 2] {
        let pixels = size * scale
        let image = CGContext(
            data: nil, width: pixels, height: pixels, bitsPerComponent: 8,
            bytesPerRow: 0, space: space, bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue
        )!
        image.interpolationQuality = .high
        image.draw(logo, in: CGRect(x: 0, y: 0, width: pixels, height: pixels))

        let suffix = scale == 2 ? "@2x" : ""
        let url = iconset.appendingPathComponent("icon_\(size)x\(size)\(suffix).png")
        let destination = CGImageDestinationCreateWithURL(url as CFURL, "public.png" as CFString, 1, nil)!
        CGImageDestinationAddImage(destination, image.makeImage()!, nil)
        guard CGImageDestinationFinalize(destination) else {
            fatalError("Could not write icon rendition")
        }
    }
}
