// The app's (and CypherTests') Objective-C bridging header.
//
// Argon2: the reference C implementation (phc-winner-argon2, tag 20190702,
// https://github.com/P-H-C/phc-winner-argon2, CC0 1.0 or Apache 2.0 at the
// user's option; each file carries its notice). Vendored unmodified:
// argon2.c argon2.h core.c core.h encoding.c encoding.h ref.c thread.c
// thread.h blake2/blake2.h blake2/blake2-impl.h blake2/blake2b.c
// blake2/blamka-round-ref.h, from the release tarball with SHA-256
// daf972a89577f8772602bf2eb38b6a3dd3d922bf5724d45e7f9589b5e830442c.
// CryptoKit has no Argon2; Sync/E2ERecovery.swift wraps `argon2_ctx`
// (docs/design/e2e-chats.md §3.7). Pinned by RFC 9106's vector and the
// Rust-generated ones in protocol/vectors/e2e-keys-v1.json.

#include "argon2.h"
