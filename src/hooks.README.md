# src/hooks.rs

A pinned vendoring of the conduit hooks surface, not a second live source.

| field | value |
| --- | --- |
| source | `webfold-ai/telos`, tag `v0.2.0` |
| path | `conduit/src/hooks.rs` |
| upstream digest | `e39762b11fee9f02abdcc6844a6b608ae4029da863d50d9da904c234d5b6fd8a` |
| copy digest | recorded in `hooks.SHA256SUMS` |

The conduit repository was consolidated into telos (Orca item 228), so telos is
the living home. The gateway consumes the copy because a git dependency on
telos v0.2.0 cannot build on the pinned toolchain: conduit depends on
telos-harness with the `worktrunk-backend` feature, and `worktrunk` 0.83 needs
rustc 1.99 while `rust-toolchain.toml` pins 1.96.1. The git dependency is the
long-term fix once the toolchain moves to 1.99 or conduit drops worktrunk
(the item 426 ladder, Orca item 766).

## The two deltas the copy carries

1. `pub mod examples;` is removed. The examples are edition-2021 test code that
   calls `std::env::set_var`, which is unsafe in this crate's edition 2024, and
   nothing in the gateway uses them.
2. `ensure_parent` is a let-chain instead of a nested `if`
   (`clippy::collapsible_if` under `-D warnings`); the file is also
   rustfmt-normalised (the `Lorelake` variant layout). No logic change.

`hooks.SHA256SUMS` records both digests and `scripts/check-hooks-provenance.sh`
recomputes the copy digest, failing on any drift.
