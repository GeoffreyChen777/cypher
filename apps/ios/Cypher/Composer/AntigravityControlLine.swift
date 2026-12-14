// Antigravity chats start only while the host's permission control can
// enforce (the agy driver refuses otherwise, fail-closed;
// docs/design/runtimes.md "Antigravity and permission control"). The picker
// and an agy chat's composer say so before the first send, once, in neutral
// ink, with the way to turn it on: that host's Settings → Permissions.

import SwiftUI

struct AntigravityControlLine: View {
    let note: String
    var onOpen: (() -> Void)?

    var body: some View {
        HStack(alignment: .firstTextBaseline, spacing: 10) {
            Text(note)
                .font(Theme.sans(12.5))
                .foregroundStyle(Theme.textMuted)
                .fixedSize(horizontal: false, vertical: true)
                .frame(maxWidth: .infinity, alignment: .leading)
            if let onOpen {
                Button("Permissions", action: onOpen)
                    .font(Theme.sans(12.5, weight: .medium))
                    .foregroundStyle(Theme.text)
                    .buttonStyle(.plain)
                    .accessibilityHint("Opens Settings → Permissions for this device")
            }
        }
        .accessibilityElement(children: .combine)
        .accessibilityIdentifier("antigravity-control-line")
    }
}
