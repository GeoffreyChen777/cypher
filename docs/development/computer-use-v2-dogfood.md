# Computer Use 2.1 隔离真机回归（2026-12-29）

**结论：暂不交付。** 真实 AppKit + 多进程 WKWebView 后台搜索的键盘路径通过；标准 WKWebView 后台鼠标点按钮仍失败。首份 AX 快照仍有偶发缺页。未用 Safari 或模型验证。

分支 `cypher/computer-use-v2-dogfood`，首个提交的父提交为 `f76fc97512800c023f7bb15a7317e72930a82539`。`b4c8a92c` 保存未改生产代码的复现；`f57d6dba`、`bbb70333` 修复原生层；`4171793b`、`e7637c5b` 修复 runner；`2c1f3d72` 为终验代码和夹具。仅本地提交。

## 测了什么

macOS 26.6.2，工作线程直接调用生产 Obj-C 桥，包括 `reopen_if_windowless`、窗口绑定检查、bulk/live AX、定向键鼠和取消回调。**不是**运行中的 Dev App、完整 `open_app` RPC、Safari、LLM 或屏幕识别测试。Engine 工具与委派流程另用离线测试。旧 live 驱动会激活诱饵，未启动。

独立临时目录、随机 bundle、空环境、非持久 WebKit、CSP 和仅允许 `about:blank` 的导航策略。两个禁激活的 AppKit 子进程，窗口置后并忽略物理鼠标，遮挡窗与目标同位置同尺寸。验证启动句柄、PID、可执行文件、bundle、窗口号，逐事件核对真实目的地和标签，含抬键/抬鼠标。JS 只实现站点自身的表单和 DOM 回执，不代替被测操作。无剪贴板、全局事件、修改型 tap、桌面截图、真实账号、模型或权限更改。

| 场景 | 修前 / 排查 | 修后实测 |
|---|---|---|
| 无窗 → Reopen → 重连 | 原版已通过 | PASS：只重开一次；重复连接无再次投递 |
| 原生地址栏 | 点击后 `abc` 和 Return 可达。仅设置 AXFocused 报成功并不保证已有键盘窗口 | PASS：原生 AX 写入有回执；没有键盘窗口时 Return 零投递；点击、定向输入和提交计数正确 |
| 网页 AX | 宿主 logical PID 与实际渲染 PID 不同，直接 window ID 失败；AXWindow 和逐级 AXParent 正确。原版看得到原生框，看不到网页按钮 | PASS：热快照、bulk、live 均可读；跨进程节点无可操作 ref。**间歇 FAIL**：冷启动有过宿主组子项数与即时 live 数均为 0，页面已 load；预读导航顺序仍会失败，未保留该实验或用重试掩盖 |
| 搜索框 | 标准 WebView 收不到后台首击。原版报成功但焦点仍在原生框；继续输入并 Return 导致地址栏多提交一次 | PASS：已识别的编辑框未获焦时返回 `pointer.focus-unconfirmed`，重绑观察确认原焦点，定向 Tab 到网页，无附加点击 |
| 网页键盘 | Tab 后 DOM 和搜索框 AXFocused 都为真，focusedWindow 正确，应用级 AXFocusedUIElement 却为 `-25212`；原版拒绝 | PASS：终验 4/4 均复现该状态，唯一焦点证明后仅向宿主发键；`abc中文🙂`、Return、`Found: abc中文🙂` DOM 和 AX 读回一致 |
| 按钮 | 标准页点击返回成功但无 DOM 提交 | **FAIL**：标准页两次均 `mouseDown=0`，提交仍为 1；**PASS**：两次均可用 Option-Tab 确认按钮焦点、空格触发第二次提交。显式接受首击的对照 WebView 两次均 `mouseDown=2`、提交数 2，不代替标准页 |
| 多行和滚动 | 原版滚动可达 | PASS：两块 UTF-16 中文、换行、emoji 精确读回；滚动后 DOM scrollY 增加。滚轮回读窗口字段 51，鼠标用 92；滚轮的鼠标字段 91/92 实测为零 |
| 负例 | 中途曾在夹具发出移窗信号后发现旧点仍被投递；未证明是 WindowServer 延迟还是信号过早。旧计数基线还连带导致一次 Esc 断言失败 | PASS：改为应用确认实际 frame、投递前复核 AX 和 CG 几何；移窗后立即拒绝，Esc 单独计数。异进程 AX、伪装覆盖层、错窗、跨框分块、密码、旧 ref、取消均拒绝，第二窗口正向输入正确 |
| 前台遮挡 | 静态确认原版离主线程不查 AX，且投递前另有只看 CG 顶窗的判断 | PASS（分层）：主队列正常、过期、迟到，真实夹具 AX 反查、同 PID 异窗拒绝；Rust 模拟 Dock 层、真实遮挡拒绝策略。**BLOCKED**：未在日用桌面抢前台或对其他窗口做 system-wide AX 命中，真实 Dock 穿透未证实 |
| runner | 原版 `Completed` 可掩盖未恢复的动作拒绝 | PASS（离线 RPC/单测）：一次未恢复拒绝也不报完成；同目标同类连续 3 次终止，观察不清除动作拒绝；目标切换、成功动作、正常连续操作不误杀。工具投递和任务结果分开标示，不自动推断页面成功 |

终验按固定两组串行执行，保留失败退出码。标准页每次 65 PASS / 1 FAIL，对照每次 61 PASS / 0 FAIL。四次冷快照均通过，不推翻排查期的间歇失败。

| 终验样本 | 定向事件 | 光标采样 | 最大间隔 | 退出码 |
|---|---:|---:|---:|---:|
| 标准 1 / 2 | 35 / 35 | 736 / 698 | 12.5 / 16.0 ms | 1 / 1 |
| 首击对照 1 / 2 | 29 / 29 | 312 / 279 | 19.2 / 13.6 ms | 0 / 0 |

128 个事件的目的地校验均通过，遮挡窗键鼠和滚动计数为零。全程监听应用激活通知与夹具激活计数，2,025 次采样无光标漂移。不是对用户应用内部焦点的读取，也不能排除采样间隙内瞬变。Esc 用独立私有事件源直接调用生产回调，未向系统发 Esc。**未运行**：物理 Esc、真实用户打断、签名应用的 TCC、个人应用或现有实例。脚本等待自建子进程退出并删除临时应用。

## 机制和边界

- 前台预检与投递前共用命中策略。工作线程等待主队列命中最多 160 ms，迟到不授权；只对系统签名、允许的高层和已证实的底层 PID + 窗口组合穿透。不会无条件忽略 Dock。
- 远端内容要求宿主逻辑 PID、Apple 签名渲染能力、屏蔽列表、真实窗口和双向父子链；只读观察与输入授权分离。不用进程名、父 PID 或远端 PID 注入。无唯一焦点、遍历超限或身份不明时拒绝。严格几何、签名和 AX 限制在其他应用的兼容性未证实。
- `CGEventPostToPid` 不提供网页回执。对一般按钮不能单凭投递判断接受，仍须观察真实效果；不得自动重放。下一步应在专用登录环境验证真实前台覆盖层和更多宿主，不以本夹具代替真实浏览器。

## 复现

仅在具备正常 AX 权限和 WindowServer 的隔离环境运行原生脚本。每次新建子进程；退出码 2 表示权限或参数阻塞。第一条保留标准按钮断言，当前会退出 1。

```sh
scripts/cu-e2e/test-search.sh
scripts/cu-e2e/test-search.sh --accept-first
```

离线 Rust 97 PASS：desktop-control 7 + 30（过滤 5 个会接触真实桌面的测试），engine 10 + 50（另有 2 个原有 ignored GUI/LLM）。fmt、clippy、diff 检查通过。Node 9 + 2 + 1 PASS；三个 Swift 文件逐个 typecheck、Obj-C `-Werror` 语法检查和两个脚本 `bash -n` 通过。

```sh
export CARGO_BUILD_JOBS=2
cargo fmt --all --check
cargo test --offline --locked -p cypher-desktop-control -- --skip native_hit_test --skip native_list_windows --skip native_tcc --skip native_background_ffi --skip macos_native_backend
cargo test --offline --locked -p cypher-engine --lib computer_use
cargo test --offline --locked -p cypher-engine --test it computer_use -- --test-threads=2
cargo clippy --offline --locked -p cypher-desktop-control -p cypher-engine --lib --tests -- -D warnings
node --test crates/harness/src/pi/desktop-tools.test.mjs
node --test --test-name-pattern=session-context pi-runtime/pi-worker.test.mjs
npm_config_userconfig=/dev/null npm_config_offline=true bash scripts/test-computer-use-e2e.sh --schema-only
for f in scripts/cu-e2e/*.swift; do swiftc -typecheck "$f" || exit 1; done
clang -O2 -fobjc-arc -Wall -Wextra -Werror -Wno-unused-parameter -fsyntax-only scripts/cu-e2e/SearchProbe.m
```
