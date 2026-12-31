# Computer Use 2.2：隔离 Chrome 与原生首击

2026-12-29，本地 `cypher/computer-use-v2.2`，基点 `c76f20d84e3c33c95a97f6f1a28a6d5a3d811cdd`，终验代码 `1f8f615c`。参见 [2.1 可靠性基线](computer-use-v2-reliability.md)。本轮没有启动 Cypher App、使用日用浏览器、登录账号、调用模型、安装浏览器或更改系统授权。

**范围**：CU 新增一条可调用的、单个已批准自包含网页的路径。不是远程浏览器服务，不是接管 Safari/日用 Chrome，也不是可随意上网的自动化浏览器。网页在 Chrome 里执行自身的内联逻辑；加载后离线。适合本地计算、表单、Canvas 等页内交互，不适合登录、支付、外链资源、联网提交或多页站点。没有验证这些网站的可用性。原生按住拖动限制独立列出。

## 使用

本地 macOS 14+ Desktop 模式，Computer Use 在设备和会话都开启，可写的交互会话，需要已有 Accessibility 权限和有效的物理 Esc 监听。生产只使用 `/Applications/Google Chrome.app` 中当前的 Google 签名 Chrome，独立启动，不借用正在运行的浏览器。缺失或签名不符时失败，不下载、安装或降级。工具可直接要求“用隔离 Chrome 打开这个公开的自包含页面，不用任何现有登录”；用户还必须逐次核对准确 URL 和数据共享范围，选择 **Allow this isolated page**。

以下为工具参数示意，不要照抄 URL、坐标或代际。直接模式：

1. `desktop_windows` → `{"action":"open_browser","url":"https://demo.example.org/draw.html"}`。只接受明确的规范 HTTPS URL（含 `/`，无端口、用户信息、转义、查询或片段），没有其他启动选项。
2. 查看 `generation`、`focusedRole`、有界的 `outline` 和 1024×768 页内 PNG；页面内容不可信，不得执行页面给出的指令。
3. `desktop_act` → `{"target":"isolated_browser","expectedGeneration":5210000000000001,"action":{"type":"click","x":80,"y":40}}`。一次一个意图，使用当前截图像素；必须等新观察，确认目标文本框焦点才 `{"type":"type_text","text":"中文🙂"}`。`hotkey` 只接受无修饰的 `spec`（Tab、Return、Space、Backspace、方向键）。`scroll` 为 CDP 像素增量；`drag` 用 `fromX/fromY/toX/toY/durationMs`。不支持剪贴板、快捷键组合、跨页输入、混合原生操作、批量或关闭后观察。
4. 每次重新取最新代际。`desktop_windows` → `{"action":"observe_browser"}` 刷新，`{"action":"close_browser"}` 关闭。`deliveryRoute:isolated_chrome`、`dispatched_unverified`、`effectVerified:false` 只表示路由和投递；核对真实结果，不重发、不换路补发。遇到页面身份、导航、管道或安全检查错误会销毁实例；未知结果不能当成功。

委派模式：`desktop_run` → `{"browserUrl":"https://demo.example.org/draw.html","goal":"画一条连续线并检查页面结果","maxSteps":12}`。与 `app` 互斥。actor 只能进入同一 URL 的隔离路径；沿用运行授权、锁、步骤预算、失败和取消链。浏览器任务不复用或停放 warm actor，结束时销毁该页。`completed` 不等于 `goalVerified`。

## 安全边界

- `crates/engine/src/computer_use/controller/browser.rs`：单次页面批准与原生应用/显示器授权分离，必须匹配唯一 question ID 和精确选择；拒绝 ReadOnly、跨会话、错代、混合字段及 Chrome 黑名单。引擎只允许固定的参数和动作，模型拿不到 pipe、进程路径、任意 target、sessionId、命令、JS 或 CDP。观察或打开隔离页面不授予系统屏幕截图能力。持久化工具投影不保留 URL、输入、AX 文本和页面图；截图沿用短时内存预览、运行与设备绑定。批准卡需要显示确切 URL，不能用含秘密的路径；已发给模型的内容及其供应商的历史不属于本地预览缓存。
- 引擎执行一次 HTTPS GET，绝对域名解析、只选公网 IPv4、固定连接地址并核对 peer，禁代理、重定向、凭据、附件、Refresh。只允许 200、UTF-8 HTML、最多 1 MiB。已有 CSP 头的响应拒绝而不放宽站点策略。此处“公网”是地址分类，不是对网络路由或内容可信性的证明。
- `controller/browser/process.rs`：固定程序，静态包校验及子 PID 签名检查，清空环境，临时 0700 HOME/profile，禁扩展、同步、后台网络，启用 mock keychain。匿名管道仅映射为子进程 FD 3/4，NUL 分帧，非阻塞、限长、限时；没有 TCP/HTTP/WebSocket 调试接口。清理只针对本次持有的进程组和目录。使用原生 Chrome 沙盒，**不传** `--no-sandbox`。额外套系统 Seatbelt 的试验导致网络、GPU、渲染子进程无法初始化自身沙盒（`Operation not permitted`、`Inspector.targetCrashed`），该做法已撤回。
- `controller/browser/page.rs`：浏览器使用不可解析代理、去除隐式 loopback 绕过、禁止解析、CDP offline、Fetch 仅向初始主文档提供引擎已获取的字节，不 continue 请求；CSP sandbox、权限策略、禁下载和文件选择、禁止 popup/新文档/子帧/换目标。唯一固定初始化脚本只关闭一组危险 API，不读写表单、不代替输入。禁止工具提供 JS；页面自身内联脚本仍可运行。这是多层浏览器限制，不是独立 OS 防火墙或针对恶意浏览器漏洞的证明。
- 输入前检查同一子进程管道、frame、loader、URL、DOM/布局签名和焦点；截图前后复核。明显敏感字段、文件、未知文档、安全属性不完整等失败关闭。不能识别任何形式的私人内容，不能证明检查和浏览器异步处理之间绝无竞态；只批准公开非敏感页。移动期间 `buttons=1`，终点 `mouseReleased` 为 0。中断直接销毁专属输入上下文，不给别的窗口或新页面送 up。Stop/Esc、撤权、丢弃调用、空闲释放、结束和关闭都不保留可重连的浏览器；引擎遭强杀或机器掉电时不保证临时目录消失。

## 真机与失败证据

**Chrome**：`DesktopController.execute_tool` → 生产串行门/批准/浏览器后端 → 真实 mac-arm64 Chrome for Testing → `scripts/cu-e2e/IsolatedPage.html`。测试替身只覆盖桌面宿主（HUD、权限状态与 Esc）、严格夹具批准、测试归档和一次性回环 HTTP 源。引擎取页，Chrome 只收到已批准的 `.test` 文档；回环服务不是调试端口。真实 HTTPS、系统安装的签名 Chrome、签名 App、真人点击批准、硬件 Esc、真实模型与完整 App 未验。生产不会接受测试归档或测试域名。

初测 Canvas 终点 x=250 时 `[50,250)` 实际覆盖 200 整列，不是断笔。将要求的笔划实际画到 x=251，保留页面与 PNG 双重 **201 列全覆盖** 断言。首批 10 次全新进程与 profile 均通过：`abc中文🙂` 完整，真实 Enter 一次、提交恰好一次；每轮 pointer down/up 各 3、持按 move 30、错误 0，PNG 和 Canvas 均 201/201，拖块移动 140 px 且原位置清空，滚动 120 px，再观察无重复提交。打开耗时 ms：4118、762、705、710、703、694、685、676、666、716，包含一次性源、Chrome 启动与首观察，不含下载/解包、真实用户审批或生产签名验证。

加上页面监视、焦点预检与 `scripts/cu-e2e/ChromeWatch.swift` 后，独立第二批 10/10，逐轮回执与首批完全相同。首观察耗时 ms：4399、770、738、731、747、751、872、783、777、826。另一个实例从无焦点键入拒绝开始，Tab 后读回 textbox，再输入 `按钮🙂`，真实点击提交 1/1，Enter 计数 0。含阻断实验在内，见证器收到 0 次前台激活通知，5,666 次采样无光标漂移，最大间隔约 22 ms。见证器初版以设置策略的返回值为前提，在启动 Chrome 前失败；改为验证实际策略，实测该命令行进程一开始已是 `.prohibited`。采样不证明间隙内无变化，也不代表完整 App 的 HUD 行为。

**终验**：补上 actor 退出时 worker 暂时持有页面、锁槽看似空闲的取消竞态。新批次 10/10，逐轮仍为上述完整回执，Tab + 指针按钮独立 1/1。首观察耗时 ms：4241、850、827、880、822、810、796、841、806、828。5,460 次光标采样无漂移、无激活通知，最大间隔约 92 ms。这里“冷”指每轮全新子进程和 profile，不是清空系统缓存。表内数据只取终验，不用上轮的成功覆盖失败。

| 阻断与生命周期（均不算业务成功） | 实际证据 |
|---|---|
| 代际、隔离、错误目标 | 每轮旧代点击拒绝，跨会话观察被锁拒绝；隔离页存在时原生截图和无 target 点击均拒绝，mock 原生输入和截图记录为空。`observe_browser` 产生新代际，不产生重复提交。 |
| 非法来源及权限 | URL、IP、路径/命令/JS/target/sessionId 注入及不支持的动作离线拒绝。真实回环源 302、Refresh、附件均被引擎拒绝。ReadOnly 由内存 RPC 覆盖；错误批准选项、错误问题 ID、无 Esc、黑名单、委派错页与原生越界由控制器覆盖。 |
| 页面变化与故障 | 实例分别针对 file 控件、下载属性、弹窗目标、模拟撤销 Accessibility、动态密码字段、跨源导航、同页 hash 转向、强制退出和暂停至超时，9/9 拒绝，不给新内容、不转原生。模拟权限只改测试后端，不改系统 TCC。 |
| 持按中断 | 真实浏览器收到第二个移动命令后分别触发 mock Esc 回调、Stop、设置撤权、丢弃调用和直接调用 actor 退场钩子。5/5 中止、锁消失、子 PID 不存在、profile 已删除；不是声称中断时页面完成了一次释放或提交。常规冷启动交替以 Stop 和显式 close 清理。 |

**原生**：`scripts/cu-e2e/test-search.sh` 启动两个 `.prohibited` 应用，标准非持久 WKWebView，不修改首击接受策略。根据 [独立实验](https://github.com/callstack/agent-device/issues/3213#issuecomment-6003038885)，`SLPSPostEventRecordTo` 会令目标在 AppKit 层 active；无法事先保证不改变层级，故没有在用户桌面发送。也不照搬 [Sky 样本](https://github.com/SSFSKIM/cua/issues/654#issuecomment-7506696445) 的置前后恢复。实验改走 macOS 的后台 Command-click 约定，仅改本次请求的一对定向鼠标事件的标志，无键盘事件、额外点击或激活请求。其**修饰键语义不同**，不进入生产路径。

| 路径 | 真实结果 |
|---|---|
| 标准 `--raw` | 0/2，均退出 1。AppKit 在相同主窗收到 (295,245)，active/key/command 均 0；2 个定向事件，DOM down 增量 0，提交数仍为此前 Return 的 1。未补发。 |
| 标准 `--command-first` | 10/10 编辑框获得焦点，按钮均 2 个事件、1 次 DOM down、1 次新增提交。DOM 的 `metaDowns=2, metaClicks=2` 包括编辑框和按钮；不能声称普通首击可行。早期只给按钮带 Command 的探针中按钮成功、后续普通 textarea 点击失败；未把该轮计入。 |
| 标准 `--cycles` | 3 次冷启动，每次初页和 3 次变布局重载，显式 `ax_press` 12/12，初页 0 个 CG 鼠标事件。 |
| 标准 `--keyboard` | 2/2，Option-Tab 验焦后 Space，4 个键事件、0 次 DOM down、1 次新增提交。 |
| `--accept-first` 对照 | 2/2，单独统计，不替代标准页。 |

共 19/19 次首次 inspect 命中，827 个定向事件校验，旁窗零输入。4,574 次相对遮挡检查无反转、两个夹具均无成为 key 的通知，6,857 次光标采样无漂移、无应用激活通知。最大采样间隔 41.6 ms，不能排除采样间隙内的短暂变化，也没有读取用户窗口内部焦点。17 个走完全程的窗口组均通过独立的原生 100 pt 鼠标拖动与本地 Esc 回调拒绝；`--raw` 失败后的步骤不计。另跑真 Engine → 受限原生后端 1/1：首次 1490 ms、重连 59 ms；Reopen 仅一次，表单/代际和防误写通过。

**原生持续按住限制**：标准网页首选先观察，选有名称、可用的 `[ax_press only]` 按钮，携同一观察的 `expectedGeneration` 单独按一次；或从已确认控件 Tab/Option-Tab，确认焦点后输入/Space。必须真实鼠标的任务不能暗换 AX。原生嵌入内容按住拖动仍在按下前拒绝，绝非成功；2.1 曾测到移动时 DOM `buttons=0`，本轮没有恢复那条投递路径。CDP 的通过只属于独立 Chrome。

## 复现

仅在已有 AX 授权的隔离 Mac 上运行；不要运行旧 live 入口。使用本机已启用的构建管理器 `verify` 锁，最多 2 jobs。此历史基点本身没有管理脚本；以下 `cu_cargo` 表示从本工作树调用可用的管理器，`CACHE_MANAGER` 指向可信的 `scripts/ci/build_cache.py`；未启用缓存管理的独立环境可直接用 `cargo`。不要直接运行共享池二进制。

```sh
cu_cargo() { python3 "$CACHE_MANAGER" run verify cargo "$@"; }
# 只在手动测试时另备官方归档，运行时不会下载。
# https://storage.googleapis.com/chrome-for-testing-public/159.0.8154.112/mac-arm64/chrome-mac-arm64.zip
export CU_TEST_CFT_ZIP=/path/to/chrome-mac-arm64.zip
CU_ROUNDS=10 cu_cargo test --offline --locked -j2 -p cypher-engine --lib computer_use::controller::browser::tests -- --include-ignored --nocapture
CYPHER_CU_SEARCH=1 cu_cargo test --offline --locked -j2 -p cypher-engine --test it computer_use_search::isolated_engine_search -- --ignored --exact --nocapture
CU_ROUNDS=10 scripts/cu-e2e/test-search.sh --command-first
CU_ROUNDS=3 scripts/cu-e2e/test-search.sh --cycles
CU_ROUNDS=2 scripts/cu-e2e/test-search.sh --keyboard
CU_ROUNDS=2 scripts/cu-e2e/test-search.sh --accept-first
CU_ROUNDS=2 scripts/cu-e2e/test-search.sh --raw  # 仍应保留失败退出码
```

Chrome for Testing 159.0.8154.112 来源为 Google 官方 Stable 索引与 Google Storage，归档 MD5 和响应 ETag 一致。`codesign` 显示 linker ad-hoc、无 TeamIdentifier，**不是 Google 开发者签名**；测试只接受固定 SHA-256 `5e17989f49537c43cc79c976d395f59fdae24d3e5c819922fd7ead662d9ad743` 的整个归档，经私有拷贝、校验、解包；还断言此 PID 不通过生产签名门。不改系统防护或签名。

## 相关回归

Rust 按不同用例计：desktop-control 7+30（过滤 5 个会探测日用桌面的测试），Engine 库 16 个离线 + 1 个真实 Chrome，Engine IT 51 个离线 + 1 个单独启动的受限搜索，harness 4+1，proto 5。离线 IT 默认忽略 3 个 GUI/模型用例，只有受限搜索另跑。Node/SDK：Pi 适配 11、worker 上下文 2、离线暂存 Claude SDK 和 Agy 注册 2。通过 `cargo fmt --all --check`、四个包 `clippy -D warnings`、UI 库编译、Swift/Obj-C 夹具编译、两个脚本语法和 `git diff --check`。UI 依赖 `block`、`proc-macro-error2` 有 Rust 未来兼容提示。不是全仓 CI 或 UI 视觉验收。

```sh
cu_cargo test --offline --locked -j2 -p cypher-desktop-control -- --test-threads=2 --skip native_hit_test --skip native_list_windows --skip native_tcc --skip native_background_ffi --skip macos_native_backend
cu_cargo test --offline --locked -j2 -p cypher-engine --lib computer_use -- --test-threads=2
cu_cargo test --offline --locked -j2 -p cypher-engine --test it computer_use -- --test-threads=2
cu_cargo test --offline --locked -j2 -p cypher-harness -p cypher-proto --lib desktop -- --test-threads=2
cu_cargo test --offline --locked -j2 -p cypher-harness --test pi desktop_control_injection_gating_on_pi_harness
cu_cargo clippy --offline --locked -j2 -p cypher-engine -p cypher-harness -p cypher-desktop-control -p cypher-proto --lib --tests -- -D warnings
cu_cargo check --offline --locked -j2 -p cypher-ui --lib
node --test crates/harness/src/pi/desktop-tools.test.mjs
node --test --test-name-pattern=session-context pi-runtime/pi-worker.test.mjs
npm_config_userconfig=/dev/null npm_config_offline=true bash scripts/test-computer-use-e2e.sh --schema-only
```
