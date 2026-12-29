# Third-Party Licenses

> 中文版：[THIRD_PARTY_LICENSES.md](THIRD_PARTY_LICENSES.md)

This file registers the licenses of third-party general-purpose crates that
`shimotsuki-core` directly depends on, per requirement spec §7.3. This project
does not fork any third-party IDE repository and does not copy third-party IDE
source code.

| Crate | Version req. | License | Purpose |
|-------|--------------|---------|---------|
| `ropey` | 1.6 | MIT | O(log n) rope text buffer and line traversal |
| `thiserror` | 2 | MIT OR Apache-2.0 | Diagnosable error enums and `Display` |
| `sha2` | 0.10 | Apache-2.0 OR MIT | SHA-256 file content fingerprints |
| `notify` | 8 | CC0-1.0 | Parent-directory file-change watching |
| `unicode-segmentation` | 1 | MIT OR Apache-2.0 | Cursor stepping by grapheme/word boundaries (no new offset semantics) |
| `regex` | 1 | MIT OR Apache-2.0 | Case-insensitive Unicode search and regex find/replace (UTF-8 byte offsets preserved) |

Transitive dependencies and their licenses follow `cargo metadata` /
`Cargo.lock` and the published crates.io information.

## Frontend dependencies (sub-5 frontend A/B spike, §7.3)

All reuse is introduced via package managers (cargo / npm); no third-party IDE
repository is forked and no Apache-2.0 code excerpt was excerpted (no `NOTICE`
created). Each license below was verified against the in-package
`Cargo.toml` / `package.json` license field.

### Cargo (protocol and frontends)

| Crate | Version req. | License | Purpose |
|-------|--------------|---------|---------|
| `serde` | 1 (optional, `protocol` feature) | MIT OR Apache-2.0 | Protocol type serialization derives (golden corpus round-trip) |
| `ts-rs` | 10 (optional, `protocol` feature) | MIT | One-way TS binding generation (`bindings/ed01.d.ts`) |
| `tauri` | 2 (plan A host) | Apache-2.0 OR MIT | WebView2 host, typed commands and event emit |
| `tauri-build` | 2 (plan A host, build-dep) | Apache-2.0 OR MIT | Tauri build script (resource and context generation) |
| `eframe` / `egui` | 0.29 (plan B) | MIT OR Apache-2.0 | Native Rust windowing and immediate-mode rendering (wgpu backend) |
| `serde_json` | 1 (dev/contract tests only) | MIT OR Apache-2.0 | Golden corpus serde round-trip verification |

### npm (plan A frontend toolchain, verified against `apps/desktop/package.json` dependencies)

| Package | Verified version | License | Purpose |
|---------|------------------|---------|---------|
| `@tauri-apps/api` | 2.13.0 | Apache-2.0 OR MIT | invoke / listen IPC bridge |
| `@tauri-apps/cli` | 2.13.1 | Apache-2.0 OR MIT | tauri dev/build orchestration |
| `typescript` | 5.9.3 | Apache-2.0 | TS type checking (consumes the generated .d.ts) |
| `vite` | 6.4.6 | MIT | Frontend build (frontendDist) |
| `vitest` | 2.1.9 | MIT | Plan A golden corpus contract tests |
| `@types/node` | ^26.6.12 | MIT | node:fs/path types in vitest tests |

Transitive dependencies and their licenses follow `cargo metadata` /
`package-lock.json` and the published crates.io/npm information.

## Syntax highlighting dependencies (ED-02 sub-1, §7.3)

All reuse is introduced via the package manager (cargo); no third-party
repository is forked and no third-party source code is copied (§6.4 / §7.2).
Each license below was verified against the in-package `Cargo.toml` `license`
field. The dependency tree contains **exactly one** `tree-sitter` runtime
(0.27.3): the seven grammar crates only depend on `tree-sitter-language`, and
the optional `parser` feature of `tree-sitter-md` is not enabled (no second
runtime is pulled in).

| Crate | Version req. | License | Purpose |
|-------|--------------|---------|---------|
| `tree-sitter` | 0.27 | MIT | tree-sitter parsing runtime (the only copy, ABI compatible with 13..=15) |
| `tree-sitter-c-sharp` | 0.25 | MIT | C# grammar |
| `tree-sitter-lua` | 0.5 | MIT | Lua grammar |
| `tree-sitter-cpp` | 0.23 | MIT | C++ grammar |
| `tree-sitter-json` | 0.24 | MIT | JSON grammar |
| `tree-sitter-xml` | 0.7 | MIT | XML / DTD grammar |
| `tree-sitter-md` | 0.5 | MIT | Markdown block / inline grammar |
| `tree-sitter-highlight` | 0.27 | MIT | Reference highlighting implementation (compile gate and equivalence baseline only; the production path is self-built) |
| `tree-sitter-language` | 0.1 (transitive) | MIT | `LanguageFn` bridge between the grammars and the runtime |
| `streaming-iterator` | 0.1 (transitive) | MIT OR Apache-2.0 | Query result iteration interface of tree-sitter 0.27 |
| `cc` | 1 (transitive, build-dep) | MIT OR Apache-2.0 | Compiles the C sources of the grammars (MSVC toolchain lookup) |
| `find-msvc-tools` | 0.1 (transitive, build-dep) | MIT OR Apache-2.0 | MSVC toolchain lookup |

Transitive dependencies and their licenses follow `cargo metadata` /
`Cargo.lock` and the published crates.io information.
