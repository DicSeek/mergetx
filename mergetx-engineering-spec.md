# `mergetx`：多 Agent 并发改码的符号级 MVCC 与语义合并内核

> **文档版本**：v1.0（立项工程书）  
> **项目名**：`mergetx`（原 Backlog #2 候选代号 `symmvcc`）  
> **主力语言**：Rust（Edition 2024）  
> **开源协议**：GNU GPLv3（SPDX：`GPL-3.0-only`，立项默认，待最终确认）  
> **首期目标语言**：Rust（单语言垂直闭环；TypeScript / Python 移至 Gate 3）  
> **生态位置**：与 `orch-runtime`（多 worktree 编排调度）、`tracejit`（高频只读轨迹编译与门禁）构成空间并发一致性、调度控制面与时间维加速三层互补体系  
> **项目目标**：把并发改写同一代码仓库的多个 Coding Agent 抽象为符号级乐观合并事务；在保留源码注释与格式的前提下自动消解 Git 行级伪冲突，在提交前拦截跨文件接口写偏斜，并将真实冲突压缩为有界最小切片回抛局部重算，量化证明其相对“粗粒度串行”与“朴素 Git 并行”的端到端收益。

---

## 0. 项目摘要与生态定位

### 0.1 真实痛点：Git 行模型与多 Agent 并发的根本错配

在 `orch-runtime` 等多 worktree 并发编排系统中，当多个 Coding Agent 同时修改同一代码仓库时，传统 Git 文本行模型会立刻暴露出两难困境：

1. **粗粒度串行吞吐损失**：为防止冲突，编排器被迫采用文件或目录前缀级互斥（例如 `orch-runtime` 当前的 `path_conflict_policy = "serialize"`）。只要两个 Agent 都需要触碰共享文件（如 `src/lib.rs`、`src/router.rs`、集中式错误枚举或路由注册表），并行池就会退化为串行排队。
2. **朴素 Git 并行的双重失真**：如果放开并发并用标准三方行合并（`git merge` / `git merge-tree`）收口，会出现两种典型失败：
   - **行级伪冲突（False Textual Conflict）**：两个 Agent 分别新增独立函数、`use` 导入或同 `impl` 块内的不同方法，因编辑落点相邻而触发行级冲突，迫使 Agent 读回整文件重新裁决；
   - **跨文件语义写偏斜（Silent Semantic Write Skew）**：Agent A 修改了 `types.rs` 中的公开函数签名、结构体字段或枚举变体，Agent B 并发在 `service.rs` 中新增了按旧签名编写的调用点。两者改动文件完全不相交，Git 合并报告 **0 文本冲突** 并原子前移集成分支，但合入结果编译全红或破坏下游契约。

### 0.2 工程本质与窄命题

`mergetx` 的工程本质是 **Symbol-Level Optimistic Concurrency Control + CST-Anchored Structured Merge + Incremental Semantic Validation Kernel（符号级乐观并发控制、基于具体语法树字节锚点的结构化合并与最小影响面增量验证内核）**。

它借用数据库 MVCC / SSI（可串行化快照隔离）的事务抽象来管理并发代码修改，但**不伪装成通用编程语言编译器，也不替代 Git 对象存储**。首期只验证一个严格可证伪的窄命题：

> 对多 Agent 并发修改同一 Rust 仓库的典型开发任务，符号级乐观事务 + CST 手术式结构化合并 + 增量编译写偏斜拦截 + 有界最小冲突切片，能否在**零注释/属性破坏、零静默破编入库**的前提下，同时优于「文件级串行调度」的墙钟耗时与「朴素 Git 并行」的冲突返工 Token 成本。

### 0.3 与现有本地工程栈的正交分工

| 系统 | 维度 | 核心职责 | 与 `mergetx` 的边界 |
| :--- | :--- | :--- | :--- |
| **`orch-runtime`** | 编排控制面 | DAG 调度、隔离 worktree、进程回收、熔断降级、异构二审 | 上游调用方：`mergetx` 为其提供符号级并发准入建议、合并内核与有界冲突切片；Gate 1 阶段双方完全解耦 |
| **`mergetx`** | **空间维并发一致性** | **符号级租约、CST 结构化三方合并、跨文件接口写偏斜检测、增量编译验证、最小冲突切片生成与 CAS 提交** | **专注“多分支安全高并发合入”，不负责派单调度、模型路由或进程编排** |
| **`tracejit`** | 时间维单任务加速 | 高频确定性只读轨迹编译、Guard 校验、`tracejit-gate` 元数据/CI 门禁 | 互补层：`mergetx` 合并后可复用 `tracejit-gate` 做确定性发版/CI 门禁，自身不重复造轨迹编译器 |

---

## 1. 范围、首期支持契约与明确非目标

### 1.1 三阶段范围契约

| 维度 | Gate 1（v0.1 — 离线/单机内核） | Gate 2（v0.2 — MCP 与并发闭环） | Gate 3（v0.3+ — 扩展与发布） |
| :--- | :--- | :--- | :--- |
| **目标语言** | **仅 Rust**（单语言深挖，借本机真实 Rust 仓验证） | Rust（真实多 Agent 并发实测） | 抽象 `LanguageAdapter`，扩展 **TypeScript/TSX**（可选 Python） |
| **接入形态** | 纯本地 CLI + Rust 库（零 MCP/宿主耦合） | stdio MCP Server + `orch-runtime` 外挂集成适配器 | 标准化 Git merge driver / CI 接入形态 |
| **合并粒度** | 顶层与 `mod`/`impl` 级独立符号 + 受限 `use` 块 | 同左，视 Gate 1 数据决定是否放宽个别声明列表 | 多语言语法适配器独立声明支持白名单 |
| **引用分析** | Tree-sitter 近似引用图 + `cargo_metadata` + `cargo check` JSON 诊断 | 同左，增加跨事务缓存 | 可选接入 `rust-analyzer` / SCIP 高精度符号索引 |
| **验证手段** | Tier 0 静态门禁 + Tier 1 Cargo 受影响包 `check` | Tier 0/1 + 接入 `orch` 已有 `checks` 避免重复跑测 | 多语言验证器（如 `tsc --noEmit`） |

### 1.2 Gate 1 Rust 结构化合并支持白名单与保守降级契约

实现与测试必须严格遵循“**白名单内确定性合并，白名单外显式安全降级**”铁律，禁止对不支持的语法静默猜测：

| Rust 语法构造 | 并发修改场景 | `mergetx` 行为分类 | 必须附带的语义门禁 |
| :--- | :--- | :--- | :--- |
| 顶层 / `mod` 内独立项（`fn` / `struct` / `enum` / `trait` / `type` / `const` / `static` / `mod`） | 双方修改**不同 `SymbolKey`**，或各自在同作用域新增不同符号 | **自动 CST 手术式合并** | Tier 0 语法 + 重名校验；若涉及公开签名变更则触发 API 写偏斜检测 |
| 同一 `impl` 块内方法 | 双方修改或新增该 `impl` 块内**不同方法** | **自动 CST 手术式合并** | 核验无方法重名、无关联类型冲突；公开方法签名变更触发写偏斜检测 |
| 简单 `use` 导入区 | 双方在连续非 `#[cfg]` 非 `pub use` 导入块内各自新增/删除不同路径 | **可交换集合合并**（去重 + 确定性保序/排序） | 禁止吞并附带属性（`#[cfg]`）或 `pub use` 重导出边界；含通配符 `use *` 升级为 `Opaque` |
| `struct` 字段 / `enum` 变体并发新增 | 双方给同一 `struct` 各自新增不同字段，或给同一 `enum` 新增不同变体 | **阶段 1A 显式标记冲突或受控合并 + 强制 `ApiSurfaceChanged`**（默认阶段 1A 仅对显式允许策略开放自动合并） | **强制触发全受影响包 `cargo check`**（拦截 `E0063` 缺失字段、`E0004` 非穷尽 `match`） |
| 同一函数/方法体内部双写 | 双方同时修改同一 `fn` 的函数体 | **直接判定 `SameSymbolWriteWrite` 冲突** | 严禁函数体内语句级自动拼接；直接输出最小函数级三方 `ConflictSlice` |
| 宏定义（`macro_rules!`）、过程宏块、`#[cfg]` 跨分支编辑 | 任一方修改宏定义、或编辑落点跨越带条件的 `#[cfg]` 区域 | **`OpaqueFallback`** | 不执行结构化合并；安全退化至标准 Git 合并检查，且验证范围保守扩大至 crate/workspace |
| 含 Tree-sitter `ERROR` / `MISSING` 节点的文件、非 `.rs` 文件（如 `Cargo.toml` / `Cargo.lock`） | 任意修改 | **`OpaqueFallback`** | 退化至标准 Git 合并流程并明确标注 `fallback_reason`，不伪造结构化成功 |

### 1.3 明确非目标（Explicit Non-Goals）

- **不替代编译器**：Tree-sitter 无法做类型推导、Trait 求解、生命周期检查或宏展开；静态语法分析负责快速缩圈与结构合并，**语义真值必须由原生编译器（`cargo check` 等）最终裁决**。
- **不做函数体内部语句级自动合并**：同一函数体内的并发改动极易引入隐蔽控制流与状态依赖错误，Gate 1 明确拒绝函数体内细粒度自动合并。
- **不宣称拦截“纯业务逻辑写偏斜”**：若 Agent A 将函数返回值单位从“元”改为“分”而未改变签名、类型或显式契约，Agent B 按旧语义调用——此类行为级语义冲突超出静态符号与类型系统能力边界，必须依靠业务测试套件拦截。
- **不替代 Git 历史与版本模型**：`mergetx` 运行在 Git commit / worktree / ref 之上，所有已提交状态均为标准 Git commit 对象，随时可脱离 `mergetx` 用原生 Git 审计与回滚。
- **不构成不可信代码沙箱**：Tier 1 调用 `cargo check` 会执行 `build.rs` 与过程宏；`mergetx` 面向受信本地开发环境，不承诺隔离恶意代码。
- **不先铺多语言**：在 Rust 单语言未通过 Gate 1/2 可否决验证前，不分散精力支持多种语言。

---

## 2. 核心概念与四大技术壁垒

### 2.1 核心概念

- **`MergeTx`（合并事务）**：绑定基线快照 `base_oid`、目标集成分支 `target_ref` 与隔离工作区的一次 Agent 写任务事务。
- **`SymbolKey`（规范化符号键）**：在 `(Base, Ours, Theirs)` 三棵语法树间稳定定位同一代码实体的唯一标识，包含文件路径、作用域链、符号种类、标识符名与消歧器。
- **`OptimisticLease`（乐观符号租约）**：非阻塞的软意图登记记录（绑定 TTL），用于在并发派单前暴露同符号碰撞风险，并放行同文件不相交符号的并行调度，绝不形成阻塞死锁。
- **CST-Anchored Surgical Merge（基于具体语法树字节锚点的手术式合并）**：基于 Tree-sitter CST 字节区间做局部拼接的三方合并方法——**未改动符号按原文件字节原样保留**，不经抽象 AST 重打印，从而避免破坏代码格式、空行与注释。
- **SSI-lite 写偏斜检测（Interface Write-Skew Check）**：借用可串行化快照隔离的读写反依赖（`rw-antidependency`）思想，双向检查“已合入事务变更的公开接口 ∩ 待提交事务引用的符号”与“待提交事务变更的公开接口 ∩ 已合入事务引用的符号”。
- **`OpaqueFallback`（不透明边界安全降级）**：当遇到宏、语法残缺、不可稳定对齐的重命名或非白名单文件时，主动放弃结构化合并并退化为标准 Git 合并 + 扩大验证范围的显式安全机制。
- **`ConflictSlice`（有界最小冲突切片）**：冲突或语义验错发生时生成的强类型、严格控字节（默认 `<= 4 KB`）冲突上下文包，仅包含冲突符号三方源码、接口签名差、受影响调用点与去重诊断，用于驱动 Agent 局部重算。

### 2.2 四大核心技术壁垒

Tree-sitter 绑定、SQLite 和 Git CLI 只是底座，真正决定 `mergetx` 工程价值与成败的核心壁垒有四项：

1. **符号身份稳定性与 Trivia（注释/属性）无损归属**：在多 `impl` 块、嵌套模块、`#[cfg]` 条件编译、文档注释（`///`）与外部属性（`#[derive]`、`#[test]`）并存的真实 Rust 代码中，确保符号精确对齐且合并后 **0 注释丢失、0 属性错位**。
2. **Tree-sitter 近似引用边界的诚实建模**：明确区分精确引用、过近似候选与不可分析的不透明构造，在“缩减验证成本”与“绝不漏检”之间建立保守单调的验证范围扩大规则。
3. **数据库级 MVCC/SSI-lite 与 Git CAS 的无竞态融合**：将 SQLite WAL 事务账本、隔离集成计算、乐观重试活锁上限与 `git update-ref` 原子前移整合为可崩溃恢复的状态机。
4. **高信噪比、有界体积的最小冲突切片**：把散落在跨文件与冗长编译器报错中的语义冲突，精准裁剪为可直接喂回原 Agent 会话做单轮局部修复的结构化切片，避免上下文倒灌。

---

## 3. 最小端到端并发案例（三条完整轨迹）

假设仓库 `target_ref = refs/heads/orch/integration` 当前位于基线提交 `C0`。两个并发 Agent 分别在基于 `C0` 的独立 worktree 中开启事务 `tx_A` 与 `tx_B`。

### 轨迹 A：同文件不相交符号并发（快路径结构化合并）

1. **并发编辑**：
   - `tx_A` 在 `src/router.rs` 顶部新增 `use crate::metrics::Counter;`，并在 `impl Router` 末尾新增方法 `pub fn record_metric(&self)`；
   - `tx_B` 在 `src/router.rs` 顶部新增 `use crate::auth::Token;`，并在同一 `impl Router` 末尾新增方法 `pub fn verify_token(&self)`。
2. **`tx_A` 先提交**：`Prepare` 无并发变更 → Tier 0/1 通过 → `Commit` 通过 CAS 将 `orch/integration` 从 `C0` 推进至 `C1`。
3. **`tx_B` 提交（按标准 Git 会在 `use` 块与 `impl` 末尾触发两处文本冲突）**：
   - `mergetx prepare(tx_B)` 读取三方快照 `(Base=C0, Ours=C1, Theirs=tx_B_head)`；
   - CST 符号比对发现 `tx_A` 与 `tx_B` 修改的 `SymbolKey` 完全不相交，且 `use` 导入块满足可交换合并白名单；
   - CST 手术式合并器合并导入并按确定性顺序插入两个独立方法，**完整保留原文件其余全部字节、注释与属性**；
   - Tier 0 语法与不变量校验通过 → Tier 1 对受影响包运行 `cargo check --message-format=json` 通过 → `Commit` 通过 CAS 将 `orch/integration` 从 `C1` 推进至 `C2`。
   - **结果**：0 人工干预、0 Agent 返工、原注释格式 100% 保留。

### 轨迹 B：跨文件接口写偏斜拦截 + 最小冲突切片局部重算

1. **并发编辑（修改文件完全不相交）**：
   - `tx_A` 修改 `src/types.rs`：将 `pub fn build_plan(id: &str) -> Plan` 签名改为 `pub fn build_plan(id: &str, dry_run: bool) -> Plan`，并同步更新仓库原有调用点；率先通过验证提交至 `C1`。
   - `tx_B` 修改 `src/cli.rs`（新文件或未改 `types.rs`）：新增命令处理函数 `handle_run`，内部调用旧签名 `build_plan(&args.id)`。
2. **`tx_B` 提交（标准 Git 文本合并报告 0 冲突，会直接放行破编代码！）**：
   - `mergetx prepare(tx_B)` 计算 `Base=C0 -> Ours=C1` 的 `ApiSurfaceDiff`，捕获 `crate::types::build_plan` 发生 `SignatureChanged`；
   - 扫描 `tx_B` 的新增/修改代码引用集，发现 `src/cli.rs::handle_run` 引用了 `build_plan`（命中 `SignatureChanged ∩ ReferencedSymbols`）；
   - Tier 0 立即标记 `CrossSymbolApiSkew` 风险，Tier 1 执行受影响包 `cargo check --message-format=json`，精准捕获编译器错误 `E0061`（参数个数不匹配）；
   - 事务停留在 `ConflictDetected`，**拒绝推进 `orch/integration`**，并生成有界 `ConflictSlice`（`<= 4 KB`，仅包含 `build_plan` 的新旧签名、简短文档注释、`src/cli.rs::handle_run` 冲突函数体与 `E0061` 诊断，绑定 `integration_oid = C1` 与 `slice_token`）；
   - 宿主将 `ConflictSlice` 喂回 `tx_B` 原 Agent 会话，Agent 仅修改 `handle_run` 一处调用点并重新调用 `Prepare` → 验证通过 → CAS 提交至 `C2`。

### 轨迹 C：同符号双写冲突与 `OpaqueFallback` 安全降级

- **情形 C1（同函数双写）**：`tx_A` 与 `tx_B` 同时修改 `src/engine.rs::execute_step` 的函数体。`mergetx` 不尝试语句级拼接，直接判定 `SameSymbolWriteWrite`，返回仅包含 `execute_step` 三方函数体的最小 `ConflictSlice` 供裁决。
- **情形 C2（不透明宏边界）**：`tx_A` 修改了声明宏 `macro_rules! define_routes`，`tx_B` 在另一文件调用该宏。`mergetx` 识别 `MacroDef` 变更，将引用分析标记为 `Opaque`，跳过不安全剪枝，强制升级为 **Tier 2 全受影响工作区编译验证**；若合并区本身处于宏体内部则退化至 `OpaqueFallback`。

---

## 4. 符号模型、CST 手术式合并与依赖证据

### 4.1 核心 Rust 数据模型

```rust
/// 跨 (Base, Ours, Theirs) 稳定对齐的规范化符号键
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SymbolKey {
    pub file_path: String,               // POSIX 风格相对路径，如 "src/router.rs"
    pub language: LanguageId,            // Gate 1: LanguageId::Rust
    pub container_path: Vec<String>,     // 作用域链，如 ["mod:http", "impl:Router", "trait:Service"]
    pub kind: SymbolKind,                // Fn, Method, Struct, Enum, Trait, Impl, TypeAlias, Const, Static, ModDecl, UseGroup, MacroDef
    pub name: String,                    // 标识符名（UseGroup 等使用稳定分组标签）
    pub disambiguator: Option<String>,   // 用于 #[cfg(...)] / 多 impl 块 / 同名特化的确定性消歧摘要
}

/// 单个符号在源码文件中的精确字节锚点与指纹
pub struct SymbolRecord {
    pub key: SymbolKey,
    pub owned_span: ByteSpan,            // 包含归属前置文档注释与外部属性的完整字节范围
    pub decl_span: ByteSpan,             // 不含前置 trivia 的声明本体字节范围
    pub visibility: Visibility,          // Public, PubCrate, Restricted(String), Private
    pub signature_hash: [u8; 32],        // 归一化公开接口签名哈希（参数、返回类型、泛型、字段/变体、可见性）
    pub body_hash: [u8; 32],             // 完整归一化本体哈希
    pub has_opaque_syntax: bool,         // 是否包含宏调用/复杂 cfg/语法 ERROR 节点
}

/// 三级跨符号引用证据（严禁把启发式推测伪装成编译期精确依赖）
pub enum RefConfidence {
    /// 文件内词法绑定、显式 `crate::` 路径导入，或经编译器诊断确认
    Exact { target: SymbolKey },
    /// 同名方法/未限定标识符导致的过近似候选集合
    Approximate { candidates: Vec<SymbolKey>, rationale: String },
    /// 宏展开、glob 导入 (`use foo::*`) 或条件编译导致不可静态判定
    Opaque { reason: String },
}
```

### 4.2 Trivia（注释与属性）归属铁律

这是结构化合并最容易毁掉真实代码仓库的细节，必须在 Stage 1A 编码前冻结规则：

1. **文件序言锚点（`FilePrologue`）**：文件顶部的 `//!` 模块文档注释、`#![...]` 内部属性和版权许可证头归属固定 `FilePrologue`，任何导入/符号插入均不得越过序言区。
2. **紧邻前置归属（Leading Attachment）**：符号上方连续无空行分隔的 `///` 文档注释、`#[...]` 外部属性以及紧贴声明的 `//` 注释，统一划入该符号的 `owned_span`。移动、替换或删除符号时与其 `owned_span` 原子绑定。
3. **游离注释隔离（Detached Trivia as `OpaqueRegion`）**：与上下符号均以空行隔开的分区注释（如 `// === Section 2 ===`）或顶层宏调用，建模为独立 `OpaqueRegion` 锚点。当两方编辑跨越或紧邻同一被改动的 `OpaqueRegion` 时，保守触发冲突或降级，**严禁静默丢弃或错挂注释**。
4. **保真不变量（Stage 1A 强制测试断言）**：对所有未发生冲突的自动合并结果，合并引擎必须满足——未改动符号的原始字节完全一致、全部源文档注释与 `#[...]` 属性集合无意外丢失或重复。

### 4.3 CST-Anchored Surgical Merge 执行步骤

对单个受影响文件 `(Base, Ours, Theirs)`：

1. **解析与语法护栏**：用 Tree-sitter 解析三方文件；若任一方存在 `ERROR`/`MISSING` 节点，或文件不属于 Gate 1 白名单语言，立即返回 `FileMergeOutcome::OpaqueFallback`。
2. **符号表提取与身份对齐**：提取三方有序符号/锚点列表 `Entries(Base)`、`Entries(Ours)`、`Entries(Theirs)`，按 `SymbolKey` 建立三方映射。若检测到无法唯一对齐的大规模符号重命名或跨块搬移，降级为 `OpaqueFallback`（不靠低置信度模糊相似度猜测）。
3. **逐符号三方决策**：
   - 仅 `Ours` 修改 → 保留 `Ours` 的 `owned_span` 原始字节；
   - 仅 `Theirs` 修改 → 替换为 `Theirs` 的 `owned_span` 原始字节；
   - 双方做出**字节等价/规范化哈希等价**的相同修改 → 幂等保留其一；
   - 双方对同一 `UseGroup` 做不冲突的导入增删（满足可交换约束且无 `#[cfg]`/`pub use` 混合）→ 执行确定性集合三方合并；
   - 双方对同一 `impl` 块内的不同方法分别修改 → 递归进入 `impl` 容器作用域做方法级手术式拼接；
   - 双方对同一符号做不同修改（含一方修改、另一方删除）→ 记录 `SymbolConflict::WriteWrite`，停止静默合并；
   - 双方在同一相邻锚点处分别新增不同独立符号 → 按确定性规则（`Ours` 优先后接 `Theirs`，保持各自完整 `owned_span` 与最小空行分隔）插入，且校验 `SymbolKey` 无重名冲突。
4. **合并后二次解析自检（Post-Merge Soundness Check）**：对拼接产出的新文件源码立刻执行 Tree-sitter 重解析，验证 0 语法错误且新符号集合等于预期合并后的符号集合；任一断言失败立即回退至 `OpaqueFallback` 并记入遥测异常。

### 4.4 保守依赖闭包与验证范围扩大规则

计算待提交事务的接口写偏斜与受影响验证范围时，严格遵循**单调保守原则（宁可多验，绝不漏验）**：

- 仅当所有涉及改动均为文件内 `Private` 实现细节、且未触及任何 `Opaque` 节点时，允许将 Tier 1 缩圈至**单个受影响 crate**；
- 当 `ApiSurfaceDiff` 出现 `PubCrate` / `Public` 签名变更（函数参数/返回类型、泛型、`struct` 字段、`enum` 变体、`trait` 项、可见性收窄或删除）时：
  - Tier 0 扫描双向引用集合，若命中 `Exact` 或 `Approximate` 候选且跨事务重叠，立刻标红待检；
  - Tier 1 依据 `cargo_metadata` 计算该 crate 及其在当前 workspace 内的全部反向依赖包（`reverse_deps`），对整个闭包执行 `cargo check`；
- 当改动触及 `Opaque` 边界（`macro_rules!`、过程宏 crate、`pub use *`、`Cargo.toml` 或 `#[cfg]` 特性门控）时，**强制触发 `WidenToWorkspace`**，执行完整 workspace 级验证。

---

## 5. MVCC 事务状态机、乐观租约与协议契约

### 5.1 事务状态机流转图

```mermaid
stateDiagram-v2
    [*] --> Active : tx_begin (base_oid, target_ref)
    Active --> Active : tx_lease (renew / update advisory symbols)
    Active --> Preparing : tx_prepare (candidate_head_oid)
    Active --> Aborted : tx_abort
    Active --> Expired : lease / tx TTL elapsed

    Preparing --> Validated : Tier 0 + Tier 1/2 pass
    Preparing --> ConflictDetected : WriteWrite / ApiSkew / CompileErr
    Preparing --> FallbackNeeded : OpaqueFallback (requires Git merge / manual)
    Preparing --> Failed : internal / verifier timeout

    ConflictDetected --> Recomputing : tx_conflict_slice issued (slice_token)
    Recomputing --> Preparing : Agent retries with patched head_oid
    Recomputing --> Aborted : repair limit exceeded / canceled

    Validated --> Committed : git update-ref CAS success
    Validated --> CasRetry : CAS mismatch (integration advanced)
    CasRetry --> Preparing : retry <= max_rebase_retries
    CasRetry --> ConflictDetected : retry limit exceeded (livelock guard)

    Committed --> [*]
    Aborted --> [*]
    Expired --> [*]
    Failed --> [*]
```

### 5.2 数据库 MVCC / SSI-lite 与 Git 的精确映射

| 数据库并发控制概念 | `mergetx` 工程实现 | 持久化与原子性保障 |
| :--- | :--- | :--- |
| **MVCC 快照读（Snapshot）** | 事务开始时锁定的 `base_oid`（独立 `git worktree`） | Git 不可变对象库天然支持零拷贝多版本快照 |
| **提交版本号（Commit Epoch）** | SQLite 单调递增 `epoch` + `target_ref` 当前 `integration_oid` | SQLite WAL 事务 + `git update-ref <ref> <new> <old>` CAS |
| **写集（WriteSet）** | `SymbolDelta`（变更/增删的 `SymbolKey` 与 `signature_hash` / `body_hash`） | 按 `(tx_id, epoch)` 持久化摘要，支持区间聚合 |
| **读写反依赖（SSI `rw-edge`）** | `SignatureChanged(C_base..C_int) ∩ Refs(Tx)` ∪ `SignatureChanged(Tx) ∩ Refs(C_base..C_int)` | Tier 0 快速预筛 + Tier 1 编译器最终证实 |
| **行级意向锁（Advisory Lock）** | `OptimisticLease`（非阻塞符号租约，带 TTL） | 仅用于并发准入提示与冲突预警，不阻塞提交，防死锁 |
| **活锁防护（Livelock Guard）** | `max_rebase_retries`（默认 `2` 次）+ 超过上限后转排队/交主控 | 防止高频并发提交导致慢验证事务无限重跑 |

### 5.3 乐观租约（Optimistic Lease）设计约束

- **非阻塞原则**：`tx_lease` 永远只返回“已登记 + 当前冲突/重叠的活跃租约列表”，不阻塞 Agent 工作，因此**从根源上无分布式死锁**。
- **短 TTL 与自动回收**：租约默认 TTL 为 `15 min`（可随心跳续期），关联进程退出或事务终态时自动失效，彻底消除僵尸锁。
- **准入查询价值**：上游编排器（如 `orch-runtime`）可在启动新任务前调用只读查询 `tx_check_overlap(repo_id, planned_symbols_or_files)`：
  - 若目标精确到不相交符号 → 允许同文件并发；
  - 若明确撞在活跃租约的同一 `SymbolKey` → 建议排队串行，省去注定冲突的无效大模型推理。

### 5.4 核心接口与有界 `ConflictSlice` 契约

Gate 1 先提供等价 CLI（`mergetx analyze / merge / tx begin|lease|prepare|commit|abort|slice|status`），Gate 2 将同一核心状态机无损暴露为 stdio MCP 工具集：

| MCP 工具（Gate 2） | 对应 CLI（Gate 1） | 幂等与核心职责 |
| :--- | :--- | :--- |
| `tx_begin` | `mergetx tx begin` | 强制 `request_id` 幂等；基于 `target_ref` 当前 OID 创建事务，返回 `tx_id`、`base_oid`、`epoch` |
| `tx_lease` | `mergetx tx lease` | 登记/续期意向符号租约，返回重叠的活跃事务提示（只读告警，不阻塞） |
| `tx_prepare` | `mergetx tx prepare` | 在临时隔离树上对 `(base_oid, integration_oid, candidate_head_oid)` 执行 CST 合并 + SSI-lite + Tier 1/2 验证；产出 `merged_oid` + `commit_token`，或进入 `ConflictDetected` |
| `tx_commit` | `mergetx tx commit` | 强制 `request_id` 幂等；凭证 `commit_token` 执行 `git update-ref` CAS 原子推进 `target_ref`；遇并发抢先提交时按重试上限触发受控 `CasRetry` |
| `tx_conflict_slice` | `mergetx tx slice` | 按 `tx_id` 拉取严格控字节（默认 `<= 4096 B`）的结构化 `ConflictSlice` 与 `slice_token` |
| `tx_abort` | `mergetx tx abort` | 强制 `request_id` 幂等；中止事务并立即释放租约与临时工作区 |
| `tx_status` | `mergetx tx status` | 只读查询事务状态、当前 `epoch`、重试次数与验证指标 |

#### 有界 `ConflictSlice` JSON 契约（防上下文倒灌核心协议）

```json
{
  "schema_version": 1,
  "tx_id": "mtx_01J...",
  "slice_token": "slc_8a4f...9e12",
  "target_ref": "refs/heads/orch/integration",
  "base_oid": "a1b2c3d...",
  "integration_oid": "e4f5a6b...",
  "conflict_class": "cross_symbol_api_skew",
  "conflicts": [
    {
      "symbol_key": "src/types.rs::fn:build_plan",
      "reason": "Upstream tx_A changed public signature while tx_B added callsite against old signature",
      "signature_before": "pub fn build_plan(id: &str) -> Plan",
      "signature_after": "pub fn build_plan(id: &str, dry_run: bool) -> Plan",
      "ours_snippet": "pub fn build_plan(id: &str, dry_run: bool) -> Plan { ... }",
      "theirs_snippet": null,
      "affected_callsites": [
        {
          "file": "src/cli.rs",
          "line": 84,
          "enclosing_symbol": "src/cli.rs::fn:handle_run",
          "snippet": "let plan = build_plan(&args.id);"
        }
      ]
    }
  ],
  "compiler_diagnostics": [
    {
      "code": "E0061",
      "file": "src/cli.rs",
      "line": 84,
      "message": "this function takes 2 arguments but 1 argument was supplied"
    }
  ],
  "recompute_contract": {
    "allowed_files": ["src/cli.rs"],
    "allowed_symbols": ["src/cli.rs::fn:handle_run"],
    "must_rebase_on_integration_oid": "e4f5a6b...",
    "max_budget_bytes": 4096,
    "truncated": false
  }
}
```

> **契约硬规则**：
> 1. 所有片段在序列化前强制按优先级预算裁剪（优先保留签名差、精确诊断、冲突符号签名与定位行号，其次裁剪长函数体），确保整包不超过 `max_budget_bytes`（默认 `4096 B`）并显式置位 `truncated`；
> 2. `slice_token` 严格绑定 `(tx_id, integration_oid)`；若 Agent 重算期间 `integration_oid` 再次推进，重新 `Prepare` 会自动对齐新基线而不是盲目覆盖。

---

## 6. 三层增量验证引擎与 `orch-runtime` 集成设计

### 6.1 三层验证漏斗（快速失败，按需升格）

| 验证层级 | 执行成本量级 | 执行机制 | 捕获故障类型 | 代码执行风险 |
| :--- | :--- | :--- | :--- | :--- |
| **Tier 0（纯静态结构层）** | `< 300 ms` | 内存内 Tree-sitter 重解析 + 符号表不变量 + SSI-lite 写偏斜扫描 | 合并语法破坏、重名符号、注释/属性丢失、跨文件公开签名碰撞预警 | **零代码执行**（纯只读解析） |
| **Tier 1（增量编译器层）** | `1 – 15 s` | `cargo_metadata` 依赖闭包裁剪 + `cargo check -p <pkg>... --all-targets --message-format=json`（共享独立 `CARGO_TARGET_DIR` 增量缓存） | 参数不匹配、类型错误、缺失结构体字段、非穷尽 `match`、方法/Trait 缺失、可见性错误 | 会运行 `build.rs` 与过程宏（仅限受信本地仓库） |
| **Tier 2（全量与门禁层）** | `15 – 120 s` | 当命中 `Opaque` 边界时升级为 workspace `cargo check/test`，发版前可叠加 `tracejit-gate preflight / ci` | 宏展开破编、跨包回归测试失败、元数据/许可证/CI 合规问题 | 同 Tier 1；与 `orch` 已有 `checks` 去重编排 |

### 6.2 与 `orch-runtime` 的非侵入集成架构（Gate 2）

Gate 1 保持 `mergetx` 完全独立；Gate 2 通过稳定 CLI/JSON 契约以“外挂合并内核”模式对接 `orch-runtime`，无需重写 `orch` 现有 DAG 调度与熔断状态机：

```text
+-------------------------- orch-runtime (DAG 编排层) --------------------------+
|  1. Admission: 并发写任务入队 -> 可选查询 mergetx 符号租约重叠                |
|     - 同文件不相交符号 -> 突破 path_conflict_policy="serialize" 放行并发      |
|     - 同符号碰撞       -> 保持排队串行，避免无效 Token 消耗                   |
|                                                                               |
|  2. Execution: Sol (<=5 并发独立 git worktree) 各自基于 base_oid 编码         |
|                                                                               |
|  3. Finalize / Integrate: 调用 mergetx tx prepare + commit                    |
+--------------------|--------------------------------------------^-------------+
                     | (base_oid, integration_oid, task_head_oid) |
                     v                                            |
+-------------------------------- mergetx 内核 -------------------+-------------+
|  [CST Parser & Symbol Index] -> [Surgical 3-Way Merger]                       |
|             |                             |                                   |
|             v                             v                                   |
|  [SSI-lite Write-Skew Check] -> [Tier 1 Incremental cargo check]              |
|        |                                        |                             |
|        +-- Pass ---> merged_oid + CAS update-ref -> 返回 orch Ready/Merged    |
|        +-- Fail ---> 有界 ConflictSlice (<=4KB)  -> 回灌 orch 原会话修复通道  |
+-------------------------------------------------------------------------------+
```

**去重约定**：当 `mergetx` 已在合并树上完成目标包的 `cargo check` 后，返回带 `merged_oid` 与验证摘要的签名证据，避免 `orch-runtime` 在无新增变更的情况下重复执行相同编译步骤，仅补充运行单测或异构二审。

---

## 7. 安全、故障恢复与诚实边界

### 7.1 代码执行与进程隔离边界

1. **Tier 0 零执行保证**：`mergetx analyze` 与 Tier 0 静态检查完全在 Rust 进程内存内完成（只读源码 + Tree-sitter 解析），绝不派生子进程或执行仓库内任何脚本/宏。
2. **Tier 1/2 受控子进程约束**：
   - 明确声明：`cargo check` / `cargo test` 会编译并执行仓库内的 `build.rs` 与过程宏，因此默认仅用于**受信本地开发仓库**；
   - 严禁通过 shell 解释器（`cmd` / `powershell` / `sh`）拼接命令，必须使用 `Command::new` + 明确参数数组；
   - 强制执行硬超时（默认 `180 s`）、`stdout`/`stderr` 最大字节上限（带显式截断标志，截断时绝不静默伪装为“0 报错通过”）以及环境变量最小集约束；
   - Windows 平台将验证子进程绑定至 **Win32 Job Object（`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`）**，确保取消或超时时完整回收 `rustc`/`cargo` 子进程树，避免锁死临时 worktree 文件句柄（复用 `orch-runtime` 成熟实践）。

### 7.2 Git 引用安全与路径红线

- **绝不改写用户检出分支**：`tx_commit` 强制校验目标 `target_ref` 当前未被任何活跃工作区检出（与 `orch-runtime` 一致，例如 `refs/heads/orch/integration`），绝不直接操作用户当前 `HEAD`。
- **原子提交与零脏树**：合并计算全部在隔离临时工作区或内存树对象中完成，提交阶段严格通过 `git update-ref <target_ref> <merged_oid> <expected_integration_oid>` CAS 完成，失败时零残留副作用。
- **路径与边界校验**：所有待合并文件均规范化为仓库内相对 POSIX 路径，拒绝 `..` 路径逃逸、绝对路径、越界符号链接、Windows ADS，且 `.git/**` 与配置的 `forbidden_paths` 永远不进入自动合并路径。

### 7.3 SQLite WAL 持久化、幂等与崩溃对账

- 所有事务状态、乐观租约、历史 `SymbolDelta` 摘要与验证指标持久化于本地 **SQLite（WAL 模式）**，状态迁移均在短事务中通过 `WHERE state = ?` CAS 执行；
- 变更型接口（`tx_begin`、`tx_commit`、`tx_abort`）强制要求调用方传入唯一 `request_id`，超时重试返回幂等结果；
- 启动或执行维护命令时自动执行**崩溃对账（Reconciliation）**：扫描过期租约、孤立临时 worktree 以及未完成的 `Preparing` 事务并安全清理；
- 审计日志仅记录路径、`SymbolKey`、哈希前缀与脱敏诊断，不落盘敏感环境变量或整仓源码明文。

---

## 8. 精简 Cargo Workspace 工程结构与技术选型

按关卡渐进开发，避免在 Gate 1 过度前置 MCP、多语言或 LSP 复杂度：

```text
mergetx/
├── Cargo.toml                      # Workspace root (Edition 2024, license = "GPL-3.0-only")
├── LICENSE                         # GNU GPLv3 完整正文
├── mergetx-engineering-spec.md     # 本项目工程书
├── crates/
│   ├── mergetx-core/               # SymbolKey, SymbolRecord, RefConfidence, ConflictSlice, TxState, 协议类型
│   ├── mergetx-lang-rust/          # Tree-sitter Rust CST 解析、Trivia 归属、签名哈希、近似引用图
│   ├── mergetx-merge/              # CST-Anchored Surgical 3-Way Merger、UseGroup 合并、OpaqueFallback
│   ├── mergetx-tx/                 # [Stage 1B] SQLite WAL 事务/租约账本、Git 隔离集成与 CAS update-ref
│   ├── mergetx-verify/             # [Stage 1B] cargo_metadata 影响面裁剪、Tier 1 cargo check 解析、ConflictSlice 生成
│   └── mergetx-mcp/                # [Gate 2] stdio MCP Server + orch-runtime 集成适配器
├── bins/
│   └── mergetx/                    # CLI（analyze / merge / diff-symbols / [1B: tx ...] / [Gate 2: serve]）
└── benchmarks/                     # 固定实验协议、真实 Rust 仓并发对抽样、故障注入集、可执行 Oracle 与成本脚本
```

### 核心依赖选型原则

- **语法解析**：`tree-sitter` + `tree-sitter-rust`（Stage 1A 唯一语言后端；Gate 3 按独立 crate `mergetx-lang-ts` 扩展，避免核心 crate 膨胀）；
- **Git 交互**：优先评估 `git` CLI 子进程（`worktree`、`merge-tree`、`update-ref`、`rev-parse`，语义与宿主 Git 100% 一致，规避 libgit2/gix 在 Windows worktree/filter 上的边界差异）+ 按需使用 `gix` 做只读高速对象读取；
- **状态存储**：`rusqlite`（bundled SQLite + WAL）；
- **Cargo 拓扑与诊断**：`cargo_metadata` 解析 workspace 包依赖图，直接消费 `cargo check --message-format=json` 标准 JSON 行流；
- **并发与进程治理**：`tokio`、`clap`、`serde`、`serde_json`、`sha2`、`windows-sys`（Win32 Job Object）；所有依赖须通过许可证兼容性检查（兼容 `GPL-3.0-only`）。

---

## 9. 三关卡可否决路线图、实验设计与止损条款

### 9.1 固定实验协议与可执行 Oracle

- **实验材料**：避免只测玩具样例。从本机真实 Rust 仓库（`tracejit`、`orch-runtime`、`gemlatch`、`rostercast`）的历史提交与重构任务中，构建两类冻结数据集：
  1. **离线并发对基准集（Gate 1，≥ 40 组真实/半合成并发三元组 `(Base, Ours, Theirs)`）**：覆盖同文件不同函数、同文件 `use` 导入、同 `impl` 块不同方法、同函数双写、宏/`#[cfg]` 边界，以及 **≥ 15 组跨文件接口写偏斜注入用例**（改函数参数、改返回类型、改 `struct` 字段、增 `enum` 变体、收窄可见性）；
  2. **在线多 Agent 并发基准集（Gate 2，≥ 10 组真实双/三 Agent 并发开发任务）**：固定模型版本、提示词、工具集合、冷/热 Cargo 缓存与重试上限，每组重复运行并报告中位数、方差与失败样本。
- **可执行 Oracle（绝不主观目测）**：每次合并结果必须由自动化脚本同时校验：
  1. 合并后代码通过 `cargo check --workspace --all-targets`（针对预期成功组）；
  2. 原有及新增单元测试全部通过（`cargo test`）；
  3. **保真度断言**：自动比对合并前后全部未改动符号的源码字节与注释/属性计数，核验无静默丢失或重复。
- **阈值先冻结**：以下 Gate 指标在编码前预注册；未达标时按止损条款执行 Pivot，绝不事后修改评测口径。

### 9.2 三条对照基线

- **Baseline A（文件级串行基线）**：模拟当前 `orch-runtime` 的 `path_conflict_policy = "serialize"`，凡存在文件交集的任务排队串行执行（安全基线，测吞吐上限损失）。
- **Baseline B（朴素 Git 并行基线）**：独立 worktree 完全并行执行 + 标准 `git merge`；遇文本冲突或合入后编译失败时，将冲突文件/全量编译报错返回给 Agent 修复（测伪冲突与静默写偏斜代价）。
- **System（`mergetx`）**：符号级乐观并发 + CST 结构化合并 + SSI-lite 与 Tier 1 增量验证 + 有界 `ConflictSlice` 局部重算（透明计入全部解析、验证、重算与乐观重试开销）。

### 9.3 三关卡验收门槛与止损条款

#### Gate 1（v0.1 — 离线内核与增量语义门禁是否成立）

- **Stage 1A（CST 符号引擎与手术式合并器）**：
  - 交付 `mergetx-core`、`mergetx-lang-rust`、`mergetx-merge` 与离线 CLI（`mergetx analyze / merge / diff-symbols`），先不引入 SQLite、MCP 或 Agent 循环。
  - 通过完整单元测试、属性/注释保真测试、边界模糊测试（宏、`#[cfg]`、语法错误文件降级测试）。
- **Stage 1B（事务状态机、SSI-lite 写偏斜检测、Tier 1 验证与冲突切片）**：
  - 交付 `mergetx-tx`、`mergetx-verify` 与完整 `mergetx tx` 命令流，在冻结的 Gate 1 离线基准集上独立验收四项命题：
    1. **伪冲突无损消解率**：在白名单并发场景中，相对标准 `git merge` 报冲突的样本，自动消解率目标 `>= 85%`，且**注释/属性静默丢失率 = 0%**、**合并后语法破坏率 = 0%**；
    2. **静态接口写偏斜拦截率**：对预注册的 ≥ 15 组跨文件接口写偏斜用例，提交前拦截率目标 **100%**（`0` 静默放行至集成分支）；
    3. **最小冲突切片压缩比**：冲突样本生成的 `ConflictSlice` 体积相对 Baseline B（整文件冲突标记 + 原始编译报错）中位数降低 `>= 60%`，且 100% 落在预设 `4 KB` 预算内；
    4. **Tier 0 静态延迟与安全降级率**：中型 Rust 仓（100–500 文件）增量解析与结构合并 Tier 0 中位数耗时 `< 300 ms`；真实仓非宏白名单样本的意外 `OpaqueFallback` 率 `< 15%`。
- **Gate 1 止损 / Pivot 规则**：
  - 若 **CST 结构化合并器** 在真实 Rust 代码上出现注释/属性保真难收敛或意外降级率 `> 40%`，**立即止损**：砍掉自定义代码拼接器，将 `mergetx` 收缩为 **「标准 Git 合并 + 符号级写偏斜语义门禁 + 有界最小冲突切片引擎」**，直接保留最有价值的语义拦截与切片收益；
  - 若 **SSI-lite + 增量验证** 相对直接跑全量 `cargo check` 既无速度优势又无切片定位优势，则终止项目，不进入 Gate 2。

#### Gate 2（v0.2 — 真实多 Agent 并发闭环与 `orch-runtime` 协同）

- 交付 `mergetx-mcp`（7 个核心 MCP 工具）与 `orch-runtime` 外挂集成适配器，在真实 2–4 并发 Agent 任务中对照 Baseline A 与 Baseline B：
  1. **相对 Baseline A（串行）**：在含同文件/跨文件耦合的并发任务集上，端到端墙钟耗时中位数降低 `>= 25%`，且最终任务成功率不低于 Baseline A；
  2. **相对 Baseline B（朴素 Git 并行）**：首次合并无人工/无返工通过率（First-Merge Green Rate）显著提升；冲突/破编返工阶段总 Token 消耗中位数降低 `>= 35%`；静默破编入库率降至 `0%`；
  3. **崩溃与并发鲁棒性**：通过并发 CAS 竞态测试、活锁退化测试（`max_rebase_retries`）、子进程超时强杀（Job Object）与 SQLite 崩溃对账测试。
- **Gate 2 止损规则**：若真实 Agent 场景中因为任务天然文件高度分散导致并发收益微弱，或 Agent 无法稳定遵循 `ConflictSlice` 局部修复契约（反而频繁要求读回整文件），则停止多语言扩张，将 `mergetx` 定位为轻量 CI/合并前语义检查 CLI。

#### Gate 3（v0.3 — 多语言扩展与开源发布）

- 抽取语言无关 `LanguageAdapter` trait，新增第二语言适配器 `mergetx-lang-ts`（Tree-sitter TypeScript/TSX + `tsc --noEmit` 增量验证），验证架构非 Rust 特例；
- 按需评估接入 `rust-analyzer` / SCIP 索引以进一步降低大型仓库中 `Approximate` 引用的过近似比例；
- 完成开源文档、失败案例与适用边界透明报告、一键可复现 Benchmark，并通过 `tracejit-gate release --workspace` 确定性发版门禁后发布 `v0.1.0 / v0.2.0`（`GPL-3.0-only`）。

---

## 10. 摊销成本模型与发布标准

### 10.1 并发端到端总成本与墙钟收益模型

评估 `mergetx` 是否真正划算，绝不能只展示“Tier 0 合并只要 80 ms”，必须对一批 $K$ 个并发任务完整计量墙钟时间 $T_{\text{wall}}$ 与 Token 成本 $C_{\text{token}}$：

$$T_{\text{wall}}(\text{mergetx}) = \max_{i=1..K}\bigl(T_{\text{agent},i}\bigr) + \sum_{i=1}^{K}\Bigl(T_{\text{tier0},i} + T_{\text{verify},i} + p_{\text{cas},i} \cdot T_{\text{retry},i} + p_{\text{conflict},i} \cdot T_{\text{slice\_fix},i}\Bigr)$$

$$C_{\text{token}}(\text{mergetx}) = \sum_{i=1}^{K}\Bigl(C_{\text{work},i} + p_{\text{conflict},i} \cdot C_{\text{slice\_recompute},i} + p_{\text{fallback},i} \cdot C_{\text{full\_resolve},i}\Bigr)$$

其中：
- $p_{\text{cas},i}$ 为高并发下 `git update-ref` CAS 失配触发重验的概率（受 `max_rebase_retries` 约束）；
- $p_{\text{conflict},i}$ 为真实同符号双写或跨文件语义写偏斜的概率；
- $p_{\text{fallback},i}$ 为触发 `OpaqueFallback` 退化到整文件冲突处理的概率。

唯有同时公布三组对比结果（Baseline A 串行、Baseline B 朴素 Git 并行、`mergetx`）及上述各项细分占比，才算完成可信工程验证。

### 10.2 公开发布前置清单

1. 离线基准集（≥ 40 组真实/合成 Rust 并发三元组 + ≥ 15 组写偏斜用例）与在线并发实验脚本全部开源可复现；
2. 通过完整单元测试、注释/属性保真断言、并发 CAS 竞态、超时 Job Object 强杀、幂等重试与路径逃逸安全测试；
3. 公开披露真实失败案例、降级率、适用边界与不支持的 Rust 语法构造；
4. 仓库根目录包含完整 GNU GPLv3 `LICENSE` 正文，全部 Workspace crate 清单声明 `license = "GPL-3.0-only"`，且通过 `tracejit-gate release --workspace`（许可证、`Cargo.lock`、`clean_worktree`、CI 配置确定性门禁）与第三方依赖许可证审计。

---

## 11. 实施顺序与最终成功标准

严格按以下顺序推进，**上一阶段未通过可执行 Oracle 前不跳步**：

1. **定义核心契约与 Oracle**：冻结 `SymbolKey`、`Trivia` 归属规则、Rust 支持白名单、`ConflictSlice` JSON Schema 与 Gate 1 基准数据格式。
2. **落地 Stage 1A（离线只读分析 + CST 手术式合并 CLI）**：先在真实 Rust 仓库代码上跑通 `mergetx analyze / merge`，死磕 **0 注释/属性丢失、0 语法破坏、清晰 `OpaqueFallback`**。
3. **落地 Stage 1B（SQLite WAL 事务 + SSI-lite + Cargo 增量验证 + 冲突切片）**：跑通完整离线 Gate 1 四项命题验收；按结果决定保留完整结构化合并器，或 Pivot 为纯语义门禁与切片内核。
4. **落地 Gate 2（MCP 7 工具 + `orch-runtime` 并发闭环）**：在真实多 Agent 并发任务中对照串行与朴素 Git 并行基线，测出真实墙钟提速与 Token 降幅。
5. **按证据推进 Gate 3**：只有在 Rust 闭环拿出确凿收益后，再抽象 `LanguageAdapter` 扩展 TypeScript/TSX 并对外公开发布。

**项目最终成功标准不是堆叠多少种语言或复杂图算法，而是用可复现实验证明以下至少一项硬收益：**

- 在真实多 Agent 并发改同一 Rust 仓库时，符号级结构化合并 + 租约准入显著打破文件级串行瓶颈，且零注释/属性破坏；
- 提交前 SSI-lite 写偏斜检测 + 增量编译门禁将跨文件静默破编率降至 `0%`；
- 有界 `ConflictSlice` 显著降低真实冲突发生时的 Agent 局部修复 Token 消耗与返工轮次。
