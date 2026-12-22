import UIKit
import XCTest
@testable import Cypher

@MainActor
final class WorkspaceFilesTests: XCTestCase {
    private func snapshot(_ patch: String, files: [WorkspaceChange]) -> WorkspaceChanges {
        WorkspaceChanges(
            checkoutId: "checkout", deviceId: "host", cwd: "/repo", patch: patch,
            files: files, additions: 1, deletions: 1, truncated: false,
            checksum: "sha", updatedAt: "snapshot")
    }

    func testPathsNeverEscapeTheCheckoutOrEnterGitMetadata() {
        for path in [
            "/etc/passwd", "../x", "src/../../x", "src/./x", "src//x",
            ".git/config", "src/.git/config", ".GIT/config", "src/.Git/config", "a\0b",
        ] {
            XCTAssertFalse(WorkspaceFilePath.valid(path), path)
        }
        XCTAssertTrue(WorkspaceFilePath.valid(""))
        XCTAssertFalse(WorkspaceFilePath.valid("", allowRoot: false))
        XCTAssertEqual(WorkspaceFilePath.child("hello world.swift", in: "src"), "src/hello world.swift")
        XCTAssertNil(WorkspaceFilePath.child("../escape", in: "src"))
        XCTAssertNil(WorkspaceFilePath.child(".git", in: ""))
    }

    func testPerFileDiffUsesCompletePathsAndKeepsSnapshotBoundaries() {
        let a = WorkspaceChange(path: "a/file.swift", status: "M", additions: 1, deletions: 1, binary: false)
        let b = WorkspaceChange(path: "b/file.swift", status: "M", additions: 1, deletions: 0, binary: false)
        let patch =
            "diff --git a/a/file.swift b/a/file.swift\n--- a/a/file.swift\n+++ b/a/file.swift\n-old\n+new\ndiff --git a/b/file.swift b/b/file.swift\n+other\n"
        let diff = snapshot(patch, files: [a, b])
        XCTAssertTrue(diff.patch(for: a)?.contains("+new") == true)
        XCTAssertFalse(diff.patch(for: a)?.contains("+other") == true)
        XCTAssertTrue(diff.patch(for: b)?.contains("+other") == true)
        XCTAssertNil(snapshot("", files: [a]).patch(for: a), "Missing/truncated hunks are not empty diffs")
    }

    func testRenamesSpacesAndGitEscapedNamesAreMatchedWithoutGuessing() {
        let rename = WorkspaceChange(
            path: "new name", oldPath: "old name", status: "R", additions: 0, deletions: 0, binary: false)
        let patch =
            "diff --git a/old name b/new name\nsimilarity index 100%\nrename from old name\nrename to new name\n"
        XCTAssertNotNil(snapshot(patch, files: [rename]).patch(for: rename))
        let weird = WorkspaceChange(path: "a\t中", status: "M", additions: 1, deletions: 0, binary: false)
        let quoted = "diff --git \"a/a\\t\\344\\270\\255\" \"b/a\\t\\344\\270\\255\"\n+change\n"
        XCTAssertNotNil(snapshot(quoted, files: [weird]).patch(for: weird))
        let noQuotePath = "diff --git \"a/a\\t中\" \"b/a\\t中\"\n+change\n"
        XCTAssertNotNil(snapshot(noQuotePath, files: [weird]).patch(for: weird))
    }

    func testAmbiguousRenameHeadersAreNotAssignedToTheWrongFile() {
        let a = WorkspaceChange(path: "z", oldPath: "x b/y", status: "R", additions: 1, deletions: 1, binary: false)
        let b = WorkspaceChange(path: "y b/z", oldPath: "x", status: "R", additions: 1, deletions: 1, binary: false)
        let diff = snapshot("diff --git a/x b/y b/z\n+ambiguous\n", files: [a, b])
        XCTAssertNil(diff.patch(for: a))
        XCTAssertNil(diff.patch(for: b))
    }

    func testPreviewIsByteBoundedWithoutCorruptingUnicode() {
        let text = String(repeating: "a", count: WorkspaceTextPreview.limit - 1) + "世界"
        let preview = WorkspaceTextPreview(text)
        XCTAssertTrue(preview.truncated)
        XCTAssertEqual(preview.text.utf8.count, WorkspaceTextPreview.limit - 1)
        XCTAssertFalse(preview.text.contains("\u{fffd}"))
        XCTAssertFalse(WorkspaceTextPreview("").truncated)
    }

    func testWireRepliesDecodeTextBinaryAndPartialDirectories() throws {
        let text = try JSONDecoder().decode(
            WorkspaceFileContent.self,
            from: Data(
                #"{"text":"hello","bytes":1000000,"binary":false,"truncated":true}"#.utf8))
        XCTAssertEqual(text.text, "hello")
        XCTAssertTrue(text.truncated)
        let binary = try JSONDecoder().decode(
            WorkspaceFileContent.self,
            from: Data(
                #"{"text":null,"bytes":9,"binary":true,"truncated":false}"#.utf8))
        XCTAssertNil(binary.text)
        let directory = try JSONDecoder().decode(
            WorkspaceDirectory.self,
            from: Data(
                #"{"entries":[{"name":"src","isDir":true}],"truncated":true}"#.utf8))
        XCTAssertTrue(directory.entries[0].isDir)
        XCTAssertTrue(directory.truncated)
    }

    func testDemoAndCheckoutChangesCannotFallBackToAnotherContext() async throws {
        let model = AppModel()
        model.enterDemoMode()
        let chat = try XCTUnwrap(model.chat(id: "chat-tabs"))
        let browser = WorkspaceBrowserSession(model: model, chat: chat)
        let root = try await browser.directory("")
        XCTAssertTrue(root.entries.contains { $0.name == "Sources" })
        let content = try await browser.file("Sources/Example.swift")
        XCTAssertTrue(content.text?.contains("Hello from Cypher") == true)
        let changes = try await browser.changes()
        XCTAssertNotNil(changes.patch(for: changes.files[0]))
        let index = try XCTUnwrap(model.demo?.chats.firstIndex { $0.id == chat.id })
        model.demo?.chats[index].cwd = "/different-checkout"
        do {
            _ = try await browser.file("README.md")
            XCTFail("Old sheet must not read a new checkout")
        } catch {
            XCTAssertTrue(error is WorkspaceBrowserError)
        }
        model.enterDemoMode()
        do {
            _ = try await browser.directory("")
            XCTFail("Replacing the source invalidates the old browser")
        } catch {
            XCTAssertTrue(error is WorkspaceBrowserError)
        }
    }

    func testReferencesResolveAtTheRootThenBySuffix() async throws {
        let model = AppModel()
        model.enterDemoMode()
        let chat = try XCTUnwrap(model.chat(id: "chat-references"))
        let cwd = try XCTUnwrap(chat.cwd)
        let browser = WorkspaceBrowserSession(model: model, chat: chat)
        func resolve(_ path: String, dir: Bool = false, context: [String] = []) async throws -> WorkspaceResolution {
            try await browser.resolve(WorkspaceReference(path: path, lines: 3...4, dir: dir, context: context))
        }
        var result = try await resolve("Sources/Example.swift")
        XCTAssertEqual(result, .file("Sources/Example.swift"))
        result = try await resolve("\(cwd)/README.md")
        XCTAssertEqual(result, .file("README.md"))
        // Not at the root: found by the paths ending in it.
        result = try await resolve("Example.swift")
        XCTAssertEqual(result, .file("Sources/Example.swift"))
        result = try await resolve("guide.md")
        XCTAssertEqual(result, .file("notes/guide.md"))
        // A bare name the reply also cites in full means that path.
        result = try await resolve("Example.swift", context: ["Sources/Example.swift"])
        XCTAssertEqual(result, .file("Sources/Example.swift"))
        result = try await resolve("notes", dir: true)
        XCTAssertEqual(result, .directory("notes"))
        result = try await resolve("notes")
        XCTAssertEqual(result, .directory("notes"))
        result = try await resolve("Nope.swift")
        XCTAssertEqual(result, .missing("Nope.swift"))
        // An absolute path inside the checkout means exactly that file.
        result = try await resolve("\(cwd)/Example.swift")
        XCTAssertEqual(result, .missing("Example.swift"))
        result = try await resolve("/etc/hosts")
        XCTAssertEqual(result, .outside("/etc/hosts"))
        result = try await resolve("../elsewhere/a.rs")
        if case .outside = result {} else { XCTFail("\(result)") }
        let snippet = try await browser.snippet(WorkspaceReference(path: "Example.swift", lines: 20...20))
        XCTAssertEqual(snippet.path, "Sources/Example.swift")
        XCTAssertTrue(snippet.lines.contains("let message = \"Hello from Cypher\""))
    }

    func testImagesLoadAsBytesAndKindsFollowTheExtension() async throws {
        let model = AppModel()
        model.enterDemoMode()
        let browser = WorkspaceBrowserSession(model: model, chat: try XCTUnwrap(model.chat(id: "chat-references")))
        let content = try await browser.file("notes/icon.png")
        XCTAssertTrue(content.binary)
        let data = try await browser.fileBytes("notes/icon.png")
        XCTAssertEqual(UIImage(data: data)?.size.width, 96)
        XCTAssertEqual(WorkspaceFileKind(path: "a/B.PNG"), .image)
        XCTAssertEqual(WorkspaceFileKind(path: "README.md"), .markdown)
        XCTAssertEqual(WorkspaceFileKind(path: "x.htm"), .html)
        XCTAssertEqual(WorkspaceFileKind(path: "d.svg"), .svg)
        XCTAssertEqual(WorkspaceFileKind(path: "Makefile"), .text)
        XCTAssertTrue(WorkspaceFileKind.markdown.previewable)
        XCTAssertFalse(WorkspaceFileKind.image.previewable)
    }

    func testDestinationsKeepTheirMenuNamesAndTitles() {
        XCTAssertEqual(WorkspaceDestination(rawValue: "files"), .files)
        XCTAssertEqual(WorkspaceDestination(rawValue: "changes"), .changes)
        XCTAssertNil(WorkspaceDestination(rawValue: "round"))
        let reference = WorkspaceReference(path: "file.py", lines: 2...3, context: ["src/file.py"])
        XCTAssertEqual(WorkspaceDestination.reference(reference).title, "file.py")
        XCTAssertNotEqual(
            WorkspaceDestination.reference(reference).id,
            WorkspaceDestination.reference(WorkspaceReference(path: "file.py")).id)
    }

    func testOldEngineShowsUpgradeAndOtherErrorsKeepTheirMeaning() {
        XCTAssertTrue(
            WorkspaceBrowserSession.errorMessage(RelayError.rpc("unknown method: ReadWorkspaceFile")).contains("Update")
        )
        XCTAssertEqual(WorkspaceBrowserSession.errorMessage(RelayError.rpc("permission denied")), "permission denied")
        XCTAssertEqual(WorkspaceBrowserSession.errorMessage(RelayError.rpc("unknown file")), "unknown file")
    }

    func testFullContextRejectsStaleBinaryAndPartialSources() throws {
        let valid = WorkspaceDiffSources(
            diffChecksum: "sha", oldText: "old", newText: "new",
            binary: false, truncated: false, stale: false)
        XCTAssertEqual(try valid.validated(checksum: "sha").newText, "new")
        XCTAssertThrowsError(try valid.validated(checksum: "different"))
        for (binary, truncated, stale) in [(true, false, false), (false, true, false), (false, false, true)] {
            let invalid = WorkspaceDiffSources(
                diffChecksum: "sha", oldText: "old", newText: "new",
                binary: binary, truncated: truncated, stale: stale)
            XCTAssertThrowsError(try invalid.validated(checksum: "sha"))
        }
        let huge = WorkspaceDiffSources(
            diffChecksum: "sha",
            oldText: String(repeating: "x", count: 512 * 1024), newText: "new",
            binary: false, truncated: false, stale: false)
        XCTAssertThrowsError(try huge.validated(checksum: "sha"))
    }

    // MARK: File roots & session-scoped read-only grants

    func testFileRootDecodingSupportsLegacyAndReadOnlyGrantPayloads() throws {
        let json = """
            [
                {"name": "repo", "path": "/work/repo"},
                {"spaceId": "api", "name": "api", "path": "/src/api"},
                {"grantId": "grant-tmp", "readOnly": true, "name": "tmp", "path": "/private/tmp"},
                {"grantId": "grant-only", "name": "shots", "path": "/private/tmp/shots"}
            ]
            """
        let roots = try JSONDecoder().decode([WorkspaceBrowserSession.FileRoot].self, from: Data(json.utf8))
        XCTAssertEqual(roots.count, 4)

        XCTAssertNil(roots[0].spaceId)
        XCTAssertNil(roots[0].grantId)
        XCTAssertNil(roots[0].readOnly)
        XCTAssertFalse(roots[0].isReadOnly)

        XCTAssertEqual(roots[1].spaceId, "api")
        XCTAssertNil(roots[1].grantId)
        XCTAssertFalse(roots[1].isReadOnly)

        XCTAssertNil(roots[2].spaceId)
        XCTAssertEqual(roots[2].grantId, "grant-tmp")
        XCTAssertEqual(roots[2].readOnly, true)
        XCTAssertTrue(roots[2].isReadOnly)

        // A root carrying grantId is read-only even if readOnly is omitted.
        XCTAssertTrue(roots[3].isReadOnly)
    }

    func testReadOnlyRootsAreExcludedFromBrowsablePickersButIncludedInImageContext() {
        let roots: [WorkspaceBrowserSession.FileRoot] = [
            .init(name: "Billing", path: "/Users/alice/bots/billing"),
            .init(spaceId: "api", name: "api", path: "/Users/alice/src/api"),
            .init(grantId: "grant-tmp", readOnly: true, name: "tmp", path: "/private/tmp"),
            .init(grantId: "grant-var", readOnly: true, name: "T", path: "/private/var/folders/ab/T"),
        ]

        let browsable = WorkspaceBrowserSession.browsableRoots(from: roots)
        XCTAssertEqual(browsable.map(\.name), ["Billing", "api"])
        XCTAssertTrue(browsable.allSatisfy { !$0.isReadOnly })

        let context = WorkspaceBrowserSession.imageContext(cwd: "~/bots/billing", fileRoots: roots)
        XCTAssertEqual(context.home, "/Users/alice")
        XCTAssertTrue(context.roots.contains("/private/tmp"))
        XCTAssertTrue(context.roots.contains("/tmp"))
        XCTAssertTrue(context.roots.contains("/private/var/folders/ab/T"))
        XCTAssertTrue(context.roots.contains("/var/folders/ab/T"))

        // Read-only grant alone must never be mistaken for the default root when inferring home.
        let grantOnly: [WorkspaceBrowserSession.FileRoot] = [
            .init(grantId: "grant-tmp", readOnly: true, name: "tmp", path: "/private/tmp")
        ]
        XCTAssertNil(WorkspaceBrowserSession.imageContext(cwd: "~", fileRoots: grantOnly).home)
    }

    func testRootResolutionRoutesDefaultSpaceAndReadOnlyGrantIncludingMacOSAliases() throws {
        let roots: [WorkspaceBrowserSession.FileRoot] = [
            .init(name: "repo", path: "/Users/alice/code/repo"),
            .init(spaceId: "api", name: "api", path: "/Users/alice/code/api"),
            .init(grantId: "grant-tmp", readOnly: true, name: "tmp", path: "/private/tmp"),
            .init(grantId: "grant-shots", readOnly: true, name: "shots", path: "/private/tmp/shots"),
            .init(grantId: "grant-var", readOnly: true, name: "T", path: "/private/var/folders/ab/T"),
        ]
        let cwd = "~/code/repo"

        XCTAssertEqual(
            try WorkspaceBrowserSession.resolveRoot(
                of: .init(root: "/Users/alice/code/repo", path: "a.png"), cwd: cwd, roots: roots),
            .defaultRoot)
        XCTAssertEqual(
            try WorkspaceBrowserSession.resolveRoot(
                of: .init(root: "/Users/alice/code/api", path: "b.png"), cwd: cwd, roots: roots),
            .space("api"))
        // Read-only grant (spaceId == nil, grantId != nil) must route as .grant, never .defaultRoot.
        XCTAssertEqual(
            try WorkspaceBrowserSession.resolveRoot(
                of: .init(root: "/private/tmp", path: "shot.png"), cwd: cwd, roots: roots),
            .grant("grant-tmp"))
        XCTAssertEqual(
            try WorkspaceBrowserSession.resolveRoot(
                of: .init(root: "/tmp", path: "shot.png"), cwd: cwd, roots: roots),
            .grant("grant-tmp"))
        XCTAssertEqual(
            try WorkspaceBrowserSession.resolveRoot(
                of: .init(root: "/tmp/shots", path: "fig.png"), cwd: cwd, roots: roots),
            .grant("grant-shots"))
        XCTAssertEqual(
            try WorkspaceBrowserSession.resolveRoot(
                of: .init(root: "/var/folders/ab/T", path: "out.csv"), cwd: cwd, roots: roots),
            .grant("grant-var"))

        // Nested /private/tmp/shots wins over /private/tmp through ImageSource.classify.
        let context = WorkspaceBrowserSession.imageContext(cwd: cwd, fileRoots: roots)
        guard case .local(let candidates, .png) = ImageSource.classify("/tmp/shots/fig.png", context) else {
            return XCTFail("Expected /tmp/shots/fig.png to resolve inside granted folder")
        }
        XCTAssertEqual(candidates, [.init(root: "/tmp/shots", path: "fig.png")])
        XCTAssertEqual(
            try WorkspaceBrowserSession.resolveRoot(of: candidates[0], cwd: cwd, roots: roots),
            .grant("grant-shots"))

        // Outside paths throw ImageLoadError.outside carrying the normalized path.
        XCTAssertThrowsError(
            try WorkspaceBrowserSession.resolveRoot(
                of: .init(root: "/etc", path: "hosts.png"), cwd: cwd, roots: roots)
        ) { error in
            XCTAssertEqual(error as? ImageLoadError, .outside("/etc/hosts.png"))
        }

        // Defensive: a malformed readOnly root without grantId is never treated as defaultRoot.
        let malformed: [WorkspaceBrowserSession.FileRoot] = [
            .init(spaceId: nil, grantId: nil, readOnly: true, name: "bad", path: "/opt/bad")
        ]
        XCTAssertThrowsError(
            try WorkspaceBrowserSession.resolveRoot(
                of: .init(root: "/opt/bad", path: "x.png"), cwd: cwd, roots: malformed)
        ) { error in
            XCTAssertEqual(error as? ImageLoadError, .outside("/opt/bad/x.png"))
        }

        // RPC param emission keeps rootGrantId and rootSpaceId mutually exclusive.
        let grantParams = WorkspaceBrowserSession.rootParams(rootSpaceId: nil, rootGrantId: "grant-tmp")
        XCTAssertEqual(grantParams["rootGrantId"] as? String, "grant-tmp")
        XCTAssertNil(grantParams["rootSpaceId"])
        let spaceParams = WorkspaceBrowserSession.rootParams(rootSpaceId: "api", rootGrantId: nil)
        XCTAssertEqual(spaceParams["rootSpaceId"] as? String, "api")
        XCTAssertNil(spaceParams["rootGrantId"])
        let exclusiveParams = WorkspaceBrowserSession.rootParams(rootSpaceId: "api", rootGrantId: "grant-tmp")
        XCTAssertEqual(exclusiveParams["rootGrantId"] as? String, "grant-tmp")
        XCTAssertNil(exclusiveParams["rootSpaceId"])
        XCTAssertTrue(WorkspaceBrowserSession.rootParams().isEmpty)
    }
}
