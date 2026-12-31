# Computer Use 2.3：按应用选择的视觉与系统输入

2026-12-29 · `cypher/computer-use-v2.3`，父基线 `ce4d224b0a9167c14022e8c0c23b91cb9e59a99c`。**仅本地实现和受限验收，不建议作为已验证的全局控制版本交付。** 本机是共享日用桌面，未运行任何真实系统投递、置前或屏幕采集测试。未启动、安装或重启 Cypher。

## 使用与权限

- 不新增接管工具、切换模式或由模型提供的授权字段。同一张 App 卡的主按钮 **Background only** 不置前；**All non-sensitive apps (targeted)** 保留原有通用定向权限及显式 focus，不含系统输入；**Deny** 拒绝；**Allow system mouse & keyboard** 只对该 App 明确允许必要时置前和系统键鼠，可能移动光标、打断操作。说明在卡片主体和纯文本两处，不必展开详情。Esc 或 Stop 中止。
- 增强选项在原有序号之后，不是默认或快捷键批准。桌面主卡和 Needs you 使用相同答复映射；窄卡不把不同范围折叠成同一图标。新版客户端发送独立、版本化的确认标签，旧客户端仅回显选项不会升级。此标签是兼容性握手，**不是密钥**。只接受当前唯一问题的唯一精确答复；远端/代发命令不可确认。现有本地交互运行凭证、代理身份、会话、ReadOnly、设置和权限检查仍然有效。
- 系统范围只存在内存中，按 chat、运行身份、bundle、PID 和进程启动时间约束。冷启动还核对解析路径及实际进程，失败不保留 PID 0 的许可。已批目标重新观察不再申请权限。停用、配置/权限收紧、Esc、Stop、取消撤销；普通锁释放销毁截图、AX 代际及投递上下文。通用授权和旧授权不升级，如要变更范围先停止。显示器单独审批；不会为了 settle 自动启用显示器流。隔离 Chrome 不走该路径，网页开过后同一运行也不继承先前的增强权限。
- 原生 `open_app` 默认仍非激活。要自动选路就省略 `activate`、`focusMode`；`activate:false` 或 `open_app` 明确指定后台时限制后续自动置前。`desktop_act` 显式 `background`、`foreground` 都仍为定向输入，后者需已聚焦并真实命中。`desktop_run.backgroundOnly:true` 是限制项，即使父会话授权增强，actor 也不能置前或发系统输入，不能与 `browserUrl` 同用。自然语言中的“不打断”仍需调用方正确传达此约束。

### 单次意图

1. `desktop_windows` 打开或 `desktop_screenshot` 指定 `windowId`。需要放大时加 `region`（全局逻辑点），不含光标。新授权可用时截图元数据含 `visualGeneration`；组合观察在 `screenshot` 下。只使用该截图的像素位置，不能拿显示器、浏览器或 AX 代际替代。
2. `desktop_act` 传单个 `action` 和 `expectedGeneration`（取 `visualGeneration`）。引擎投递前判断是否可后台工作；嵌入网页、Chromium 系、无语义子控件的已验证画面、需要按住的拖动等可选系统路径。AX 语义操作仍显式使用同一份 AX 观察的 `generation` 和 ref，不把普通 click 偷换成 Command-click 或 AXPress。已尝试定向投递绝不再换路补发。
3. `not_sent_reobserve` 表示画面已变或刚置前，**没有发送请求的键鼠动作**。只按新图重新定位，不使用旧点。`dispatched_unverified`/`system_input` 表示已投递，**不是成功回执**。检查新窗口图、焦点和真实的页面/业务结果。`system.interrupted` 表示可能只投递一部分，停止，不能补发。`effectVerified:false` 与 `goalVerified:false` 不因图变、标记、工具返回或模型 Completed 自动变真。

## 防误点边界

`crates/engine/src/computer_use/controller/visual.rs` 在窗口捕获前后绑定环境，保留单帧、裁剪请求和一次性代际。`crates/desktop-control/src/system.rs` 负责告知、空闲、核对与动作顺序；`crates/desktop-control/macos/system.inc` 负责 macOS 最后一跳。主要限制：

- 画面有效期 45 秒；动作预算 8 秒。先确认可见、可用 Esc 停止的 HUD，至少显示 350 ms，要求物理输入空闲 700 ms，最多等待 2 秒。沿用只监听事件 tap，只累计活动和按住状态，不读取键入字符串或记录按键轨迹，不拦截事件。使用显式放行物理事件的合成源；不借剪贴板。
- 仅在唯一可见普通窗、原前台与键窗仍未变化时发一次激活请求。既检查请求结果，也检查实时 AX 前台和焦点窗；成功也不继续旧动作，而是返回新观察。不尝试强制恢复焦点。目标已前台时重采相同窗口、缩放、裁剪和编码，映射或像素变化不沿用旧坐标。动态内容、光标闪烁等可能导致保守重观察。
- 每步检查运行、撤权、进程、屏幕布局、窗口、焦点及活动；指针需 CG 层级、真实系统 AX 点查和接收者检查一致。安全自绘窗口/组/网页区域不要求存在 Press 动作；归属、角色、敏感性或焦点无法证明则拒绝。多可见窗不猜激活目标，跨屏拖动、弹窗/模态、受保护字段等可能受限。
- 系统路径限普通左键单击、移动、滚动、左键窗口内连续拖动、已验焦编辑框的短 Unicode 文本和窄白名单按键（Return、Tab、Space、Backspace、方向键、Shift+Tab/方向键、Cmd+A）。不合成独立修饰键按下，不接受控制字符、粘贴或任意系统快捷键。每次持按移动都检查系统按住态；取消/错误/释放锁时最多做一次必要的 up，决不跳到未到达的终点。若原位置已不安全或有物理冲突，不发全局 up；仅在原进程/窗口仍可辨认时尝试定向释放。
- **非原子性**：WindowServer 在最后一次校验与实际事件处理之间仍可能切换目标；异步激活也可能晚到。事件已发出无送达保证，up 可能完成控件动作；失焦、物理冲突、TCC 立即撤回、目标消失或进程强杀时，无法保证系统按住态已清除。没有拦截用户事件、修改目标进程或后台守护强行抢回控制。没有真机验证这些竞态。

## 证据与复现

**真实非激活夹具**：`scripts/cu-e2e/test-search.sh --raw` 基线退出 1。标准 WKWebView AppKit 收到 2 个定向事件，`command=0`，DOM `downsDelta=0`，提交仍为此前 Return 的 1。遮挡窗无输入，456 次顺序采样无反转、614 次光标采样无漂移。`CU_ROUNDS=2 scripts/cu-e2e/test-search.sh --cycles` 两轮通过，定向事件各 71；语义按钮每轮初页及三次重载，合计 8 次，不是原始鼠标验证。探针编译时排除系统投递代码。

真实 `DesktopController.execute_tool` → 受限原生后端 → 自有 `.prohibited` AppKit + WKWebView 子进程：第一次冷开 1251 ms，`loadReceipt=false, button=false`，首观察失败。窗口先于网页挂接出现。将 `open_app` 剩余等待预算用于已验证 AX 宿主组缺失的子树边（最多 600 ms，捕获前，不重开或重放动作），也处理成功返回的空子数组。修后独立两轮首次/重连为 1449/57、1485/40 ms，均 `loadReceipt=true, button=true`。真实能力探测分别选择原生框 targeted、网页按钮 system，**未发系统事件**。地址栏、网页多块 Unicode、准确一次语义提交、旧 ref 和防误写通过。样本不排除冷挂接仍有长尾。

**离线**：MockDesktopBackend 是硬终止的测试后端，不进入激活、系统投递、真实键盘监听、HUD 或采屏。真实 Engine、内存 RPC、直接和委派凭证、权限卡、共用动作顺序，macOS 构造真实 `CGEvent` 并检查类型、位置、标签、标志、滚动或 Unicode 后销毁。只能证明路由和构造，不能证明系统送达、真实 DOM/Canvas 或物理 Esc。

### 本轮验收记录（代码截至 `c1daa99f`）

| 门 | 结果与边界 |
|---|---|
| Rust 离线 | 130 项通过：desktop-control 7+30（过滤 5 个桌面探测），Engine 库 16（另 1 个真实浏览器 ignored），IT 65（另 3 个 ignored，仅受限搜索另跑），harness 4+1，proto 6，UI 1。非全仓 CI。 |
| 授权与路由 | 真实排队命令中，远端与 routine 的相同确认均拒绝，本机人类来源确认通过；直接及模拟跨 harness 委派均走真的 Agent RPC。验证旧选项、混合/空/错 ID、会话隔离、明确后台、通用许可不升级、独立显示器、撤销、拒绝及重复代际。UI 测的是按钮/快捷键及出站映射，非真人点击。 |
| 构造及中断 | 单击仅 down/up 且 flags 为 0；按住模拟序列 9 个移动、100 pt 位移、Unicode 分块还原、单次 Return、滚动、负原点 2× 局部缩放。激活失败、等待时切窗、遮挡/弹窗、移窗、旧帧/换屏、失焦、危险快捷键、空闲超时和权限变化均未发 down。中途活动、模拟 Esc、Stop、停用与丢弃调用未续发，持按仅一次清理。**非真实系统按住态或页面业务回执。** |
| JS 及静态 | Pi Node 11、worker 上下文 2、离线暂存 Claude SDK 和 Agy 2 通过。五包 `clippy -D warnings`、UI 编译、VM 示例链接、Swift 夹具 typecheck、生产桥与 SearchProbe 的 Obj-C `-Werror` 语法、shell、fmt、diff 通过。各门按阶段运行，最后增强了排队命令测试并重跑 IT，未因此重链 UI。UI 测试链接器有 `__eh_frame` 大小警告，依赖 `block`、`proc-macro-error2` 有 Rust 未来兼容提示。 |

初期一次并行编辑时原生对象先于新符号更新，链接报告 `_cypher_dc_process_epoch` 未定义，按构建锁完整重编后通过；该次不计作红测。示例直接打印和显式写入的 clippy 告警改用统一终端提示并 flush 后通过。上述首次冷开失败和基线原始鼠标失败保留，不以随后成功覆盖。

历史基点没有缓存脚本。本次在隔离工作树调用现成的 `scripts/ci/build_cache.py` 管理器，使用 `verify` 锁，限制 2 jobs。`CACHE_MANAGER` 应指向已有可信管理器。下列原生搜索仅用于有既有 AX、允许非激活夹具的环境；不要运行旧 live 入口。

```sh
export CARGO_BUILD_JOBS=2
cu() { python3 "$CACHE_MANAGER" run verify cargo "$@"; }
cu test --offline --locked -j2 -p cypher-desktop-control -- --test-threads=2 --skip native_hit_test --skip native_list_windows --skip native_tcc --skip native_background_ffi --skip macos_native_backend
cu test --offline --locked -j2 -p cypher-engine --lib computer_use -- --test-threads=2
cu test --offline --locked -j2 -p cypher-engine --test it computer_use -- --test-threads=2
cu test --offline --locked -j2 -p cypher-harness -p cypher-proto --lib desktop
cu test --offline --locked -j2 -p cypher-harness --test pi desktop_control_injection_gating_on_pi_harness
cu test --offline --locked -j2 -p cypher-ui --lib desktop_app_approval_buttons -- --test-threads=1
cu clippy --offline --locked -j2 -p cypher-engine -p cypher-desktop-control -p cypher-ui -p cypher-harness -p cypher-proto --lib --tests --examples -- -D warnings
CYPHER_CU_SEARCH=1 cu test --offline --locked -j2 -p cypher-engine --test it computer_use_search::isolated_engine_search -- --ignored --exact --nocapture
node --test crates/harness/src/pi/desktop-tools.test.mjs
node --test --test-name-pattern=session-context pi-runtime/pi-worker.test.mjs
npm_config_userconfig=/dev/null npm_config_offline=true bash scripts/test-computer-use-e2e.sh --schema-only
```

### 真实全局事件：未运行

**仅在已确认专用、无用户应用的独立图形登录或 VM，且已有相应 TCC 时**，由操作者本人在交互终端执行。临时 profile、工作树或单独进程绝不等价。`crates/engine/examples/cu_system_vm.rs` 是独立程序，不是测试套件中的 ignored case。需开关、显式参数、双 TTY 和现场键入确认；不能从工具调用。不要在共享日用桌面运行。

```sh
CYPHER_CU_SYSTEM_VM=disposable-no-user-apps cu run --offline --locked -j2 -p cypher-engine --example cu_system_vm -- --isolated-graphical-login
```

程序新建自有目标和遮挡见证进程，审批只认本次目标的随机 bundle、PID 和唯一 App 问题。窗口截图按实际色块像素定位，置前后重新定位。验收要求接收端普通按钮恰好一次、无 meta、准确 Unicode 和一次 Enter 提交、Canvas 连续覆盖与 `buttons=1`、拖块实际位移、见证窗无输入、中途 Stop 后一次释放且登录会话无残留按住态。真实 Esc、并发物理键鼠、跨屏变更、受保护窗口突然覆盖、签名 App、真人点击卡片及第三方 App 仍需专用环境独立实测。
