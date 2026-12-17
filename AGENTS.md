# NearDesk Guide

> 本树是 **NearDesk**（比邻）产品源码——从 **RustDesk 上游 `0ac2e7f`** 起步的二开，不是 RustDesk 本体。
> 全文凡说 `RustDesk` 者，指**上游**（其代码布局、协议、命名机制、上游服务器）；本树自己的改动一律标注
> `nearDesk fork`。命名口径（哪些 `rustdesk` 字样该改、哪些必须留）见工作区 `README.md`「命名口径」。
> Windows Flutter 产物已换装为 `NearDesk.exe` + `neardesk.dll`；应用身份由 exe 名推导，
> 正式 `NearDesk.exe` 固定 NearDesk 身份，防止旧系统环境污染；其他文件名仍允许
> `RUSTDESK_APP_NAME` 显式覆盖。接口名与上游署名按工作区命名口径保留。
> 当前架构入口是 [ARCHITECTURE.md](ARCHITECTURE.md)，审查状态见其链接的任务与记录。

## 持续部署授权（2026-11-24）

- 用户明确要求：每次完成 NearDesk MCP 产品改动后，完成必要验证、构建和打包，直接部署安装到本机 `DESKTOP-TAO` 与 `pc9950`（`DESKTOP-9950X`）。这是持续授权，无需每轮重复询问部署许可。
- 沿用现有签名升级流程；完成后核对两端已安装版本、文件哈希、服务和界面状态，确认用户打开的是新版。完成报告应明确各目标的实际安装结果；遇阻时继续完成可行步骤并说明剩余阻碍。
- 仅文档或开发约定的修改无需重新发布运行包。

## 正式更新源发布入口（2026-11-29）

用户要求发布已签名版本时，从本仓库执行 `python3 distribution/publish_stable.py 1.5.154`
（替换版本号），或传入已有签名目录。脚本默认复用本机 WebOTA SSH 身份，固定正式 stable 目标；
不要再把 `<key>` 占位命令交给用户手填。`--check` 只检查认证与目标状态，不发布。
发布结果以 `committed: true` 和 `http_verified: true` 为准；客户端安装结果需另外核对。
详见 [发布说明](distribution/README.md#publish-an-already-signed-release)。

## 开发临时文件与测试数据

NearDesk 开发和测试产生的临时文件、测试数据、日志、截图、转储、构建中间产物与打包暂存禁止写入 Windows C 盘（包括 WSL 的 `/mnt/c`）。本机默认临时目录为 `D:\projects\neardesk\nearDesk\target\tmp`。已有的 D 盘增量构建和测试目录继续复用。

- Windows CMD 手工运行构建或测试前，从源码树执行 `call tools\set-dev-temp.cmd`。PowerShell 手工运行时，创建同一目录，并将当前进程的 `TEMP`、`TMP`、`TMPDIR` 都设为该 Windows 绝对路径。
- WSL 手工运行前执行 `export TMPDIR=/mnt/d/projects/neardesk/nearDesk/target/tmp` 和 `mkdir -p "$TMPDIR"`。从 WSL 启动 Windows 工具时，在 Windows 子进程中使用 Windows 格式的临时路径。
- 对单独指定测试配置、缓存、日志或导出位置的工具，显式选择非 C 盘目录。旧安装验收脚本会使用 Windows 系统目录，须在实际测试写入位置满足本规则的环境中执行。

## Project Layout

### Directory Structure
* `src/` Rust app
* `src/server/` audio / clipboard / input / video / network
* `src/platform/` platform-specific code
* `src/ui/` legacy Sciter UI (deprecated)
* `flutter/` current UI
* `libs/hbb_common/` shared with the server: rendezvous proto, sockets, `Config` core
* `libs/base/` (crate `base`) client-only: option keys, message proto, file transfer, platform code
* `libs/scrap/` screen capture
* `libs/enigo/` input control
* `libs/clipboard/` clipboard
* `libs/base/src/config/keys.rs` the single import path for all options

### Key Components
- **Remote Desktop Protocol**: Custom protocol implemented in `src/rendezvous_mediator.rs` for communicating with rustdesk-server
- **Screen Capture**: Platform-specific screen capture in `libs/scrap/`
- **Input Handling**: Cross-platform input simulation in `libs/enigo/`
- **Audio/Video Services**: Real-time audio/video streaming in `src/server/`
- **File Transfer**: Secure file transfer implementation in `libs/base/src/fs.rs`

`libs/hbb_common` is vendored as ordinary files in this fork, not a git submodule.
Its rendezvous protocol remains a compatibility boundary with the server. Put client-only
code in `libs/base` rather than expanding that shared boundary. `base::config::keys`
re-exports the keys `hbb_common` still reads, so callers use one import path.
See `../参考/nearDesk-上游差异与重新套用.md` for the upstream delta and reapplication procedure.

### UI Architecture
- **Legacy UI**: Sciter-based (deprecated) - files in `src/ui/`
- **Modern UI**: Flutter-based - files in `flutter/`
  - Desktop: `flutter/lib/desktop/`
  - Mobile: `flutter/lib/mobile/`
  - Shared: `flutter/lib/common/` and `flutter/lib/models/`

## Rust Rules

* Avoid `unwrap()` / `expect()` in production code.
* Exceptions:

  * tests;
  * lock acquisition where failure means poisoning, not normal control flow.
* Otherwise prefer `Result` + `?` or explicit handling.
* Do not ignore errors silently.
* Avoid unnecessary `.clone()`.
* Prefer borrowing when practical.
* Do not add dependencies unless needed.
* Keep code simple and idiomatic.

## Tokio Rules

* Assume a Tokio runtime already exists.
* Never create nested runtimes.
* Never call `Runtime::block_on()` inside Tokio / async code.
* Do not hide runtime creation inside helpers or libraries.
* Do not hold locks across `.await`.
* Prefer `.await`, `tokio::spawn`, channels.
* Use `spawn_blocking` or dedicated threads for blocking work.
* Do not use `std::thread::sleep()` in async code.

## Editing Hygiene

* Change only what is required.
* Prefer the smallest valid diff.
* Do not refactor unrelated code.
* Do not make formatting-only changes.
* Keep naming/style consistent with nearby code.

### Imports

* One `use` per crate. Everything a file takes from the same crate goes in a
  single braced block, not one statement per item:

  ```rust
  // no
  use base::fs;
  use base::message_proto::*;

  // yes
  use base::{fs, message_proto::*};
  ```

* The only reason to split is a `#[cfg(...)]` that does not apply to the whole
  block -- an attribute binds to one item, so a differently-gated import has to
  stand on its own. A `pub use` re-export likewise cannot join a plain `use`.

  ```rust
  #[cfg(not(feature = "flutter"))]
  use base::fs;
  use base::message_proto::*;
  ```

* When splitting an existing `use` because some of its items moved to another
  crate, fold each side into that crate's existing block rather than leaving a
  second statement behind.

### Comments

* Avoid comments unless they explain a non-obvious reason, constraint, or workaround.
* Never restate what the code does; prefer clearer code instead.
* If the code is self-explanatory, add no comment.

### Be minimally invasive

* Prefer purely additive changes: layer new (`#[cfg]`-gated) blocks or new functions around existing code instead of restructuring it. The ideal diff for a fix adds lines and modifies/deletes none.
* Do not extract or reshape existing code just to enable your new code; look for a mechanism that leaves existing lines untouched (e.g. hide/show an existing object instead of refactoring its construction into a helper for rebuilding).
* Accept a little duplication over a restructure. A new function that repeats a few lines of an existing one is a better diff than reshaping the original so both can share it.
* Put new logic in self-contained functions in the module it belongs to (platform-specific logic in `src/platform/`, with `use` inside the function body to avoid churning shared import blocks). Call sites in shared files (`src/tray.rs`, `src/core_main.rs`, `src/server/connection.rs`, …) should be thin one-line hooks.

### Scope check before touching shared code

* Before changing a shared trait, a shared struct, or the signature of a widely used function, check whether the bug or feature is specific to one path. If it is, keep the change inside that path unless that is impossible, and say in the PR why it was.
* If an unrelated caller needs `Default::default()`, `None`, or another placeholder solely to satisfy a signature you changed, the diff is too broad: stop and redesign.
* The expected shape of a fix is a new function in the feature's own module, plus at most a new field or a thin hook in the shared code it needs. Feature-specific state belongs beside the feature's existing state, not in a new abstraction every caller has to learn.

### Mandatory regression-surface check

Before considering any implementation complete, perform a minimization pass over the final diff.

* Inspect every modified existing file and every modified existing code path. Each must be strictly necessary for the requested change. Revert changes that are merely cleanup, refactoring, consistency improvements, or fixes for pre-existing issues.
* For new features, preserve the existing implementation path when the feature is disabled or unsupported whenever practical. `feature off` should run the old code, not a rewritten equivalent.
* Do not route existing behavior through a new abstraction merely to share code with the new feature. Prefer a parallel new function or a small amount of duplication over changing a proven existing path.
* Keep new implementation logic in new or feature-specific modules. Changes to shared/core files should normally be thin hooks, capability checks, or protocol plumbing.
* Do not fix unrelated pre-existing bugs in the same PR. Put them in a separate change unless they directly block correctness or security of the requested work.
* For submodule bumps, inspect the exact commit range and ensure unrelated changes are not being pulled into the parent PR.
* Before finalizing, explicitly report the regression surface: list the existing files and existing runtime paths whose behavior changed, and explain why each change is unavoidable.
* During review, treat an unnecessarily modified legacy path as a review finding even if tests pass and the rewritten behavior appears equivalent.

## Reviewing a PR

* Review only what the diff introduces. Verify ownership with `gh pr diff` before reporting a finding — if the offending lines are untouched context, it is a pre-existing problem, not this PR's.
* List pre-existing problems in a separate section at the end, or leave out the ones that are not fatal. Never mix them into the findings the author has to fix.
* Before re-reviewing, read the author's reply comments. Do not re-raise items they declined on scope grounds.
* State a finding's consequence exactly: distinguish "the value is lost" from "the shortcut is inert but the value still saves".

## Localization (`src/lang/*.rs`)

Each file is a `HashMap<key, translation>`. Layout:

* `template.rs` is the master list of every key. **Never edit it** as part of translation work.
* `en.rs` holds only the keys whose English display text differs from the key itself.
* Every other file (`de.rs`, `fr.rs`, …) carries the full key set; an untranslated entry has an empty value: `("key", "")`.
* `it.rs` is maintained by hand by its translator. Never fill or change its entries; when adding new keys, append them to it with `""` and leave the translation to the maintainer.

### Finding the English source for a key

When filling an empty entry, determine the source English text with this rule:

* If `key` exists in `en.rs` **with a non-empty value**, that value is the source text (look it up in `en.rs`).
* Otherwise the **key string itself is the source text** (the key is already plain English).

Then translate that source into the file's target language (infer the language from the file's existing non-empty entries / filename).

### Translation hygiene

* Only fill empty values. Never change keys, and never touch existing non-empty translations.
* Preserve placeholders (`{}`) and escape sequences (`\n`, `\"`) exactly as in the source.
* Do not translate brand or technical tokens: `RustDesk`, `Socks5`, `TLS`, `UAC`, `Wayland`, `X11`, `TCP`, `UDP`, `2FA`, `RDP`, `D3D`, etc.
* Copy URL values (e.g. `doc_*` keys) verbatim from `en.rs`.

### Adding new keys (feature work)

* New English-text keys use sentence case, not Title Case: `Use ID whitelisting`, **not** `Use ID Whitelisting`. Acronyms (ID, IP, 2FA…) stay uppercase. Legacy Title-Case keys (e.g. `Use IP Whitelisting`) stay as-is — do not rename them.
* Since the key itself is the English display text, a sentence-case key usually needs **no** `en.rs` entry; add one only when the display text must differ from the key (e.g. `*_tip` keys).
* Append each new key to `template.rs` (with `""`) and to every `src/lang/*.rs` file (translated, or `""` if unsure; always `""` for `it.rs`), at the end of the list.

## Local rules (nearDesk fork, 2026-09-20)

**Dependencies: write it yourself unless the wheel is too hard to build (crypto, codecs, async
runtime) or there is no reason to build it (small, pure-Rust, and an interface format). When a
dependency is genuinely warranted, judge it by: net deletion of owned code+tests, health, fit at
the boundary, and whether it reopens a settled decision.** See `../README.md` (开发信条) for the
full rationale and its source.

**Mountable transports** are listed in `TRANSPORTS.md`; adding one means updating that file
(a test checks the two against each other). Gates are `setting && composition`: the composition can
take a transport away, never grant one the user disabled. See `src/transport_composition.rs`.
