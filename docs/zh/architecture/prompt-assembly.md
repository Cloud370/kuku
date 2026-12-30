# Prompt 装配

[Harness 请求模型 Step](../how-it-works/agent-loop.md) 时，Session 准备稳定的系统提示、前置消息、该 Agent 已接纳的消息和可用工具。provider 适配器把这份规范请求转换成所选线路协议。Turn 也可以在不请求模型的情况下接纳输入并交付答复，无需构造虚假的模型响应。

稳定的行为指引要让能力不同的模型都能用好。保留能在多种任务中帮助模型[选对操作或减少无效读取](core-direction.md#什么该进入模型上下文)的规则和示例。换一批没见过的输入、换种问法，验证它们是否仍然有效。根据用户要求的交付物决定是直接回复、写入工作区还是执行命令。

根据用户的目标判断继续工作能否改变结果。用成本最低且可靠的检查解决对所需结果的疑点，覆盖明确的交付条件。交付形式由用户的请求决定。

## 创建上下文段

首次准备时，SDK 加载 Prompt 目录、Agent 指令、工作区指令文件、[该 Agent 可用的 Memory](../how-it-works/memory.md)，以及工具定义。使用选定的资源渲染系统提示和前置消息。内置项目策略不包含当前日期；冻结的 Session 准备会在首次使用以及日期变化时将日期作为持久化运行时消息追加。静态 Agent 目录不包含变化中的对话数量；每轮通知仍保留在后缀中。启用 Skill 工具时，初始前置消息包含发现指引和完整的 [Skill 名称目录](../reference/skill-format.md#运行时快照)。目录变化追加到后缀，不改写冻结的前置消息。发现工具读取当前 Turn 固定的目录。Skill 是否可以复用，取决于实际纳入上下文的正文，而不是单独的“已加载”标记。日志在 `runtime.context_segment` 中记录 Prompt 目录、渲染结果和工具 schema。为不同工作目录准备上下文段时，会重新读取对应目录。[Step 准备与上下文段创建](../../../crates/kuku/src/query/frozen.rs) · [Prompt 资源](../../../crates/kuku/prompts)

只有 `main` 默认使用[协调指引](../../../crates/kuku/prompts/agents/main.md)。未指定角色的子 Agent 读取通用指引和分给它的任务。指定指令或预设后，按指定的角色工作。模型请求里不包含角色文件的 YAML 元数据。自定义模板也用 MiniJinja 条件来控制各工具的使用指引。

主角色文件开头可以在两行独立的 `---` 之间填写 YAML 键值。普通 Markdown 分隔线之间的指令会保留。自定义项目模板已经显示当天日期时，上下文段会记住它。跨天后只追加新日期，保留之前的消息。项目文件和记忆里提到的日期不算运行时通知。

执行环境说明工作区根目录和实际运行工具的平台。Linux 上还会带上系统报告的发行版和版本。优先示范直接运行程序和传入字面参数，再说明少数需要 Shell 的平台用法。遵循项目指定的运行环境。启动时不运行解释器探测，PATH 上出现一个名称也不能证明该程序可用。

## 项目规则

首次请求模型时提供根目录规则。从工作区根目录到目标，逐层按[项目指令文件的优先级](../reference/config.md#prompt-文件与项目指令)读取。规则冲突时，离目标最近的目录优先。同一目录里指向同一个文件的路径只检查一次。读取须遵守工作区边界和宿主策略，规则本身不能授予权限。

宿主可以为用户图片附上工作区内的相对来源目录，在第一次发送图片前检查该目录。本地 TUI 只在能确认图片位于工作区内时提供这个线索，不从剪贴板像素、文本标记或资源链接猜路径。图片目录以提交时的工作区为准，切换工作区后忽略旧线索。后台脚本的结果送达 Agent 时，再按已确认的操作检查，包括中断后从日志还原的确定写入。确认读写文件后，沿目标路径检查各级目录，随下一次正常请求交付。原生工具和 QuickJS 都在缩短结果之前提供访问依据，脚本失败也保留已确认的操作。优先处理写入，限制目录数、探测次数和正文字节数，说明遗漏。搜索命中和命令文本不代表实际访问。发现新规则后可以提醒模型复核已完成的修改，不拦截首次写入，不单独请求模型或重试操作。

单批最多保留 32 个目录线索，路径文本合计不超过 8 KiB。每次准备请求最多检查 64 个目录，包含根目录和上级目录。每一层都按宿主的单文件上限读取，默认每个文件 256 KiB。其他文件缺失或超限，不影响可读取的规则。文件不可读或过大时会提示，避免只传递一半规则。一个目录的规则渲染后放不进一条日志记录时，从优先级最低的文件开始整份省略。整个请求仍受模型输入预算约束。

新 Turn 复查根目录、最近接触的最多四个目录及其上级目录，即使上次访问时那里还没有规则。同批内优先考虑写入，按请求顺序取各目录最后一次同类访问。压缩释放的规则等再次访问该目录或其子目录时再检查。按目录比较当前有效来源、内容与模型可见的最新记录，只在变化时追加替代或失效通知。读取失败与删除分别处理。已提交的请求保持原样，从会话日志还原已接纳的原文。压缩保留当前根规则和尚待交付的规则。空间够时，保留最近访问目录及其各级上级目录的规则。空间不足时，先释放较久未访问路径上已经交付的规则，同一路径优先保留离目标较近的规则。过期规则不能重新生效，摘要不能替代原文。

## 准备下一个 Step

新渲染的冻结前置消息先放入选定的工具指引，然后依次放入 Agent 行为、项目策略以及[该 Agent 可用的 Memory](../how-it-works/memory.md)。内置项目策略包含工作区和平台信息。目录规则单独接纳。配置中的模型目录通过 `list_models` 按需查询，不依赖冻结前置消息。工具指引取决于 Agent 的可用工具。行为放在工作区策略之前，使采用同一 Agent 定义的工作区能共用这段前缀。恢复或后继上下文段复用已记录的前置消息时，保留其原顺序。

1. 活跃游标读取该 Agent 新提交的事件，保留先前已接纳的前缀。
2. 新选入的用户输入、模型消息、工具结果视图和运行时消息记入 `runtime.context_admitted`。大工具输出通过有界视图进入模型，调用者仍可读取保留下来的完整范围。
3. 适配器编码请求。派发之前，`runtime.step_prepared` 记录上下文段、输入边界、源事件游标、有效设置和请求正文哈希。`prefix_hash` 对固定上下文段边界（系统指令、工具和前置消息）计算哈希；上下文段不变时该值保持稳定。它是规范内容诊断，不保证缓存命中。`prefix_context_head` 与 `history_prefix_hash` 标识并哈希新后缀之前已确认的历史；新上下文段的边界为零，确认历史增长时，该哈希也会变化。匹配的准备记录确认新增消息。重开 Session 后按这些记录恢复已确认的前缀。

系统 Prompt 简要介绍 kuku，具体用法可按需查阅内置的 `kuku-docs` Skill。首次使用或发生变化时，`<kuku_runtime>` 提供 Agent 地址、可选的显示标题、请求实际采用的设置和宿主指引。改名后只更新下一条提示，保留冻结前缀。标题仅作数据使用。`<kuku_channel>` 出现在第一条带渠道的用户输入之前，此后只在渠道变化时出现，包括从已知变为未知。判断依据是每个 Agent 实际接纳的消息顺序。Job 投递不会改变用户渠道。筛选、撤回和压缩时，提示要跟随对应的输入。

接纳输入和回放时，上下文装配都根据[已记录的输入来源](../reference/events.md#输入来源)渲染消息。普通用户文本保持原样。渲染器标明宿主消息、外部事件、Job 结果、Agent 消息和问题答复，并转义正文中引用的来源标记。委派任务和结果携带相同的请求 ID。Session 根据已保存的标识路由回复，不依赖提供给模型的文本。[上下文渲染](../../../crates/kuku/src/context/replay.rs)

普通记忆保存沿用已提交的前置消息。需要让现有上下文接收纠正、忘记或撤销时，运行时把局部 `<kuku_memory_update>` 消息追加到末尾，以更新对应笔记。直接编辑 Memory 文件会在新建上下文时生效。交接或不兼容的路线变更会建立后继上下文段。切换路线会移除不兼容的 provider 原生续接数据。模型服务的缓存命中取决于具体端点和它返回的用量。[模块契约](module-contracts.md) · [重开与工具输出测试](../../../crates/kuku/tests/context_runtime.rs)

在 provider 边界，只有当 OpenRouter Chat 的模型 ID 以 `anthropic/claude-` 开头时，Kuku 才会通过顶层 ephemeral 标记请求自动提示缓存。Anthropic Messages 适配器保留其独立的顶层标记行为。这些标记只是缓存请求；模型资格、最小前缀长度、上游路由以及实际缓存读写仍取决于具体 provider，应检查返回的用量。此 OpenRouter Chat 规则不适用于任意 Claude 兼容网关，Kuku 也不会在共享前置消息边界添加显式缓存断点。DeepSeek Chat 使用 provider 自身的自动缓存，不使用此标记。

## Prompt 条件模板

采用 [MiniJinja](https://docs.rs/minijinja/latest/minijinja/syntax/) 作为 PromptCatalog 资源共用的运行时渲染器。`system.md`、`agents/`、`blocks/`、`runtime/`、`tools/` 和 `memory/` 中的内置模板和宿主覆盖模板使用同一种语法。Rust 提供结构化事实并决定渲染结果放在哪一层。模板负责发给模型的措辞、条件和排版。`run_js` 在渲染后的 `tools/run-js.md` 引言后列出可用方法。自定义引言只改变模型看到的说明，不改变脚本能调用的动作。

命令参数说明与 QuickJS 方法列表共用 `tools/config-cli.md`。宿主提供托管 CLI 时，`invocation` 为 JSON 格式的命令前缀，否则为 `none`。恢复待审批的调用时，使用已记录的模板目录还原审批时的工具说明。

解析相关输入后再渲染模型能力、项目策略、工具指引、委派和工作区权限。[上下文压缩](../how-it-works/sessions.md#模型上下文与压缩)时，将[生成摘要的指令](../../../crates/kuku/prompts/runtime/compaction-instruction.md)与[交给 Agent 的检查点](../../../crates/kuku/prompts/runtime/compaction-context.md)分开。先在候选上下文中恢复所选 Skill，再为首次容量校验生成模型历史。填入完整摘要后再次校验，通过后才替换当前请求。已提交的上下文段继续使用记录中的 Prompt。

MiniJinja 支持从字符串加载模板，并且可以限制一次渲染的工作量。Tera 也支持运行时模板。Askama 在构建时生成 Rust 代码，适合打包的模板，运行时覆盖需要单独的实现。kuku 保持一套渲染器。 [MiniJinja 环境](https://docs.rs/minijinja/latest/minijinja/struct.Environment.html) · [Tera](https://docs.rs/tera/latest/tera/) · [Askama](https://askama.rs/en/stable/)

### 编写模板

内置 Prompt 的说明和示例全部使用英文，包括示例文件名。用户输入、项目指引、记忆、自定义模板和工具数据保留原文。

变量用 `{{ value }}` 插值，分支和列表采用标准的 `if`、`elif`、`else` 和 `for`。条件可组合布尔值、成员判断和有类型的比较。排版可用 `join` 等过滤器，共用措辞可用宏或引用目录内的模板。需要展示模板语法本身时，用 raw 块保留原文。

模板文件名用短横线分词，事实字段用下划线分词。多行分支的控制标记独占一行。插值写成 `{{ value }}`，文字段落之间留一行空行。只做格式整理时保留原有措辞和 `<kuku_delegation>` 等运行时标签。

由渲染器选择能力说明。任务行为用选中的自然语言表达。下面的例子直接告诉模型自己能否收到图像，只有工具可用时才渲染 `view_image` 指引。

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

| 事实 | 含义 |
| --- | --- |
| `agent.model.input_modalities`、`agent.model.output_modalities` | 已解析的模型声明。缺少声明时为 `none`。 |
| `agent.image_input.supported` | 当前 Agent 的实际适配器能否传入图像。能力未确认或适配器只传文本时为 `false`。 |
| `agent.image_input.status` | 机器可读的原因，例如 `supported`、`unconfirmed`、`unsupported_by_model` 或 `unsupported_on_route`。 |
| `tools` | 经过选择和策略过滤后最终提供给模型的工具名。 |
| `models` | 自定义上下文组装时传入的模型信息。会话中按需调用 `list_models` 查询。 |
| `step.permission_mode` | 当前 Step 的实际权限模式。 |
| `host` | 预留给 SDK 宿主提供只读的扩展值。 |

事实沿用现有的来源。例如由模型解析器合并手填和发现的模态，由工具注册表解析实际可用的工具。模板需要一个新的运行时判断时，增加对应的结构化字段。授权和派发等有副作用的决策由运行时负责。

模板的位置决定它接收的数据。系统提示和前置消息使用 Agent 模型、工具和工作区等上下文段事实。Step 内的模板还可使用权限模式等变化中的事实。经常变化的提示放在 Step 后缀。通过 `list_models` 查询已注册模型，实际使用时校验；配置重载不改写既有前缀。运行时生成角色指令时，目录内的 Agent 预设可读取名称、配置的连接和模型、工具名和工作区。后续 Step 复用这些指令。直接传入的 Agent 指令作为文字插入。

### 渲染与验收

- 只要把想改的模板放进自定义目录即可。加载时，kuku 会用内置模板补齐其余文件。Session 保存这份完整的模板目录后，渲染时就只用这一份。缺少必要模板时，错误信息会指出文件名。
- 每份已加载的目录编译一次模板。事实稳定时复用编译结果及已渲染的上下文段。到了配置变更边界，用新事实渲染受影响的上下文段。恢复 Session 时沿用已经提交的文本。
- `include` 和 `import` 按名称引用已加载目录里的模板。工作区指令、Memory 内容、Skill 正文、用户消息和工具输出作为插入值传递。模板指令只在目录资源的原文中解析，插入值按文字保留。
- 按纯文本渲染并启用严格未定义模式。语法错误或必需字段未定义时，在派发前报告模板名和位置。已知的空值按字段契约用 `none`、空集合或 `false` 表示。循环和引用片段也计入渲染工作量和输出上限。 [环境配置](https://docs.rs/minijinja/latest/minijinja/struct.Environment.html) · [严格未定义模式](https://docs.rs/minijinja/latest/minijinja/enum.UndefinedBehavior.html)
- 验证内置模板和自定义模板、能力条件的两条分支、插入值里的模板语法是否按原文保留，以及连续请求的前缀是否稳定。
