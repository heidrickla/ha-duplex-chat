// swift-tools-version: 6.0
import PackageDescription

let package = Package(
    name: "DuplexSDK",
    platforms: [.macOS(.v13), .iOS(.v16), .tvOS(.v16), .watchOS(.v9)],
    products: [.library(name: "DuplexSDK", targets: ["DuplexSDK"])],
    // No third-party dependencies: Foundation (FoundationNetworking on Linux) only.
    targets: [
        .target(name: "DuplexSDK"),
        .testTarget(name: "DuplexSDKTests", dependencies: ["DuplexSDK"]),
    ]
)
