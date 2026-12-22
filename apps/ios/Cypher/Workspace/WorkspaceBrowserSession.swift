// Data source for one Files / Changes sheet: host RPCs (or the demo dataset)
// bound to a single chat's device, checkout and account.

import Foundation
import UIKit

enum WorkspaceBrowserError: LocalizedError {
    case unavailable, contextChanged, invalidPath, missingDirectory, tooLarge, changedWhileReading
    var errorDescription: String? {
        switch self {
        case .unavailable: "Connect to this session's device to browse its files."
        case .contextChanged: "The account, device or checkout changed. Reopen Files / Changes."
        case .invalidPath: "This path is not available in the file browser."
        case .missingDirectory:
            "This session has no working directory. Open a session in a project or worktree to browse files."
        case .tooLarge: "This file is too large to preview on iPhone."
        case .changedWhileReading: "The file changed while it was loading. Refresh to try again."
        }
    }
}

/// Which diff a Changes document shows: the checkout's working tree, or a
/// recorded round's (its start and end trees, read in the `trees` mode).
enum WorkspaceChangesScope: Hashable {
    case working
    case round(TurnChanges)
}

/// Where a file reference or link landed in the checkout.
enum WorkspaceResolution: Equatable {
    /// A file, relative to the checkout root.
    case file(String)
    case directory(String)
    /// Several files end in the reference; the reader picks.
    case ambiguous([String])
    /// Nothing at the path, and no file ending in it.
    case missing(String)
    /// The path lies outside the session's checkout (absolute).
    case outside(String)
}

/// One sheet owns one device/checkout/account context. Nothing falls back to
/// the phone's filesystem, a different device, or another account's cache.
@MainActor
final class WorkspaceBrowserSession {
    let chat: Chat
    private let model: AppModel
    private let workspace: WorkspaceStore?
    private let demo: DemoDataset?
    private var isDemo: Bool { demo != nil }

    init(model: AppModel, chat: Chat) {
        self.model = model
        self.chat = chat
        workspace = model.workspace
        demo = model.demo
    }

    private func check() throws {
        guard !Task.isCancelled else { throw CancellationError() }
        guard model.workspace === workspace, model.demo === demo,
            let current = model.chat(id: chat.id), current.deviceId == chat.deviceId,
            current.cwd == chat.cwd
        else { throw WorkspaceBrowserError.contextChanged }
        guard let cwd = chat.cwd, !cwd.isEmpty else { throw WorkspaceBrowserError.missingDirectory }
    }

    private func call<T: Decodable & Sendable>(
        _ method: String, path: String? = nil, extra: [String: Any] = [:]
    ) async throws -> T {
        try check()
        guard let workspace else { throw WorkspaceBrowserError.unavailable }
        var params: [String: Any] = ["chatId": chat.id, "cwd": chat.cwd ?? ""]
        params.merge(extra) { _, new in new }
        if let path {
            guard WorkspaceFilePath.valid(path) else { throw WorkspaceBrowserError.invalidPath }
            params["path"] = path
        }
        let result: T = try await workspace.workspaceBrowserCall(
            deviceId: chat.deviceId,
            method: method, params: params)
        try check()
        return result
    }

    func directory(_ path: String) async throws -> WorkspaceDirectory {
        try check()
        if isDemo {
            guard WorkspaceFilePath.valid(path), let entries = Self.demoTree[path] else {
                throw WorkspaceBrowserError.invalidPath
            }
            return WorkspaceDirectory(entries: entries, truncated: false)
        }
        return try await call("ListWorkspaceFiles", path: path)
    }

    func file(
        _ path: String, rootSpaceId: String? = nil, rootGrantId: String? = nil
    ) async throws -> WorkspaceFileContent {
        try check()
        guard WorkspaceFilePath.valid(path, allowRoot: false) else { throw WorkspaceBrowserError.invalidPath }
        if isDemo {
            if let data = Self.demoBytes(path) {
                return WorkspaceFileContent(text: nil, bytes: UInt64(data.count), binary: true, truncated: false)
            }
            guard let text = Self.demoText(path) else { throw WorkspaceBrowserError.invalidPath }
            return WorkspaceFileContent(text: text, bytes: UInt64(text.utf8.count), binary: false, truncated: false)
        }
        return try await call(
            "ReadWorkspaceFile", path: path, extra: Self.rootParams(rootSpaceId: rootSpaceId, rootGrantId: rootGrantId))
    }

    func changes(_ scope: WorkspaceChangesScope = .working) async throws -> WorkspaceChanges {
        try check()
        if isDemo {
            return WorkspaceChanges(
                checkoutId: "demo", deviceId: chat.deviceId, cwd: chat.cwd ?? "",
                patch: Self.demoPatch,
                files: [
                    .init(path: "Sources/Example.swift", status: "modified", additions: 2, deletions: 2, binary: false),
                    .init(path: "README.md", status: "modified", additions: 1, deletions: 1, binary: false),
                ],
                additions: 3, deletions: 3, truncated: false, checksum: "demo", updatedAt: "Demo snapshot")
        }
        let result: WorkspaceChanges = try await call("GetCheckoutDiff", extra: Self.modeParams(scope))
        guard result.deviceId == chat.deviceId else { throw WorkspaceBrowserError.contextChanged }
        return result
    }

    /// A round's diff reads back from its tree pair; the host passes only
    /// full object ids on to git.
    private static func modeParams(_ scope: WorkspaceChangesScope) -> [String: Any] {
        switch scope {
        case .working: ["mode": "working"]
        case .round(let changes): ["mode": "trees", "baseTree": changes.base, "targetTree": changes.head]
        }
    }

    func diffSources(
        snapshot: WorkspaceChanges, path: String, scope: WorkspaceChangesScope = .working
    ) async throws -> WorkspaceDiffSources {
        try check()
        guard snapshot.deviceId == chat.deviceId, !snapshot.truncated,
            snapshot.files.contains(where: { $0.path == path && !$0.binary }),
            WorkspaceFilePath.valid(path, allowRoot: false)
        else {
            throw WorkspaceDiffContextError.unavailable
        }
        if isDemo {
            let old = path == "README.md" ? "# Demo workspace\n\nFile browsing.\n" : Self.demoSource(new: false)
            let new =
                path == "README.md" ? "# Demo workspace\n\nRead-only file browsing.\n" : Self.demoSource(new: true)
            return try WorkspaceDiffSources(
                diffChecksum: "demo", oldText: old, newText: new,
                binary: false, truncated: false, stale: false
            ).validated(checksum: snapshot.checksum)
        }
        guard let workspace else { throw WorkspaceBrowserError.unavailable }
        var params: [String: Any] = [
            "checkoutId": snapshot.checkoutId, "cwd": snapshot.cwd, "chatId": chat.id,
            "path": path, "diffChecksum": snapshot.checksum,
        ]
        params.merge(Self.modeParams(scope)) { _, new in new }
        let result: WorkspaceDiffSources = try await workspace.workspaceBrowserCall(
            deviceId: chat.deviceId, method: "GetCheckoutFileDiffText", params: params)
        try check()
        return try result.validated(checksum: snapshot.checksum)
    }

    /// A file's raw bytes (image previews), read a slice at a time through
    /// `ReadWorkspaceFileChunk`. Refused past `limit`, and when the file is
    /// rewritten while it loads.
    func fileBytes(
        _ path: String, limit: UInt64 = 24 * 1024 * 1024, rootSpaceId: String? = nil, rootGrantId: String? = nil
    ) async throws -> Data {
        try await fileRead(path, limit: limit, head: false, rootSpaceId: rootSpaceId, rootGrantId: rootGrantId).data
    }

    /// A file's bytes and its whole size. `head`: only its first `limit`
    /// bytes (a table preview), never refused for its size; else the whole
    /// file, refused past `limit`.
    func fileRead(
        _ path: String, limit: UInt64, head: Bool, rootSpaceId: String? = nil, rootGrantId: String? = nil
    ) async throws -> (data: Data, size: UInt64) {
        try check()
        guard WorkspaceFilePath.valid(path, allowRoot: false) else { throw WorkspaceBrowserError.invalidPath }
        if isDemo {
            guard let data = Self.demoBytes(path) ?? Self.demoText(path).map({ Data($0.utf8) }) else {
                throw WorkspaceBrowserError.invalidPath
            }
            let size = UInt64(data.count)
            if head { return (data.prefix(Int(min(limit, size))), size) }
            guard size <= limit else { throw WorkspaceBrowserError.tooLarge }
            return (data, size)
        }
        struct Chunk: Decodable, Sendable {
            var data: String
            var nextOffset: UInt64
            var bytes: UInt64
            var done: Bool
            var modifiedMs: Int64?
        }
        var data = Data()
        var offset: UInt64 = 0
        var modified: Int64?
        let root = Self.rootParams(rootSpaceId: rootSpaceId, rootGrantId: rootGrantId)
        while true {
            let chunk: Chunk = try await call(
                "ReadWorkspaceFileChunk", path: path, extra: root.merging(["offset": offset]) { _, new in new })
            guard head || chunk.bytes <= limit else { throw WorkspaceBrowserError.tooLarge }
            if offset > 0, chunk.modifiedMs != modified { throw WorkspaceBrowserError.changedWhileReading }
            modified = chunk.modifiedMs
            guard let slice = Data(base64Encoded: chunk.data) else { throw WorkspaceBrowserError.unavailable }
            data.append(slice)
            if head, UInt64(data.count) >= limit { return (data.prefix(Int(limit)), chunk.bytes) }
            if chunk.done { return (data, chunk.bytes) }
            guard chunk.nextOffset > offset else { throw WorkspaceBrowserError.unavailable }
            offset = chunk.nextOffset
        }
    }

    /// Root-routing RPC parameters: `rootGrantId` and `rootSpaceId` are
    /// mutually exclusive (`rootGrantId` takes precedence if both were passed).
    nonisolated static func rootParams(rootSpaceId: String? = nil, rootGrantId: String? = nil) -> [String: Any] {
        if let rootGrantId { return ["rootGrantId": rootGrantId] }
        if let rootSpaceId { return ["rootSpaceId": rootSpaceId] }
        return [:]
    }

    // MARK: Images

    /// rpc `ChatFileRoot`: a folder the chat's files may be read in.
    struct FileRoot: Decodable, Equatable, Sendable {
        /// nil for the chat's own folder or a session-scoped read-only grant;
        /// a granted project's space id otherwise.
        var spaceId: String? = nil
        /// Session-scoped read-only grant id (`GrantChatReadRoot`); nil for
        /// the default root and granted workspace projects.
        var grantId: String? = nil
        /// True for session-scoped read-only folder grants; omitted by older hosts.
        var readOnly: Bool? = nil
        var name: String
        /// Canonical absolute folder on the host.
        var path: String

        var isReadOnly: Bool { readOnly == true || grantId != nil }
    }

    /// Which host root a candidate addresses on read RPCs.
    enum RootTarget: Equatable, Sendable {
        /// The chat's own folder (omit both `rootSpaceId` and `rootGrantId`).
        case defaultRoot
        /// A workspace's granted project (`rootSpaceId`).
        case space(String)
        /// A session-scoped read-only folder grant (`rootGrantId`).
        case grant(String)

        var spaceId: String? {
            if case .space(let id) = self { return id }
            return nil
        }

        var grantId: String? {
            if case .grant(let id) = self { return id }
            return nil
        }
    }

    private struct RootCacheKey: Hashable {
        let workspaceId: ObjectIdentifier
        let scope: String
    }

    private static var cachedRoots: [RootCacheKey: (roots: [FileRoot], at: Date)] = [:]
    private static var inFlightRoots: [RootCacheKey: Task<[FileRoot]?, Never>] = [:]
    private static var rootGenerations: [RootCacheKey: UInt64] = [:]

    private var rootCacheKey: RootCacheKey? {
        guard let workspace, !isDemo else { return nil }
        return RootCacheKey(
            workspaceId: ObjectIdentifier(workspace),
            scope: "\(chat.deviceId)\u{1}\(chat.id)\u{1}\(chat.cwd ?? "")")
    }

    /// The folders the chat may read (`ListChatFileRoots`): its own, a
    /// workspace's granted projects, and persisted session-scoped read-only
    /// grants. Just the chat's folder for a host that can't say.
    func fileRoots(fresh: Bool = false) async -> [FileRoot] {
        guard !isDemo, (try? check()) != nil else { return [] }
        guard let key = rootCacheKey else { return [] }
        if !fresh, let hit = Self.cachedRoots[key], hit.at.timeIntervalSinceNow > -60 {
            return hit.roots
        }
        if !fresh, let running = Self.inFlightRoots[key] {
            return await running.value ?? []
        }
        let generation = Self.rootGenerations[key, default: 0]
        let task = Task<[FileRoot]?, Never> { [self] in
            try? await call("ListChatFileRoots")
        }
        Self.inFlightRoots[key] = task
        let fetched = await task.value
        if Self.inFlightRoots[key] == task {
            Self.inFlightRoots[key] = nil
        }
        if let fetched {
            if Self.rootGenerations[key, default: 0] == generation {
                Self.cachedRoots[key] = (fetched, Date())
            }
            return fetched
        }
        return Self.cachedRoots[key]?.roots ?? []
    }

    /// Browsable (writable) roots only: excludes session-scoped `readOnly`
    /// grants so Files and Changes root pickers never show granted read-only
    /// folders.
    nonisolated static func browsableRoots(from roots: [FileRoot]) -> [FileRoot] {
        roots.filter { !$0.isReadOnly }
    }

    func browsableFileRoots() async -> [FileRoot] {
        Self.browsableRoots(from: await fileRoots())
    }

    /// Persist a session-scoped read-only folder grant on this chat's host
    /// (`GrantChatReadRoot`), refresh the cached roots, and return the chat's
    /// updated file roots.
    func grantReadRoot(path: String) async throws -> [FileRoot] {
        try check()
        guard !isDemo, let workspace else { throw WorkspaceBrowserError.unavailable }
        let trimmed = path.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty, !trimmed.contains("\0") else { throw WorkspaceBrowserError.invalidPath }
        let roots: [FileRoot] = try await workspace.workspaceBrowserCall(
            deviceId: chat.deviceId,
            method: "GrantChatReadRoot",
            params: ["chatId": chat.id, "path": trimmed])
        try check()
        if let key = rootCacheKey {
            Self.rootGenerations[key, default: 0] &+= 1
            Self.cachedRoots[key] = (roots, Date())
        }
        return roots
    }

    /// Where a chat image's local path resolves (`ImageSource.Context`): the
    /// chat's folder as written, then each folder it may read (including
    /// session-scoped read-only grants and macOS `/tmp` ↔ `/private/tmp`,
    /// `/var` ↔ `/private/var` aliases).
    func imageContext() async -> ImageSource.Context {
        let cwd = chat.cwd ?? ""
        let roots = await fileRoots()
        return Self.imageContext(cwd: cwd, fileRoots: roots)
    }

    nonisolated static func imageContext(cwd: String, roots: [String]) -> ImageSource.Context {
        let home = roots.first.flatMap { inferHome(cwd: cwd, canonicalRoot: $0) }
        return buildImageContext(cwd: cwd, rootPaths: roots, home: home)
    }

    nonisolated static func imageContext(cwd: String, fileRoots: [FileRoot]) -> ImageSource.Context {
        let defaultRoot = fileRoots.first(where: { !$0.isReadOnly && $0.spaceId == nil })
        let home = defaultRoot.flatMap { inferHome(cwd: cwd, canonicalRoot: $0.path) }
        return buildImageContext(cwd: cwd, rootPaths: fileRoots.map(\.path), home: home)
    }

    private nonisolated static func buildImageContext(
        cwd: String, rootPaths: [String], home: String?
    ) -> ImageSource.Context {
        var all: [String] = []
        func appendWithAlias(_ path: String) {
            guard !path.isEmpty else { return }
            if !all.contains(path) { all.append(path) }
            if let alias = ImageSource.macOSPathAlias(path), !all.contains(alias) {
                all.append(alias)
            }
        }
        appendWithAlias(cwd)
        for root in rootPaths { appendWithAlias(root) }
        return ImageSource.Context(cwd: cwd.isEmpty ? nil : cwd, roots: all, home: home)
    }

    /// Infer the remote host's home directory when `cwd` starts with `~/` (or
    /// equals `~`) and `canonicalRoot` is the canonical default root returned
    /// by `ListChatFileRoots` (matching desktop `roots::infer_home`).
    nonisolated static func inferHome(cwd: String, canonicalRoot: String) -> String? {
        let cwd = trimRoot(cwd)
        let root = trimRoot(canonicalRoot)
        guard root.hasPrefix("/") else { return nil }
        if cwd == "~" { return root }
        guard cwd.hasPrefix("~/") else { return nil }
        let suffix = String(cwd.dropFirst())
        guard root.hasSuffix(suffix) else { return nil }
        let home = String(root.dropLast(suffix.count))
        return (home.hasPrefix("/") && home.count > 1) ? home : nil
    }

    /// One candidate's bytes: in the chat's own folder, a granted project, or
    /// a session-scoped read-only folder grant.
    func imageBytes(_ candidate: ImageSource.Candidate) async throws -> Data {
        let target = try await rootTarget(of: candidate)
        return try await fileBytes(
            candidate.path, limit: ImageSource.maxBytes, rootSpaceId: target.spaceId, rootGrantId: target.grantId)
    }

    /// One candidate's bytes for a file preview (`TranscriptImageFiles.preview`),
    /// with the file's whole size.
    func previewBytes(
        _ candidate: ImageSource.Candidate, limit: UInt64, head: Bool
    ) async throws -> (data: Data, size: UInt64) {
        let target = try await rootTarget(of: candidate)
        return try await fileRead(
            candidate.path, limit: limit, head: head, rootSpaceId: target.spaceId, rootGrantId: target.grantId)
    }

    /// The host root a candidate addresses: `.defaultRoot` for the chat's own
    /// folder, `.space` for a workspace's granted project (`rootSpaceId`), or
    /// `.grant` for a session-scoped read-only grant (`rootGrantId`). Throws
    /// `ImageLoadError.outside` for any other.
    private func rootTarget(of candidate: ImageSource.Candidate) async throws -> RootTarget {
        let cwd = chat.cwd ?? ""
        let roots = await fileRoots()
        do {
            return try Self.resolveRoot(of: candidate, cwd: cwd, roots: roots)
        } catch ImageLoadError.outside {
            guard !isDemo else {
                throw ImageLoadError.outside(Self.joinPath(root: candidate.root, path: candidate.path))
            }
            let fresh = await fileRoots(fresh: true)
            return try Self.resolveRoot(of: candidate, cwd: cwd, roots: fresh)
        }
    }

    nonisolated static func resolveRoot(
        of candidate: ImageSource.Candidate, cwd: String, roots: [FileRoot]
    ) throws -> RootTarget {
        let targetRoot = trimRoot(candidate.root)
        // Exact path match first, then macOS /private/{tmp,var} <-> /{tmp,var} alias match.
        let matched =
            roots.first(where: { trimRoot($0.path) == targetRoot })
            ?? roots.first(where: { ImageSource.sameFolder($0.path, targetRoot) })
        if let matched {
            if let grantId = matched.grantId { return .grant(grantId) }
            if matched.readOnly == true {
                throw ImageLoadError.outside(joinPath(root: targetRoot, path: candidate.path))
            }
            if let spaceId = matched.spaceId { return .space(spaceId) }
            return .defaultRoot
        }
        if !cwd.isEmpty {
            let normalizedCwd = cwd.hasPrefix("/") ? ImageSource.normalize(cwd) : trimRoot(cwd)
            if targetRoot == trimRoot(cwd) || ImageSource.sameFolder(targetRoot, normalizedCwd) {
                return .defaultRoot
            }
            if let home = imageContext(cwd: cwd, fileRoots: roots).home {
                let expanded = cwd == "~" ? home : ImageSource.normalize(home + cwd.dropFirst())
                if ImageSource.sameFolder(targetRoot, expanded) { return .defaultRoot }
            }
        }
        throw ImageLoadError.outside(joinPath(root: targetRoot, path: candidate.path))
    }

    private nonisolated static func trimRoot(_ path: String) -> String {
        if path == "/" { return "/" }
        var out = path
        while out.hasSuffix("/") { out.removeLast() }
        return out
    }

    private nonisolated static func joinPath(root: String, path: String) -> String {
        let base = trimRoot(root)
        if path.isEmpty { return base }
        if base == "/" { return "/\(path)" }
        return "\(base)/\(path)"
    }

    /// Where a reference or link a reply wrote lands in this checkout
    /// (code_ref.rs `resolve`): the path is read at the checkout root first,
    /// then found by the file search among paths ending in it. A bare name
    /// is first read as the one longer path of that name the reply cites.
    func resolve(_ reference: WorkspaceReference) async throws -> WorkspaceResolution {
        try check()
        let written = reference.expandedPath
        let relative: String
        switch FileLink.resolve(written, cwd: chat.cwd ?? "") {
        case .success(let path): relative = path
        case .failure(let outside): return .outside(outside.path)
        }
        if relative.isEmpty { return .directory("") }
        guard WorkspaceFilePath.valid(relative, allowRoot: false) else { return .missing(relative) }
        if reference.dir {
            _ = try await directory(relative)
            return .directory(relative)
        }
        do {
            _ = try await file(relative)
            return .file(relative)
        } catch let error as RelayError {
            // The device itself is out of reach: a search would fail the same.
            if case .rpc = error {} else { throw error }
        } catch is CancellationError {
            throw CancellationError()
        } catch WorkspaceBrowserError.contextChanged {
            throw WorkspaceBrowserError.contextChanged
        } catch {}
        // A folder written without its trailing slash.
        if (try? await directory(relative)) != nil { return .directory(relative) }
        // An absolute path inside the checkout means exactly that file.
        if written.hasPrefix("/") { return .missing(relative) }
        var wanted = Substring(written)
        while wanted.hasPrefix("./") || wanted.hasPrefix("../") {
            wanted = wanted.drop { $0 == "." }.dropFirst()
        }
        let matches =
            isDemo
            ? Self.demoTree.flatMap { dir, entries in
                entries.map { FileSearchMatch(path: dir.isEmpty ? $0.name : "\(dir)/\($0.name)", isDir: $0.isDir) }
            }
            : try await model.searchFiles(
                MentionScope.Files(deviceId: chat.deviceId, chatId: chat.id), query: String(wanted))
        try check()
        var found: [String] = []
        for hit in matches where !hit.isDir && (hit.path == wanted || hit.path.hasSuffix("/" + wanted)) {
            if hit.path != relative, !found.contains(hit.path) { found.append(hit.path) }
        }
        switch found.count {
        case 0: return .missing(relative)
        case 1: return .file(found[0])
        default: return .ambiguous(found)
        }
    }

    // MARK: Demo checkout

    private static let demoTree: [String: [WorkspaceFileEntry]] = [
        "": [
            .init(name: "Sources", isDir: true), .init(name: "notes", isDir: true),
            .init(name: "README.md", isDir: false),
        ],
        "Sources": [.init(name: "Example.swift", isDir: false), .init(name: "ReaderExample.swift", isDir: false)],
        "notes": [
            .init(name: "guide.md", isDir: false), .init(name: "page.html", isDir: false),
            .init(name: "diagram.svg", isDir: false), .init(name: "icon.png", isDir: false),
            .init(name: "latency.csv", isDir: false), .init(name: "regions.tsv", isDir: false),
            .init(name: "report.pdf", isDir: false), .init(name: "demo.mp4", isDir: false),
            .init(name: "prototype.html", isDir: false), .init(name: "screenshot.png", isDir: false),
            .init(name: "banner.png", isDir: false), .init(name: "summary.pdf", isDir: false),
        ],
    ]

    private static func demoText(_ path: String) -> String? {
        switch path {
        case "README.md": "# Demo workspace\n\nRead-only file browsing.\n"
        case "Sources/Example.swift": demoSource(new: true)
        case "Sources/ReaderExample.swift": readerExample
        case "notes/guide.md":
            """
            # Reading files on iPhone

            Markdown opens **rendered**, with a Source view a tap away.

            - HTML and SVG open as pages
            - Images show fitted, with their size
            - Everything else opens as code

            ```swift
            let message = "Hello from Cypher"
            ```

            """
        case "notes/page.html":
            """
            <!doctype html>
            <html><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
            <title>Demo page</title>
            <style>body{font:16px -apple-system,sans-serif;margin:24px}h1{color:#6366f1}</style></head>
            <body><h1>Demo page</h1><p>An HTML file from the checkout, opened as a page.</p></body></html>

            """
        case "notes/diagram.svg":
            """
            <svg xmlns="http://www.w3.org/2000/svg" width="240" height="120" viewBox="0 0 240 120">
              <rect x="8" y="8" width="96" height="48" rx="10" fill="#6366f1"/>
              <rect x="136" y="64" width="96" height="48" rx="10" fill="#16a34a"/>
              <path d="M104 32 C 140 32, 140 88, 136 88" stroke="#888" stroke-width="3" fill="none"/>
            </svg>

            """
        case "notes/latency.csv": DemoDataset.latencyCSV
        case "notes/regions.tsv": DemoDataset.regionsTSV
        case "notes/prototype.html": DemoDataset.prototypeHTML
        default: nil
        }
    }

    /// The demo checkout's binary files: small generated PNGs (an icon, a
    /// phone screenshot, a wide banner), a five-page and a one-page PDF drawn
    /// here and the
    /// bundled three-second clip.
    static func demoBytes(_ path: String) -> Data? {
        switch path {
        case "notes/report.pdf": return DemoDataset.reportPDF()
        case "notes/summary.pdf": return DemoDataset.reportPDF(pages: 1)
        case "notes/screenshot.png": return demoScreenshot()
        case "notes/banner.png": return demoBanner()
        case "notes/demo.mp4":
            return Bundle.main.url(forResource: "demo-clip", withExtension: "mp4").flatMap { try? Data(contentsOf: $0) }
        default: break
        }
        guard path == "notes/icon.png" else { return nil }
        let format = UIGraphicsImageRendererFormat()
        format.scale = 1
        let renderer = UIGraphicsImageRenderer(size: CGSize(width: 96, height: 96), format: format)
        return renderer.pngData { _ in
            UIColor.systemIndigo.setFill()
            UIBezierPath(roundedRect: CGRect(x: 0, y: 0, width: 96, height: 96), cornerRadius: 22).fill()
            UIColor.white.setFill()
            UIBezierPath(ovalIn: CGRect(x: 28, y: 28, width: 40, height: 40)).fill()
        }
    }

    /// `notes/screenshot.png`: a 390 × 844 phone screen (taller than 4:5): a
    /// title, list rows, and a tab bar at the bottom a cropped preview cuts.
    private static func demoScreenshot() -> Data {
        let size = CGSize(width: 390, height: 844)
        let format = UIGraphicsImageRendererFormat()
        format.scale = 1
        return UIGraphicsImageRenderer(size: size, format: format).pngData { _ in
            UIColor(white: 0.97, alpha: 1).setFill()
            UIRectFill(CGRect(origin: .zero, size: size))
            let title: [NSAttributedString.Key: Any] = [
                .font: UIFont.systemFont(ofSize: 32, weight: .bold), .foregroundColor: UIColor.black,
            ]
            let row: [NSAttributedString.Key: Any] = [
                .font: UIFont.systemFont(ofSize: 17), .foregroundColor: UIColor.black,
            ]
            ("9:41" as NSString).draw(at: CGPoint(x: 32, y: 16), withAttributes: row)
            ("Regions" as NSString).draw(at: CGPoint(x: 20, y: 96), withAttributes: title)
            let colors: [UIColor] = [.systemGreen, .systemGreen, .systemOrange, .systemGreen, .systemBlue]
            for (index, name) in ["eu-west", "us-east", "ap-south", "us-west", "sa-east"].enumerated() {
                let y = 160 + CGFloat(index) * 64
                UIColor.white.setFill()
                UIBezierPath(roundedRect: CGRect(x: 16, y: y, width: 358, height: 56), cornerRadius: 12).fill()
                colors[index].setFill()
                UIBezierPath(ovalIn: CGRect(x: 32, y: y + 18, width: 20, height: 20)).fill()
                (name as NSString).draw(at: CGPoint(x: 66, y: y + 17), withAttributes: row)
            }
            UIColor(white: 0.9, alpha: 1).setFill()
            UIRectFill(CGRect(x: 0, y: 760, width: 390, height: 84))
            ("Tab bar (cropped off in the preview)" as NSString).draw(
                at: CGPoint(x: 52, y: 786), withAttributes: row)
        }
    }

    /// `notes/banner.png`: a 1200 × 120 strip (10:1).
    private static func demoBanner() -> Data {
        let size = CGSize(width: 1200, height: 120)
        let format = UIGraphicsImageRendererFormat()
        format.scale = 1
        return UIGraphicsImageRenderer(size: size, format: format).pngData { context in
            let colors = [UIColor.systemIndigo.cgColor, UIColor.systemTeal.cgColor] as CFArray
            if let gradient = CGGradient(colorsSpace: CGColorSpaceCreateDeviceRGB(), colors: colors, locations: nil) {
                context.cgContext.drawLinearGradient(
                    gradient, start: .zero, end: CGPoint(x: size.width, y: 0), options: [])
            }
            let text: [NSAttributedString.Key: Any] = [
                .font: UIFont.systemFont(ofSize: 56, weight: .heavy), .foregroundColor: UIColor.white,
            ]
            ("Cypher 0.4.8" as NSString).draw(at: CGPoint(x: 40, y: 24), withAttributes: text)
        }
    }

    static func demoSource(new: Bool) -> String {
        var lines = (1...60).map { "let value\($0) = \($0)" }
        lines[0] = "import Foundation"
        lines[19] = new ? "let message = \"Hello from Cypher\"" : "let message = \"Hello\""
        lines[44] = new ? "let enabled = true" : "let enabled = false"
        return lines.joined(separator: "\n") + "\n"
    }

    static let readerExample = #"""
        import Foundation

        // A small workspace summary.
        struct WorkspaceSummary: Codable {
            let name: String
            let fileCount: Int
            let updatedAt: Date

            var isEmpty: Bool {
                fileCount == 0
            }

            var detail: String {
                "\(name) · \(fileCount) files"
            }
        }

        let caption = "Read source with the same quiet colors as Changes. Long lines keep their indentation, or wrap to fit when you choose Wrap lines."

        enum PreviewMode: String {
            case code
            case plainText
        }

        func summary(for names: [String]) -> String {
            let visible = names
                .filter { !$0.hasPrefix(".") }
                .sorted()

            guard !visible.isEmpty else {
                return "No files"
            }

            return visible.joined(separator: ", ")
        }

        // Unicode remains intact: 你好 · café · 🌿
        let limit = 256 * 1024
        let mode: PreviewMode = .code
        """# + "\n"

    private static var demoPatch: String {
        let old = demoSource(new: false).split(separator: "\n").map(String.init)
        let new = demoSource(new: true).split(separator: "\n").map(String.init)
        var patch =
            "diff --git a/Sources/Example.swift b/Sources/Example.swift\n--- a/Sources/Example.swift\n+++ b/Sources/Example.swift\n"
        for start in [17, 42] {
            patch += "@@ -\(start),7 +\(start),7 @@\n"
            for index in start - 1..<start + 6 {
                patch += old[index] == new[index] ? " \(old[index])\n" : "-\(old[index])\n+\(new[index])\n"
            }
        }
        return patch
            + "diff --git a/README.md b/README.md\n--- a/README.md\n+++ b/README.md\n@@ -1,3 +1,3 @@\n # Demo workspace\n \n-File browsing.\n+Read-only file browsing.\n"
    }

    /// Git prunes the unreferenced trees a round is recorded against
    /// (`git gc`, two weeks by default; changes/render.rs `is_missing_object`).
    static func isMissingSnapshot(_ error: Error) -> Bool {
        guard case RelayError.rpc(let message) = error else { return false }
        return ["bad object", "invalid object", "not a tree object", "unknown revision"]
            .contains { message.contains($0) }
    }

    static func errorMessage(_ error: Error, scope: WorkspaceChangesScope = .working) -> String {
        if case .round = scope, isMissingSnapshot(error) {
            return "This turn's snapshot is no longer in the repository."
        }
        if case .round = scope, case RelayError.rpc(let message) = error,
            message.localizedCaseInsensitiveContains("unknown method")
                || message.contains("baseTree")
        {
            return "This session's device is running an older Cypher. Update it to view turn diffs."
        }
        if case RelayError.rpc(let message) = error,
            message.localizedCaseInsensitiveContains("unknown method"),
            message.contains("Workspace")
        {
            return
                "Update this session's remote Cypher engine to use Files. No terminal commands were used as a fallback."
        }
        return error.localizedDescription
    }
}
