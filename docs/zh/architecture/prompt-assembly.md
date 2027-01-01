# Prompt 装配

[Harness 请求模型 Step](../how-it-works/agent-loop.md) 时，Session 组装稳定的系统 Prompt、前置消息（prelude）、该 Agent 的已接纳消息与可用工具，再由 Provider 适配器转换为目标线路协议。Turn 也可在不发模型请求、不造虚假模型响应的情况下直接接纳输入并交付答复。

- **指引编写准则**：稳定指引须适配不同能力层级的模型，仅保留能跨任务帮助模型[选对动作或减少无效读取](core-direction.md#什么该进入模型上下文)的规则与示例，并在陌生输入与不同问法下验证可迁移性。
- **交付与校验准则**：按用户要求的交付物决定直接回复、写工作区还是执行命令；依用户目标判断继续工作能否改变结果，用成本最低的可靠检查消除对交付条件的疑点，交付形态服从用户请求。

## 创建上下文段

首次准备请求时，SDK 一次性装配并冻结该上下文段的静态资产，将其写入日志事件 `runtime.context_segment`，避免后续运行或重开受磁盘变动影响（详见 [Step 准备与段创建](../../../crates/kuku/src/query/frozen.rs) · [Prompt 资产](../../../crates/kuku/prompts)）。

- **加载与冻结内容**：加载 Prompt 目录、Agent 指令、工作区指令文件、[该 Agent 可用 Memory](../how-it-works/memory.md) 与工具定义，渲染系统 Prompt 与前置消息，并连同目录与工具 schema 一并记入 `runtime.context_segment`；切换不同工作目录准备新段时重新读取对应目录。
- **动态事实留后缀**：内置项目策略不含当前日期，由冻结准备在首次使用及跨天时作为持久运行时消息追加（若自定义项目模板已渲染当日日期，段会记住它，跨天仅追加新通知而不改旧消息；项目文件与 Memory 中的日期不算运行时通知）。静态 Agent 目录省略动态对话计数，Turn 级通知一律留后缀。
- **Skill 目录快照**：启用 Skill 工具时，初始前置消息含发现指引与完整 [Skill 名称目录](../reference/skill-format.md#运行时快照)；后续目录变化只追加至后缀而不改写前置消息。发现工具读取当前 Turn 固定目录；Skill 能否复用取决于已接纳上下文中的精确正文，而非独立“已加载”标记。
- **角色与元数据**：仅 `main` 默认获得[协调指引](../../../crates/kuku/prompts/agents/main.md)，无角色工作 Agent 获得通用指引与任务说明，显式指令或 Preset 覆盖默认角色。主角色文件开头两行独立 `---` 间的 YAML 键值会剥离出模型请求，普通 Markdown 分隔线后的指令完整保留；各工具指引（含自定义块）统一用 MiniJinja 条件控制。变更 Agent 指令时在当前历史末尾追加替换通知。最新通知覆盖初始角色，也可清空角色。压缩保留当前生效的替换通知。重建前置消息时直接使用所选角色。
- **执行环境声明**：提供工作区根目录与实际运行工具的进程平台（Linux 附带系统报告的发行版与版本）。先示范直接调用程序与字面参数，再列举少数必须走 Shell 的平台场景；遵循项目运行环境，启动时不探测解释器，也不因 PATH 上存在名称就假定其可用。

## 项目规则

项目规则按各 Agent 实际触达的目录逐层按需加载，既不提前塞满前缀，也绝不突破工作区与 Host 权限边界。

- **层级优先级与边界**：首次模型请求提供根目录规则；从工作区根目录到目标目录，每层独立套用[项目指令文件优先级](../reference/config.md#prompt-文件与项目指令)，近目录覆盖远目录，同目录内指向同一文件的路径只检查一次。全程遵守工作区边界与 Host 读取策略，规则文件本身不授予任何访问权限。
- **触发来源与采集时机**：
  - **图片目录线索**：Host 可为用户图片附加工作区内相对来源目录，首次发图前检查；本地 TUI 仅对确认位于工作区内的已知图片路径提供该线索（绝不从剪贴板像素、标记或资源链接猜测），线索绑定提交时的工作区，切换工作区后忽略。
  - **文件与脚本确认访问**：
    - 任何已确认的文件读 / 写后，均检查其各级祖先目录并随下次正常请求交付；后台脚本结果送达时按已确认操作检查（含中断恢复的持久写入）。
    - 直调工具与 QuickJS 在结果缩短前提供相同证据（脚本失败也保留已确认变更）；优先处理写入，限制去重目录数、探测数与字节数并报告缺口。
    - 搜索命中与任意命令文本不构成文件访问；新发现规则可提醒模型复核已完成编辑，但绝不拦截首次写入、单独发请求或重试动作。
- **硬容量上限**：单批最多保留 `32` 个目录线索且路径文本合计不超过 `8 KiB`；单次准备最多检查 `64` 个目录（含根与祖先）；每层均受 Host 单文件上限（默认 `256 KiB`）约束。伴随文件缺失或超限不影响可读规则，不可读或超限文件报错提示且绝不送出截断片段；单目录渲染后若超出单条日志上限，按优先级从低到高整份省略文件，同时仍服从模型输入预算。
- **跨 Turn 复查与压缩留存**：
  - **跨 Turn 复查**：新 Turn 复查根目录及最近触达的最多 `4` 个目录及其祖先（含上次无规则的目录）；同批写入优先，同目录按请求顺序取最后一次访问；压缩释放的作用域在再次访问时重查。
  - **变更通知**：将目录当前有效来源与内容比对模型最新可见记录，仅在变化时追加替代或移除通知，严格区分“源不可读”与“文件已删”；旧请求保持原样并从日志重放原文。
  - **压缩优先级**：保留当前根规则与待交付规则，空间允许时保留近期目录完整规则链；承压时先释放较久未访问路径的已交付规则，同路径下优先保近目录而非远祖先；绝不复活过期规则，也不把摘要充当全文。根目录规则即使已删除也保留最新状态，在空间允许时保留近期目录的撤销通知。摘要引用旧指令不会使它重新生效。

## 准备下一个 Step

新渲染的冻结前置消息固定按**选定工具指引 → Agent 行为 → 项目策略（工作区与平台事实）→ [该 Agent 可用 Memory](../how-it-works/memory.md)** 排序，使共享同一 Agent 定义的不同工作区可复用前半段前缀；目录规则独立进入已接纳消息，模型目录经 `list_models` 按需查询。恢复或后继段复用既有前置消息时保持原序。

```mermaid
flowchart TD
    Seg["冻结段前缀（系统 Prompt / 工具 schema / 固定前置消息）"] --> Hist["已确认历史前缀（只追加，不回写）"]
    Hist --> Delta["增量接纳后缀（待提交）"]
    Delta --> Encode["Provider 适配器编码请求体（算 body_hash / 校验字节上限）"]
    Encode --> Prep["派发前原子提交 context_admitted 与 step_prepared（prefix_hash 与水位）"]
    Prep --> Send["发送至 Provider 端点"]
```

### 增量装配流水线

1. **读取增量**：活跃游标读取该 Agent 新提交事件，原样保留先前已接纳前缀。
2. **记入接纳**：新选用户输入、assistant 消息、工具结果有界视图（完整输出仍供调用方按需读取）与运行时消息记入 `runtime.context_admitted`。
3. **编码与确认**：适配器编码请求；派发前 `runtime.step_prepared` 记录上下文段、输入边界、源事件水位、有效设置与请求体哈希。其中 `prefix_hash` 哈希固定段边界（系统指令、工具与前置消息），段不变则恒稳，仅作规范内容诊断而非缓存命中保证；`prefix_context_head` 与 `history_prefix_hash` 标识并哈希新增后缀前的已确认历史（新段边界为 `0`，随已确认历史增长而变）。匹配的准备记录正式确认新增后缀，重开时凭此重建已确认前缀。

### 运行时通知、来源与缓存边界

- **系统提示与运行时标记**：系统 Prompt 简述 kuku，细节按需查内置 `kuku-docs` Skill。`<kuku_runtime>` 在首次使用及变化时告知 Agent 地址、可选显示标题（仅作数据，改名仅更新下条通知而不改冻结前缀）、有效请求设置与 Host 指引。`<kuku_channel>` 置于首条带渠道用户输入前及每次渠道变更处（含退回未知），按该 Agent 实际接纳顺序判定，Job 投递不改用户渠道；选择、回退与压缩时通知始终紧随对应输入。
- **输入来源渲染**：接纳与重放均按[已记录的输入来源](../reference/events.md#输入来源)渲染——普通用户文本保持纯文本，Host 消息、外部事件、Job 结果、Agent 消息与问题答复均加标并转义正文中的引用标记；委派任务与结果共享请求 ID，Session 凭持久标识路由而非依赖模型可见文本（[上下文渲染](../../../crates/kuku/src/context/replay.rs)）。
- **Memory 与段切换**：常规 Memory 保存不动冻结前置消息；须即时生效的纠正、忘记或撤销以作用域化 `<kuku_memory_update>` 追加至末尾，直接手改 Memory 文件在新建上下文时生效。交接或不兼容路由变更建立后继段，切路由时剔除不兼容的 Provider 原生续接数据（[模块契约](module-contracts.md) · [重开与工具输出测试](../../../crates/kuku/tests/context_runtime.rs)）。
- **Provider 缓存标记**：OpenRouter Chat 仅在模型 ID 以 `anthropic/claude-` 开头时添加顶层 ephemeral 标记请求自动缓存；Anthropic Messages 保留其独立顶层标记行为。标记仅代表请求缓存，是否符合条件、最小前缀、上游路由与实际命中均取决于 Provider 并须核对返回用量；该规则不适用于任意 Claude 兼容网关，kuku 也不在共享前置消息边界插显式断点；DeepSeek Chat 走服务端自动缓存，不加此标记。

## Prompt 条件模板

kuku 统一采用 [MiniJinja](https://docs.rs/minijinja/latest/minijinja/syntax/) 作为 `PromptCatalog`（`system.md`、`agents/`、`blocks/`、`runtime/`、`tools/`、`memory/`）的运行时渲染器，内置模板与 Host 覆盖共用同一语法。

- **职责与复用**：Rust 提供结构化事实并决定落位，模板掌握面向模型的措辞、条件与排版。`run_js` 在渲染后的 `tools/run-js.md` 引言后追加可用方法签名（自定义引言不改变脚本可调动作）；Agent 可用 `run_command` 时，最新的 `<kuku_runtime>` 通过 `config_cli` 为直接调用和脚本提供配置操作指引。冻结的 `tools/config-cli.md` 模板通过 `invocation` 接收 Host 当前托管 CLI 的 JSON 命令前缀，不可用时为 `none`。切换启动方式只追加通知，写摘要时也保持工具定义。待审批的命令和脚本仍绑定实际 CLI 调用信息。
- **渲染时机与压缩模板**：模型能力、项目策略、工具指引、委派与工作区权限在输入解析完成后再渲染。[上下文压缩](../how-it-works/sessions.md#模型上下文与压缩)将[摘要生成指令](../../../crates/kuku/prompts/runtime/compaction-instruction.md)与[呈现给 Agent 的检查点](../../../crates/kuku/prompts/runtime/compaction-context.md)分离：先在候选上下文恢复所选 Skill 再生成模型历史做首次容量校验，摘要完成后再校验一次方替换活跃请求；已提交段直接复用记录中的 Prompt。
- **选型理由**：MiniJinja 支持字符串加载与渲染工作量限制；Tera 虽支持运行时模板但无需并行维护第二套引擎；Askama 属编译期代码生成，难以兼顾运行时覆盖，故全仓保持单一渲染器（[MiniJinja 环境](https://docs.rs/minijinja/latest/minijinja/struct.Environment.html) · [Tera](https://docs.rs/tera/latest/tera/) · [Askama](https://askama.rs/en/stable/)）。

### 编写规范

- **语言边界**：内置 Prompt 指引与示例（含示例文件名）统一用英文；用户输入、项目规则、Memory、自定义模板与工具数据保持原文语言。
- **语法与格式**：插值写 `{{ value }}`，控制流用 `if` / `elif` / `else` / `for`（支持布尔、成员与有类型比较），排版用 `join` 等过滤器，复用片段用宏或目录 include，字面模板语法用 raw 块。文件名用 `kebab-case`，事实名用 `snake_case`；多行控制标记独占一行，段落间留一空行；纯格式化修改须保留措辞与 `<kuku_delegation>` 等运行时标签。
- **条件化能力声明**：由渲染器决定能力陈述，正文聚焦任务行为；例如按实际适配器图像能力切换提示，且仅在工具可用时展示 `view_image` 指引：

```jinja
{% if agent.image_input.supported %}
You can see image attachments in kuku.
{% if "view_image" in tools %}
When the task depends on the visual contents of a workspace image, inspect it with view_image.
{% endif %}
{% else %}
You cannot see any images in kuku. Treat filenames and metadata as file information.
Never guess what the image contains. Attribute any prior observation that you relay.
{% endif %}
```

### 事实与放置位置

事实由各自既有的权威模块产出（如模型解析器合并手填与发现的模态，工具注册表解析实际工具集）；模板需要新判断时新增命名事实，涉及授权与派发等副作用的决策一律留在运行时。

| 事实字段 | 含义 |
|---|---|
| `agent.model.input_modalities`、`agent.model.output_modalities` | 已解析的模型输入 / 输出模态声明；缺失时为 `none`。 |
| `agent.image_input.supported` | 当前 Agent 实际适配器是否支持图像输入；未确认或适配器仅发文本时为 `false`。 |
| `agent.image_input.status` | 机器可读状态原因，如 `supported`、`unconfirmed`、`unsupported_by_model`、`unsupported_on_route`。 |
| `tools` | 经选择与策略过滤后最终暴露给模型的工具名集合。 |
| `models` | 自定义上下文组装时传入的模型元数据；普通会话按需通过 `list_models` 查询。 |
| `step.permission_mode` | 当前 Step 的有效权限模式。 |
| `host.client_handles_approvals` | 权限提示中，Host 是否将审批交给客户端。仅影响 Ask 模式的描述。 |

- **按落位选数据**：系统 Prompt 与前置消息接收段级静态事实（模型、工具、工作区）；Step 级模板可使用权限模式等动态事实，高频变动指引置于 Step 后缀。已注册模型经 `list_models` 查询并在使用时校验，重载配置不改写既有前缀；目录内 Agent Preset 在实例化角色指令时接收名称、配置的连接与模型、工具名及工作区，后续 Step 直接复用，直接传入的 Agent 指令按纯文本插入。

### 渲染与验收

- **最小覆写与完整快照**：自定义目录仅需放入要覆写的文件，加载时由内置模板补齐；Session 落盘该完整目录后，渲染仅认该快照，缺模板按名报错。
- **单次编译与缓存复用**：每份已加载目录只编译一次模板；事实稳定时复用编译环境与已渲染段，配置变更边界重渲受影响段，重开直接重放已提交文本。
- **数据隔离防注入**：`include` 与 `import` 仅按名解析已加载目录内的模板；工作区指令、Memory、Skill 正文、用户消息与工具输出一律作纯数据传入，模板指令只在目录源码阶段解析。
- **严格校验与上限保护**：纯文本渲染并开启严格未定义模式，派发前即按资产名与位置报告语法错或缺失必填字段；已知空值按字段契约显式表示（`none`、空集合或 `false`）；循环与 include 均计入渲染步数与输出上限（[环境配置](https://docs.rs/minijinja/latest/minijinja/struct.Environment.html) · [严格未定义模式](https://docs.rs/minijinja/latest/minijinja/enum.UndefinedBehavior.html)）。
- **回归验收覆盖**：同时测试内置与覆写模板、能力条件双分支、插入数据中的字面模板语法以及跨 Step 的前缀稳定性。
