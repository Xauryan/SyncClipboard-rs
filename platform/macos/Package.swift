// swift-tools-version: 5.9
import PackageDescription

let package = Package(
    name: "SyncClipboard",
    platforms: [.macOS(.v13)],
    targets: [
        .systemLibrary(name: "CScUI"),
        .executableTarget(name: "SyncClipboard", dependencies: ["CScUI"])
    ]
)
