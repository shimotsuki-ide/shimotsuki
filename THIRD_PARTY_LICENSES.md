# Third-Party Licenses

> English version: [THIRD_PARTY_LICENSES_EN.md](THIRD_PARTY_LICENSES_EN.md)

本文件按需求案 §7.3 登记 `shimotsuki-core` 直接依赖的第三方通用 crate 许可证。本项目不 fork 任何第三方 IDE 仓库，不复制第三方 IDE 源码。

| Crate | 版本约束 | 许可证 | 用途 |
|-------|---------|--------|------|
| `ropey` | 1.6 | MIT | O(log n) rope 文本缓冲与按行遍历 |
| `thiserror` | 2 | MIT OR Apache-2.0 | 可诊断错误枚举与 `Display` |
| `sha2` | 0.10 | Apache-2.0 OR MIT | 文件内容指纹 SHA-256 |
| `notify` | 8 | CC0-1.0 | 父目录文件变更监听 |
| `unicode-segmentation` | 1 | MIT OR Apache-2.0 | 按字素/词边界步进光标（不引入新的缓冲偏移口径） |
| `regex` | 1 | MIT OR Apache-2.0 | 大小写不敏感 Unicode 查找与正则查找替换（保持 UTF-8 字节偏移） |

传递依赖及其许可证以 `cargo metadata` / `Cargo.lock` 与 crates.io 公布信息为准。

## 前端依赖（sub-5 前端 A/B spike，§7.3）

一切复用均经包管理器（cargo / npm）引入；不 fork 任何第三方 IDE 仓库，未摘用任何 Apache-2.0 代码片段（未新建 `NOTICE`）。以下许可证逐项以包内 `Cargo.toml` / `package.json` 的 license 字段实核为准。

### Cargo（协议与前端）

| Crate | 版本约束 | 许可证 | 用途 |
|-------|---------|--------|------|
| `serde` | 1（optional，`protocol` feature） | MIT OR Apache-2.0 | 协议类型序列化派生（golden corpus 往返） |
| `ts-rs` | 10（optional，`protocol` feature） | MIT | TS 绑定单向生成（`bindings/ed01.d.ts`） |
| `tauri` | 2（方案 A host） | Apache-2.0 OR MIT | WebView2 宿主、类型化命令与事件 emit |
| `tauri-build` | 2（方案 A host，build-dep） | Apache-2.0 OR MIT | Tauri 构建脚本（资源与上下文生成） |
| `eframe` / `egui` | 0.29（方案 B） | MIT OR Apache-2.0 | 原生 Rust 窗口与即时模式渲染（wgpu 后端） |
| `serde_json` | 1（仅 dev/contract 测试） | MIT OR Apache-2.0 | golden corpus serde 往返校验 |

### npm（方案 A 前端工具链，`apps/desktop/package.json` dependencies 实核）

| 包 | 实核版本 | 许可证 | 用途 |
|----|---------|--------|------|
| `@tauri-apps/api` | 2.13.0 | Apache-2.0 OR MIT | invoke / listen IPC 桥 |
| `@tauri-apps/cli` | 2.13.1 | Apache-2.0 OR MIT | tauri dev/build 编排 |
| `typescript` | 5.9.3 | Apache-2.0 | TS 类型检查（消费生成的 .d.ts） |
| `vite` | 6.4.6 | MIT | 前端构建（frontendDist） |
| `vitest` | 2.1.9 | MIT | 方案 A golden corpus 契约测试 |
| `@types/node` | ^26.6.12 | MIT | vitest 测试中 node:fs/path 类型 |

传递依赖及其许可证以 `cargo metadata` / `package-lock.json` 与 crates.io/npm 公布信息为准。

## 语法高亮依赖（ED-02 sub-1，§7.3）

一切复用均经包管理器（cargo）引入；不 fork 任何第三方仓库、不复制第三方源码（§6.4 / §7.2）。以下许可证逐项以包内 `Cargo.toml` 的 `license` 字段实核为准。依赖树中**只有一份** `tree-sitter` 运行时（0.27.3）：7 个 grammar crate 仅依赖 `tree-sitter-language`，`tree-sitter-md` 的 `parser` feature 未启用（未引入第二份运行时）。

| Crate | 版本约束 | 许可证 | 用途 |
|-------|---------|--------|------|
| `tree-sitter` | 0.27 | MIT | tree-sitter 解析运行时（唯一一份，ABI 兼容区间 13..=15） |
| `tree-sitter-c-sharp` | 0.25 | MIT | C# 语法 grammar |
| `tree-sitter-lua` | 0.5 | MIT | Lua 语法 grammar |
| `tree-sitter-cpp` | 0.23 | MIT | C++ 语法 grammar |
| `tree-sitter-json` | 0.24 | MIT | JSON 语法 grammar |
| `tree-sitter-xml` | 0.7 | MIT | XML / DTD 语法 grammar |
| `tree-sitter-md` | 0.5 | MIT | Markdown block / inline 语法 grammar |
| `tree-sitter-highlight` | 0.27 | MIT | 高亮语义参照实现（仅作编译门禁与等价性比对，生产路径自研） |
| `tree-sitter-language` | 0.1（传递） | MIT | grammar 与运行时之间的 `LanguageFn` 桥接 |
| `streaming-iterator` | 0.1（传递） | MIT OR Apache-2.0 | tree-sitter 0.27 查询结果迭代接口 |
| `cc` | 1（传递，build-dep） | MIT OR Apache-2.0 | 编译 grammar 的 C 源（MSVC 工具链定位） |
| `find-msvc-tools` | 0.1（传递，build-dep） | MIT OR Apache-2.0 | MSVC 工具链定位 |

传递依赖及其许可证以 `cargo metadata` / `Cargo.lock` 与 crates.io 公布信息为准。
