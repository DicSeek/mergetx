# mergetx

[English](README.md) | 简体中文

`mergetx` 是一个面向并发编码任务的本地合并内核，仅支持 Rust。它根据 Tree-sitter 提供的字节范围对齐 Rust 声明，无需重新生成源码即可合并彼此独立的声明，再通过 Cargo 检查候选结果，并使用 Git 的比较并交换（CAS）机制推进集成引用。目前的支持范围限于 UTF-8 编码的源码、采用 UTF-8 编码且相对于仓库根目录的 Git 路径，以及分析器覆盖的 Rust 语法。对于非 UTF-8 编码的源码 blob 或文件路径，必须绕过自动合并 API，交由原生 Git 处理。

当前实现包含 Gate 1 的 Rust 工作流、提供七个工具的 stdio MCP 服务器，以及一个[面向单任务的 OrchRuntime finalize 适配器](docs/orch-runtime-integration.md)。Gate 2 的十组线上对照试验已完成，但墙钟时间和协议完整性两项验收均未通过。Gate 3 的 TypeScript/TSX 支持尚未启动。

## 构建

安装 Rust 1.88 或更新版本以及 Git，然后执行以下命令。

```powershell
cargo build --workspace --locked --release
cargo test --workspace --locked
```

在 Windows 上，可执行文件位于 `target/release/mergetx.exe`，在 Unix 上则位于 `target/release/mergetx`。

## 离线命令

所有命令均输出 JSON。分析器仅读取源码，不会启动仓库进程。

```powershell
mergetx analyze src/router.rs --path src/router.rs
mergetx diff-symbols base.rs candidate.rs --path src/router.rs
mergetx merge --base base.rs --ours integration.rs --theirs task.rs --path src/router.rs --output merged.rs
```

退出码 `0` 表示合并或命令执行成功，`1` 表示符号冲突，`2` 表示因不透明内容而显式降级，`3` 表示命令执行或验证失败。`merge` 仅在合并成功时写入输出文件，并拒绝覆盖任何输入文件。

## 事务工作流

创建一个集成分支，并确保它未在任何工作树中检出。每个任务都必须形成一个候选 Git 提交，且该提交必须是 `begin` 快照的后代。

```powershell
mergetx tx --repo . begin --target-ref refs/heads/orch/integration --request-id task-42-begin
mergetx tx --repo . lease mtx_<id> --symbols src/router.rs::method:Router::verify_token
mergetx tx --repo . prepare mtx_<id> --head <candidate-commit>
mergetx tx --repo . commit mtx_<id> --commit-token <token> --request-id task-42-commit
```

遇到冲突时，运行 `mergetx tx slice <tx_id>`，修改允许编辑的符号，基于最新的集成引用创建新的候选提交，然后再次调用 `prepare`。租约重叠报告仅供参考，不会阻塞事务。使用不同的参数复用同一个 `request_id` 会被拒绝。

事务状态存储在 `<common-git-dir>/mergetx/ledger.sqlite3` 中，采用预写日志（WAL）和完全同步模式保证持久性。候选对象是普通的 Git 提交。通过 `git update-ref <ref> <new> <expected>` 推进集成引用，工作树和已检出的分支均不作为合并目标。调用 `prepare` 前请先提交 `Cargo.lock`。读取 Cargo 元数据和执行验证时均使用 `--locked`，以免验证时悄然解析出不同的依赖集合。

以下是可选的仓库配置文件 `.mergetx.json` 的内容。

```json
{
  "limits": { "timeout_secs": 180, "max_output_bytes": 8388608 },
  "max_rebase_retries": 2,
  "ttl_secs": 900,
  "forbidden_paths": ["secrets"]
}
```

Cargo 元数据读取、检查和测试仅在调用方信任的本地仓库中运行，这些操作可以执行构建脚本和过程宏。进程参数直接传递，无需经过 shell。Windows 上使用 Job Object，所有进程的输出量和运行时间均设有上限。

## 合并边界

Rust 自动合并的白名单涵盖相互独立的函数、方法、模块、trait、类型以及简单的私有 `use` 声明。双方修改同一符号会产生冲突，因此涉及同一声明的字段或枚举变体的编辑需要审查。合并时不会逐条拼接函数体中的语句。

解析器会将宏、`#[cfg]`、派生过程宏和属性过程宏、公开重导出、通配符导入和嵌套导入、无效语法以及非 Rust 文件显式标记为不透明。合并其他声明时，未修改的不透明符号可以原样保留。修改不透明区域时必须使用原生 Git 文本合并。发生任何冲突或编译检查失败时，集成引用都不会推进。回退到原生 Git 是一道安全边界，但文本合并仍可能改变代码语义。

Tree-sitter 发现的引用是基于词法信息得出的近似候选。语义判断以 `cargo check` 调用的 Rust 编译器（rustc）为准。任何工作区级别的变更或涉及不透明内容的变更都会扩大验证范围，在整个工作区运行 `cargo check` 和 `cargo test`。

## 验证与可复现证据

工作区测试套件覆盖解析器与合并过程的不变量、40 个冻结的合成三方合并用例、15 个由编译器检查的接口写偏斜注入用例、畸形输入、UTF-8/CRLF 及空白、注释等非语义内容的保真性、Git CAS 重试、请求幂等性、租约、崩溃对账、进程组超时以及输出上限。

真实源码清单 [`benchmarks/real-stage1a.json`](benchmarks/real-stage1a.json) 固定了八个 `orch-runtime` 源文件的哈希和一个 Git 修订版本，其中不含源码字节。要运行 40 个基于真实源码的半合成用例，请将 `MERGETX_ORCH_RUNTIME_PATH` 设为该修订版本的只读检出目录。

```powershell
$env:MERGETX_ORCH_RUNTIME_PATH = '<path-to-orch-runtime>'
cargo test -p mergetx-merge --test oracle real_orch_runtime
```

测量耗时时，请使用单独的、可丢弃的克隆。基准测试要求克隆中包含一个内容为 `disposable` 的 `.mergetx-oracle-clone` 标记文件，并会在运行结束前将它修改过的八个源文件恢复原状。

```powershell
git -c core.autocrlf=false clone --no-hardlinks <orch-runtime-source> $env:TEMP\orch-runtime-source
git -c core.autocrlf=false clone --no-hardlinks $env:TEMP\orch-runtime-source $env:TEMP\orch-runtime-oracle
Set-Content -NoNewline $env:TEMP\orch-runtime-oracle\.mergetx-oracle-clone 'disposable'
Add-Content $env:TEMP\orch-runtime-oracle\.git\info\exclude '/.mergetx-oracle-clone'
cargo run --release -p mergetx-merge --example benchmark -- benchmarks/latest-results.json $env:TEMP\orch-runtime-source $env:TEMP\orch-runtime-oracle
```

本次基准运行使用了 40 个合成样本对和 40 个基于固定版本源码的半合成样本对。Git 的逐行合并在 60 个预期可成功合并的样本上报告了冲突，mergetx 成功合并了这 60 个样本。80 个结果均与冻结的预期结果（oracle）一致，未修改符号的原始字节得以保留。报告记录了运行基准测试的 Windows 主机上小文件的 Tier 0 耗时中位数。经修改的可丢弃 `orch-runtime` 克隆通过了 `cargo check --workspace --all-targets --locked` 和 `cargo test --workspace --locked`。

上述 80 个用例的结构化合并冒烟测试报告见 [`benchmarks/latest-results.json`](benchmarks/latest-results.json)。[`benchmarks/gate1-results.json`](benchmarks/gate1-results.json) 还包含 100–500 个文件规模下的增量耗时、Rust 历史编辑回放、有界冲突切片的分布、冷缓存和热缓存下 Cargo 增量检查与全量检查的对比，以及 Gate 1 的门槛评估。[`benchmarks/gate1-corpus.json`](benchmarks/gate1-corpus.json) 固定了源码提交和 SHA-256 摘要，其中不含第三方源码字节。确认 Gate 1 是否通过前，请先查看评估结果中的 `acceptance.failed_checks`。

Gate 1 运行脚本从固定版本的本地 `orch-runtime`、`clap`、`today` 和 Rust 路由器仓库的检出副本中读取源码。请按上述说明准备可丢弃的 `orch-runtime` 克隆，并在 `target/benchmark-sources/clap` 下准备一份 `clap` 检出副本，也可以指定其他仓库路径。

```powershell
python scripts/gate1.py freeze
python scripts/gate1.py run
# Optional source overrides: --source today=<path-to-today> --source router=<path-to-router>
```

`freeze` 只写入提交 ID 和 blob 哈希。源码与固定版本不符时，`run` 会拒绝执行。运行产生的原始源码快照、Cargo 输出和事务测试夹具存放在 Git 忽略的 `target/gate1-runs/` 下。历史符号回放每次从原始提交中单独取出一处真实的函数或方法修改，用于测量白名单降级率。另有单独的数据行保留观测到的多分支历史。冲突切片的对照基准包括带 Git 冲突标记的完整文件和渲染后的编译器诊断。报告另列原始 Cargo JSON 的传输大小。固定的本地修复检查验证切片修复约定，不衡量 Agent 的成功率或 Token 成本。

Gate 1 的验收结果和离线证据见 [`benchmarks/gate1-results.json`](benchmarks/gate1-results.json)。另见[工程落地与验收记录](docs/工程落地与验收.md)。Gate 2 已完成三种 Agent 方案的对照试验，分别采用串行、简单的 Git 并行和 Mergetx。结果见 [`benchmarks/gate2-results.json`](benchmarks/gate2-results.json)。报告记录了观测到的模型用量和任务结果。由于墙钟时间未达到验收要求，且实验协议是否保持不变这一项未通过审计，报告将 Gate 2 标记为 `false`。Gate 3 仍处于阻塞状态。

运行 `cargo run -p mergetx-merge --example benchmark -- benchmarks/run.json` 可执行不依赖外部源码的合成测试套件。运行 `python scripts/check_licenses.py` 可审计依赖项的许可证表达式。发布前请查阅 [LICENSE](LICENSE)。

## 许可证

采用 GPL-3.0-only 许可证。详见 [LICENSE](LICENSE)。
