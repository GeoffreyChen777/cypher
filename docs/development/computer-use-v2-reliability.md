# Computer Use 2.1 隔离回归续测

**2026-12-29：暂不交付。** 标准页搜索、语义按钮、键盘和首帧通过；原始鼠标在标准 WKWebView 仍无首击回执，依赖系统按住状态的网页拖动不可用。未改动任何日用或 Dev 实例。分支 `cypher/computer-use-v2-reliability`，终验代码 `8e3932cd`，仅本地提交。

基线 `75b8b2be`。仅本次生成的两个非激活子应用、本地非持久页面；不是 Safari。`scripts/cu-e2e/test-search.sh` 走生产桥，`--accept-first` 是对照，`CU_ROUNDS=12 scripts/cu-e2e/test-search.sh --cold-only` 只开窗和检查首帧。每一轮都是新 PID、bundle、窗口、数据目录，编译一次；某轮失败不会被后续通过覆盖。

## 修前证据

- 原版标准页 0/1，地址栏和网页 Return 成功后，点按钮 DOM `downs=0, submits=1`；首击对照 1/1，`downs=2, submits=2`（含编辑框一次）。加接收端探针后再次得到相同结果。两者 AppKit 本地 monitor 都记录 `primary=1, key=0, active=0, web=1, x=295, y=245`；切换事件 subtype 3 → 0 后标准页仍 0/1，已撤回实验。问题在 AppKit 收到事件与非 key WKWebView 接受首击之间，不是 Y 轴反转、打错窗口或键盘窗口错误。不能推断 PID 投递必有鼠标回执。应用级 AX 点查返回 `-25208`，窗口对象返回 `-25201`；不做系统级点查或邻近猜测。
- 首次检查三批为 11/12、14/16、18/20。最后一批在生产 walk 临时记录属性状态：第 6、14 轮 DOM load 后 36.6、26.3 ms 开始 inspect，宿主 AXGroup 的 AXChildren 返回 `kAXErrorNoValue` (-25212)，21.3、24.5 ms 后检查结束，原生框可见，网页缺失。同一个窗口容器再测，18.4、28.8 ms 内子项数变为 1，且 `element_host` 证明是可信的不同进程。不是签名校验误拒；页面 load 不等于挂接完成。诊断不重放操作，迟到子树不算首检通过。

## 迭代中发现

- 负例扩展：按夹具已验证渲染进程的实时签名标识加黑名单。原版 `unique_receiver` 将身份拒绝和「不是编辑框」都返回 nil，指针仍走宿主投递。点击、滚动、移动和禁用按钮点击 **4/4 到达独立否决门**（门无条件拦住，实际事件 0），说明最终变更前只校验宿主还不够。

- 真 engine 跑完搜索后再切回地址栏，给非编辑区一个 `click + type_text` 批次。修前实际为 `blind rejected=false addressUnchanged=false keyCountUnchanged=false`：标准 WKWebView 没获得焦点，旧地址栏误收了键。此前针对「已知文本框」的保护不覆盖空白、无 AX 目标、树不完整或歧义。负例无重发。
- 离线 runner 新负例：旧截图 → Return（`screenshotAfter:false`）→ 直接声称 Completed。第一次 `desktop_run_returns_inline_image_only_on_limit_reached_aborted_or_error` 新断言 `reply.is_error` 失败。旧图不能证明新输入生效。另发现参数解析失败会早于子任务的步骤与拒绝计数返回。

- 只在遍历的工作线程、可信宿主组声明子项能力却返回 NoValue 时按子项数等待挂接，整树共享 80 ms 检查预算，重新验证同一边，未改超时或修改 AX 设置。独立首检复测 24/24。
- 标准页明确 `ax_press` 第一次提交成功（0 CG，WebKit 自己生成了 1 次 DOM mousedown，不能算原始鼠标）。仅此动作，未重发。`--raw` 单独重测仍然 2 CG、0 DOM down、0 新提交，退出 1。应用级点查不可靠，故**不**把 `click` 猜成语义动作。
- 新负例：旧 controller 在没有 `expectedGeneration` 时接受重用的 e1；新 `semantic_press_requires_exact_generation_single_intent_and_no_replay` 初测红（实际返回 background_ax），修复后 engine IT 51/51 通过。原来的宽松反序列化也会忽略普通点击附带的 modifiers 或按压附带的 clicks。
- 新阻断：首击对照中，按钮有鼠标回执但严格拖动业务两次失败。第二次 11 个定向 CG 事件，AppKit 收到 8 个 drag，DOM 收到 down、8 个 move 和 up，终点 x=130 正确，**buttons=0**，依赖按住状态的业务位移为 0（应 100）。与上游 [WebEventFactory.mm](https://github.com/WebKit/WebKit/blob/main/Source/WebKit/Shared/mac/WebEventFactory.mm) 和 [PlatformEventFactoryMac.mm](https://github.com/WebKit/WebKit/blob/main/Source/WebCore/platform/mac/PlatformEventFactoryMac.mm) 使用系统 `NSEvent.pressedMouseButtons` 一致；不是安装版的源码证明。不能靠全局按下鼠标或修改目标程序伪造按住状态。

## 生产路径与安全边界

- `e6b7d1c9` 在同一代际的 AX 遍历中检查挂接；不在 AppKit 主线程等候。挂接后仍按实时进程、签名、黑名单、窗口及双向父子链验证。未把空树直接认作可信，未改动辅助功能设置。
- `59699f57`、`5a951d00` 给有名称、启用、声明 `AXPress` 的可见网页按钮提供 `[ax_press only]` 候选。先 inspect，再发 `{"action":{"type":"ax_press","refId":"e5"},"expectedGeneration":173}`（示例，必须换成同一观察的实际 ref 和 generation）。授权时再次核对窗口、渲染进程、AXWebArea、宿主视口、实时 bounds、名称、角色和 action。在取消门内消费一次性句柄；无 `AXPick`、写值、额外点击或键盘补发。**不把坐标自动换成 AX**，也不按应用名猜测。所有 AX ref 操作现在都要求 `expectedGeneration`；混用字段、错代、按压专用 ref 的批量或写值请求被拒绝。
- `60498e1d`、`8e3932cd` 拒绝嵌入内容或无法验证端点的拖动，拒绝身份解析不完整的指针路径。`e374c6f7` 的编辑框点击使用与键盘同一套接收者证明：应用直接报告的可信焦点优先，否则必须唯一且精确匹配。试验中过度要求全树唯一会误拒绝从网页返回原生地址栏，已撤回该做法。
- `e374c6f7`、`c655abe7`：未证实编辑焦点的后台点击不得带动后续输入；未观察到效果时要求同一目标的新观察。委派运行中无后观察的输入、参数拒绝都不能靠 `Completed` 变成成功。工具报告 `deliveryRoute`、`dispatched_unverified` 和 `effectVerified:false`，`goalVerified:false` 独立于运行终态；新观察只说明有检查依据，不是自动证明目标完成。`e69be3f6` 仅投影允许的路径和状态，不保留表单内容或错误自由文本；修复 8 个旧 Pi 测试构造器缺少 `desktop_grant` 的编译失败。

## 终验（独立批次，不与排查样本合并）

每个按钮试验先完成一次已确认的网页 Return，之后独立请求一次按钮业务；以下是**按钮这一步**的增量。各路由在不同进程，绝不在上一路由结果不明时补发。原始鼠标指 PID 定向下/上事件，不是硬件操作。

| 路径 | 真实结果 | 定向 CG / DOM down / 新提交（每次） |
|---|---:|---|
| 标准页 `--cycles`，首个语义按钮 | 12/12 | 0 / 1 / 1；DOM down 来自 WebKit 的 AX 行为 |
| 同进程再用地址栏 Return 加载三份不同布局，语义按钮 | 36/36 | 0 CG；每页仅 1 次提交，DOM 和 AX 读回均正确 |
| 标准页 `--keyboard`，Option-Tab 验焦后 Space | 4/4 | 4 / 0 / 1 |
| `--accept-first` 原始鼠标对照 | 4/4 | 2 / 1 / 1 |
| **标准页 `--raw` 原始鼠标** | **0/2，退出 1** | 2 / 0 / 0；每轮提交仍为 1，未继续该轮操作 |
| 第二窗口原生纯鼠标拖动 | 20/20 | down、drag、up 各有接收端证据，位移 100 pt |
| 网页拖动 | 安全拒绝 4/4，非业务通过 | 对照每次 0 CG、0 down；仍保留要求业务位移 100 pt 的 `--strict-drag` 断言 |

终验 22 轮首次 inspect 全部直接命中；以下为按执行顺序记录的 `inspectMs`（不含启动和等待本地页面 load，非逐帧截图）。基线冷测 43/48；修复后另有仅首检 24/24、扩大负例前完整循环 12/12，不抵扣失败。

| 批次 | 每轮首次耗时 ms | 定向事件 | 光标采样 / 最大间隔 |
|---|---|---:|---:|
| `--cycles` | 49.8, 47.9, 48.0, 48.0, 60.8, 49.3, 51.6, 62.1, 91.1, 65.2, 53.0, 55.9 | 852 | 5459 / 17.1 ms |
| `--keyboard` | 48.6, 42.4, 47.9, 48.7 | 180 | 1439 / 12.4 ms |
| `--accept-first` | 53.3, 59.7, 57.3, 45.1 | 164 | 1309 / 18.6 ms |
| `--raw` | 44.8, 59.6 | 32 | 1227 / 14.2 ms |

- 22/22 无窗 Reopen 只发一次、再次连接不再打开；地址栏与网页中文/英文/emoji、Return、结果读回均通过。36/36 次重新加载后，即便还没再次 inspect，上一文档的按钮也拒绝，首次新树命中。布局由页面边距改变，目标局部横坐标分别为 269、287、253；不是随机全站覆盖。
- 22/22 轮校验渲染器黑名单对 click、move、scroll、AXPress 及禁用按钮点击的拦截，均未到达独立否决门。20 个走完全程的窗口组通过多行输入、滚动、密码拒绝、无串写/重复提交、窗间切换、跨字段分块、移动旧点和旧按钮、代际、取消负例；两次原始鼠标失败的后半程不计入。
- 1,228 个 CG 事件通过目标和标签校验，遮挡进程无键鼠/滚动，9,434 次采样无光标漂移，未收到激活通知。不是对用户应用内部焦点的读取，不排除采样间瞬变。Esc 使用本地回调负例，不发全局键。结束时按测试路径复查无残留夹具进程。
- `9135e242` 起的真机测试另走 **DesktopController.execute_tool → 原生后端 → 夹具**。仅允许此次子进程的临时 bundle + PID + 窗口，批准卡必须精确匹配；拒绝屏幕、采集、全局窗口列表、HUD 与激活。终验 1/1：`open_app` 带 AX 观察首次 1796 ms、重连 39 ms，均有按钮，真实 Reopen 仅一次；定向点击原生地址栏、输入与 Return、Tab 后确认网页焦点、跨块 Unicode、同代单次 `ax_press`、重复拒绝、DOM 和 AX 结果通过。非编辑区点击后同批输入被拦截，旧地址及按键计数未变。未用真实模型或完整 App；RPC、委派和 SDK 另测，不等同于此路径。

## 复现

仅在有正常 WindowServer 和已有 AX 权限的隔离 Mac 上运行；不向系统申请新权限。每个脚本独立执行，失败保留非零退出码。Swift 页面只实现本地业务和回执，不用 DOM 驱动被测操作。

```sh
CU_ROUNDS=12 scripts/cu-e2e/test-search.sh --cycles
CU_ROUNDS=4 scripts/cu-e2e/test-search.sh --keyboard
CU_ROUNDS=4 scripts/cu-e2e/test-search.sh --accept-first
CU_ROUNDS=2 scripts/cu-e2e/test-search.sh --raw  # 仍失败
export CARGO_BUILD_JOBS=2
CYPHER_CU_SEARCH=1 cargo test --offline --locked -p cypher-engine --test it computer_use_search::isolated_engine_search -- --ignored --exact --nocapture
```

离线 Rust 107 项通过：desktop-control 7+30（过滤 5 个涉及真实桌面的测试），engine 10+51（3 个显式 live 测试未在离线命令中执行），proto 4，harness 4+1。Node/SDK 10+2+1 通过，三个 Swift 文件、Obj-C `-Werror`、shell、fmt、clippy 和 diff 检查通过。复用已有构建缓存，未清理共享资源。

```sh
cargo test --offline --locked -p cypher-desktop-control -- --skip native_hit_test --skip native_list_windows --skip native_tcc --skip native_background_ffi --skip macos_native_backend
cargo test --offline --locked -p cypher-engine --lib computer_use
cargo test --offline --locked -p cypher-engine --test it computer_use -- --test-threads=2
cargo test --offline --locked -p cypher-proto --lib desktop
cargo test --offline --locked -p cypher-harness --lib desktop
cargo test --offline --locked -p cypher-harness --test pi desktop_control_injection_gating_on_pi_harness
cargo clippy --offline --locked -p cypher-desktop-control -p cypher-engine -p cypher-harness -p cypher-proto --lib --tests -- -D warnings
cargo fmt --all --check
node --test crates/harness/src/pi/desktop-tools.test.mjs
node --test --test-name-pattern=session-context pi-runtime/pi-worker.test.mjs
npm_config_userconfig=/dev/null npm_config_offline=true bash scripts/test-computer-use-e2e.sh --schema-only
for f in scripts/cu-e2e/*.swift; do swiftc -typecheck "$f" || exit 1; done
clang -O2 -fobjc-arc -Wall -Wextra -Werror -Wno-unused-parameter -fsyntax-only scripts/cu-e2e/SearchProbe.m
bash -n scripts/cu-e2e/test-search.sh && bash -n scripts/test-computer-use-e2e.sh
```

**未验及下一步**：真实 Safari、签名 App 的 TCC、屏幕识别、用户前台切换、物理 Esc、真实模型均未运行。更大或复杂 AX 树可能因超限或签名/归属不明被拒绝。继续工作需在专用登录环境验证非激活原始鼠标能否得到接收端确认；没有安全的按住状态来源时，保持拒绝，不切前台、不借用全局输入、不修改目标程序。
