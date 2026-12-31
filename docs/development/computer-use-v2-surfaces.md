# Computer Use 2.4：附属窗口与本人续办

基线 `1a7a0b96c4998b2bcb660a8da921c3a9ad20cc1d`，仅本地分支 `cypher/computer-use-v2.4`，2026-12-29。没有在用户应用上重现、点击或抓图。以下证据来自新建的不激活夹具与离线测试，不是第三方应用、登录桌面接管或模型实测。

## 复现及处理

`scripts/cu-e2e/SurfaceFixture.m` 在 `.prohibited` 的独立 AppKit 子进程内对主窗 `beginSheet`。本机探针看到两扇 layer 0 窗，`AXWindows` 只有主窗，`AXFocusedWindow` 是 Sheet，`AXModal` 无值。按钮的底层 CG ID、`AXTopLevelUIElement` 是 Sheet，而 `AXWindow` 是主窗。非模态 `NSPopover` 是输入框的子项，按钮的 `AXWindow` **和** `AXTopLevelUIElement` 都可以指回主窗。只看顶层列表找不到这两个表面；把 AXWindow 直接当事件目的地则会误点主窗。历史工具摘要只表明多次拒绝，不能反推每一步的实际错误。

- 先批准应用，再从 `crates/desktop-control/macos/surface.inc` 解析。按真实进程、启动身份、AX 直接宿主、可见 CG ID、AX/CG 几何、父子双向关系和焦点核实。独立模态 Dialog 必须唯一；只有唯一可证实的原文档才能自动续办。非阻塞 Popover 可显式按 ID 选择，不代替主窗。歧义或无法证明时拒绝，不用标题、位置或层级猜另一个窗。
- `surface.rootId` 是文档，`surface.windowId` 是实际表面。按实际 ID 单窗取图、裁剪和检查控件，不把子窗拼到屏幕或主窗图。换面时原操作作废，`surface_changed` 带新观察。AX 引用传同次 `generation`，图像坐标传 `imageGeneration`（增强视觉帧有 `visualGeneration` 时两者相同），都用 `expectedGeneration`。代际不是权限。系统输入仍需增强同意及 2.3 的 HUD、空闲、真实命中、焦点和每步取消门。
- 通知、位置等决定交给本人。**在原应用处理，再在本机 Cypher 点 Continue**。Stop、Esc、撤权、关闭、超时都会停下。卡片不含代选授权的选项；命令须是当前本机人类对当前随机请求的单一答案，拒绝远端、代理、转发、过期和重复，过期请求不创建新一轮。Continue 不授权、不激活、不重放；核实运行、许可、进程、原文档及其应用内键窗，重新观察后返回 `resumed_reobserve`，由原调用方重新决定下一步。`dispatch` 指被截断的输入（`not_sent` / `dispatched_unverified` / `possibly_partial`），不是应用启动或任务成功回执。
- 仅在原工具仍存活时等待，最多 75 秒，未处理时只再问一次，共用同一截止时间。Antigravity 的外层 `desktop_run` 和内层工具共享余量，等待最迟在外层第 150 秒结束，运行桥第 160 秒中断，给 180 秒 MCP 上限留出退出时间。没有跨进程重启、跨超时或跨用户回合自动续办。停止的本人决定拦住本回合后续所有目标；普通拒绝按父回合、任务摘要及窗口状态去重，重开 actor 前只读复核。去重表不保存标题、输入、图像或任务原文。预览与临时截图仍遵循原有内存 TTL、私有 scratch 和锁释放清理规则。

## 隔离验收

本分支没有构建缓存管理脚本。`CACHE_MANAGER` 指向本机现成受信任的 `scripts/ci/build_cache.py`，在本工作树调用。**只**在已具备 AX 的 macOS 会话中运行下列两个受限用例；禁止改成全体 ignored、原 live 脚本或 VM 全局输入示例。

```sh
export CARGO_BUILD_JOBS=2
cu() { python3 "$CACHE_MANAGER" run verify cargo "$@"; }
CYPHER_CU_SURFACES=1 CYPHER_CU_SEARCH=1 cu test --offline --locked -j2 -p cypher-engine \
  --test it computer_use_search::isolated_engine_ -- --ignored --test-threads=1 --nocapture
cu test --offline --locked -j2 -p cypher-engine --test it computer_use -- --test-threads=2
node --test crates/harness/src/pi/desktop-tools.test.mjs
npm_config_userconfig=/dev/null npm_config_offline=true bash scripts/test-computer-use-e2e.sh --schema-only
```

实际 `DesktopController.execute_tool` → 受限 backend → 原生桥。临时 bundle、PID、窗口来自本次子进程回执。附属窗用例的“已运行”连接由夹具提供，不发 Reopen；Esc guard、批准及本人处理是测试替身。单窗截图仅当已有录屏权限；从不启用显示器流、后台切前台或真实全局键鼠。独立 Dialog 是 AppKit 窗口显式声明的 AXDialog/AXModal，不是系统授权窗。

## 实测记录（代码 `7e807054`）

| 路径 | 结果 |
|---|---|
| 原生 + Engine，2 个受限测试通过 | Sheet 600×260、Dialog 820×564、Popover 652×292，各一次 AX 确认，旧 ref 均被拒。另开一张 Sheet，200×80 局部图定位，实际一次 PID 定向 down/up、一次确认。父窗与旁窗误收、权限按钮回执、激活均为 0。非阻塞 Popover 下方的主窗点拒绝规划，双模态歧义拒绝绑定，两个普通文档不猜选。 |
| 通知预提示 | 中文 `beginSheet` 首次 Continue 未处理，第二次由夹具在应用内撤下再 Continue。原工具返回主窗新观察和新代际，随后定向输入与 Return 搜索一次。这里是真窗口和业务回执，但不是人手点击或系统真的授予权限。 |
| 既有非激活 WKWebView | 一次修前冷开失败：1155 ms 时网页回执和按钮均未出现。另一次仅等 8 ms 第一层 AX 边已非空但页面未就绪；探针测得后面还有 Group → ScrollArea → WebArea。改为同预算内核验嵌套挂接与加载，不重开或重发。终验冷开 1368 ms、再连 66 ms，首观察均含按钮；错误输入目标保持原值。不能据此排除所有冷启动长尾。 |
| 离线 Engine | IT 72 通过、4 ignored（上面两个受限用例单跑，旧 live 两项不运行）。真实内存 RPC 和命令队列，脚本化 harness、Mock 键鼠终点。验证同一 actor 续办、只 Continue 不能完成、同轮 3 次请求仅起 1 个 actor、远端和例程/旧/重复答复拒绝、Esc、撤权、关闭、移动、换 PID、超时、批次截断、普通换面不重置活动防线。 |
| 其他离线门 | desktop-control 7+30（过滤 5 个桌面探测），Engine 库 16（另 1 个浏览器 ignored），harness 4+1，proto 7，UI 卡片 2。与 IT 合计 Rust 离线 139 项。Pi 工具 12、worker 2、离线暂存 Claude SDK 和 Agy 2，共 16 项。并非全仓 CI。 |

`cargo fmt --all --check`、`git diff --check`、五包 `clippy --lib --tests --examples -- -D warnings`、三个 Obj-C 入口 `-Wall -Wextra -Werror -Wno-unused-parameter -fsyntax-only` 通过。UI 测试链接器有 `__eh_frame` 大小警告，依赖 `block` 和 `proc-macro-error2` 有 Rust 未来兼容提示。夹具退出时由测试回收子进程和临时目录。未重启、安装、推送、合并或发布。

## 边界

授权识别依赖可读取的 AX 结构、有限的多语言风险信号及已知系统代理身份，不理解任意语言、纯图片、自绘权限或网页内所有暗示。嵌套过深、树过大、几何不一致、无可证实焦点、异进程嵌入控件或复杂窗口组合可保守拒绝。系统级代理只检查身份与可见性元数据，不读取其内容；普通非阻塞弹层不保证可获得系统键窗。WindowServer 校验和异步事件接收不是原子操作。未验证真实系统权限对话框、真人点卡、签名版 TCC、物理 Esc、真实前台接管和全局拖动；需要独立登录环境。不能以本次结果证明任意应用无误点或常用地图应用已实测可用。
