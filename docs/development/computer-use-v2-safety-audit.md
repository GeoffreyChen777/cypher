# Computer Use v2 安全修复交接（2026-12-29）

**范围**：`cypher/computer-use-v2-safety`，基点 `491af997693ce95f1aed8462f4c1656e39cd0fff`。本地实现提交 `c3485a90`（投递与授权）、`fbc500a3`（取消、投影、预览及回归）、`8de628da`（隔离夹具）、`c2cefcf3`（匿名管道、原生离线断言）。未合入、推送、升级版本或启动、停止、重启任何 App。依照任务提供的编号和目标版本控制流核对，未另取原审核会话。

**结论**：删除隐式置前与全局输入，不再借用系统剪贴板。后台不安全时拒绝；前台也要已聚焦且真实命中，仍按 PID 投递。保留非激活启动、遮挡窗口捕获、定向键鼠、AX、批量与 warm runner 的代码路径。离线验证不等于验证了 macOS 实际送达；建议继续保持未合入。

## 编号对照

“已改”指生产代码已修改，证据列区分离线测试、静态核对和仍需真机确认的内容。未把私有符号可见当作 ABI 或效果验证。

| 编号 | 状态与改动 | 验证依据 / 限制 |
|---|---|---|
| B1、H1 | 已改：删除 Chromium 临时激活、全局事件与伪造后台 hit；无绑定、显示器截图后、越界、跨窗拖拽和失效批次均拒绝。 | Engine 路由、遮挡、错窗、拖拽与无投递断言；原生仅有 `CGEventPostToPid`。未知应用的 first-mouse 接收能力无法由该 API 证明。 |
| H2、H9 | 已改：锁持有完整窗口快照；整批预审并逐步核对 PID、bundle、窗口、可见性、几何和策略。原语互斥，`desktop_run` 外层不占原语锁；拒绝并行重绑，执行核对 AX 代际与 native token。 | `stale_geometry_and_pid_in_mid_batch_reject_remaining_steps_before_post`、`dropped_call_and_revocation_cancel_worker_and_cannot_rebind_e1`；不能消除 WindowServer 最后一次检查与系统投递间的外部竞态。 |
| H3、M13 | 已改：键盘要求 AX 焦点窗口与实际元素归属一致；跨 PID 代理拒绝。按路径检查 SPI，不再拿相同标题、首个窗口或猜测几何兜底。 | 自 PID、能力结构与 mock 前台焦点测试；跨进程 WebKit、菜单、输入法及私有 ABI 未真机验。 |
| B2 | 已改：窗口元数据解析独立于可见列表；审批在 AX/截图之前，原生复核 owner 与几何。逐显示器审批；非敏感应用通行不包括显示器；仅主屏审批后才启用主屏流。 | `unverified_or_reused_window_never_captures_or_rebinds_input`、`offscreen_capture_requires_approval_and_never_enables_background_input`、显示器单独审批和流生命周期测试。 |
| B3 | 已改：启动前重解析、PID/bundle 一致性检查；不按名字退回其他进程；仅绑定唯一可见窗口，报告 requested/actual activation 和 windowStatus。已运行且启动完成的非隐藏应用，仅在屏幕无普通窗口且 AX 确认窗口数为零时，才向原 PID 发送一次非交互 Reopen，不借用全局输入。 | 独立 AppKit 夹具验证：PID 不符或取消时零投递，无窗口时重开一次，再次调用不重复；隐藏、最小化及查询失败走离线分支测试。未实测 Safari 或同名安装包。 |
| B4、M1 | 已改：删除 pasteboard provider、读写恢复、合成粘贴及其同步等待；中文、多行、emoji 按不拆代理对的 UTF-16 块定向投递；`paste:true` 批次预拒绝。 | Unicode 往返、显式拒绝无锁无投递、staged 字段保真；未读取或修改实际剪贴板。 |
| H4、H6、H7、H8、M2 | 已改：移除激活点附加点击、808 observer、合成激活/反激活与强制恢复用户焦点的异步任务；保留自 PID 防线，HUD/overlay 的 AppKit 操作走主线程。 | 静态删除检查、自 PID 离线程防线测试。没有真实 AppKit、用户切窗、启动抢焦点实测。 |
| H5、M12 | 已改：Esc 监听不可用时拒绝突变；停止或撤权先关闭投递入口，已进入的短同步投递结束后才返回；抬键/抬鼠标清理例外。丢弃 RPC 取消服务端任务，Esc guard 不在状态锁内 join。 | Esc、Stop、审批撤回、权限收紧、丢弃 future 与真实内存 RPC 取消测试；未验证硬件 Esc、系统撤销 TCC、操作系统已接受的异步启动。 |
| H10、H11 | 已改：菜单拒绝禁用、歧义和未证明的中间节点，不试按叶子；仅 ActionUnsupported 可由 Pick 改 Press。 | 菜单别名/权限测试和原生分支核对；动态菜单不支持时可能需显式观察。 |
| H12、H13、M3 | 已改：修正 frontmost CF 双释放；inspect 不写增强 AX 属性；校验 bulk 结构、数目、incomplete、必需字段与上限，不确定安全属性时省略 value。 | 原生合成字典、AX 限额与隐私用例；未实测不同系统版本的私有 bulk 返回结构。 |
| M4、M5、M6 | 已改：离屏裁剪按原图实际比例向内取整，失败不发整窗；一次性 ARC 结果交接；部分观察清除旧状态，落盘后才发布截图元数据。 | 原生合成位图、完成/超时两种顺序、部分观察与 scratch 释放用例；未对真实 SCK/SkyLight 做压力测试。 |
| H14、M9、M10 | 已改：模型观察与持久化投影分开；journal、订阅和 UI 只留允许字段。旧路径字段改为不透明句柄，内存缓存限 16 项、16 MiB、120 秒，绑定运行、设备、聊天与条目；无 ToolResult 终止时也隐藏进度。 | `journal_and_doc_only_receive_safe_projection_preview_survives_scratch_release`、缓存过期/跨身份、GPUI 模拟测试；不处理外部模型提供商自有历史或用户主动发送的文字。 |
| H15 | 已改：EngineRpc 与 AgentRpc 共用运行身份检查。交互根和委派 actor 分权，普通子任务、远程来源、非交互、已停放或失效调用无权。独立驱动使用匿名管道，Pi 共享 worker 走会话私有字段。 | 双 RPC 缺失/错用凭证、非本地与过期、管道子进程读取、worker 隔离。需要连同配套工具与 worker 代码部署；旧方缺凭证会拒绝，不降级为 chatId 信任。 |
| M7、M8 | 已改：连续尾部等待抵扣 settle 预算；固定延迟和真实稳定分开，记录失败采集耗时。仅 Completed 且无其他失败条件算成功，不重放无 Done 的目标；失败保留恢复图片。 | Smart Settle、尾部等待与七类 runner 终态覆盖，包括无 Done、无文案错误、Completed 同时带错误。 |
| M11 | 已改：Rust、TS、委派提示与 schema 同步真实默认值、预览、等待和输入限制；共享目录移除 goal 展示。 | prompt 逐字同步、Node、离线 staged SDK 注册和 Zod 解析后对象全等；未运行 iOS XCTest。 |
| H16、H17 | 已改：自动审批只接受唯一结构化 fixture bundle 与本次子 PID，拒绝显示器及未知请求；移除系统剪贴板操作。 | `approver_checks_exact_bundle_pid_and_no_other_target`、静态搜索；未执行 live 测试。 |
| M14、M15 | 已改：夹具记录 resign、采样顺序、最大偏移、最大采样间隔及端点；主轮与 warm 轮要求结构化完成、真实步骤、准确 submit 和无错误。认证 SKIP 仅匹配明确错误。 | 两个 Swift 夹具 typecheck、离线终态判定测试；采样不保证观察到采样间隙内的每一次瞬变。 |
| Low / Nit | 已改：tap 只计本进程且检查容量；拖拽逐投递检查并清理；混合 route 为 mixed，保留逐步 route；默认 trait 不接受非空 target；夹具原子写、从源码新建、父进程退出保护；移除重复自 PID 断言、旧 staged 版本文案。 | 相关 Rust、Swift、shell 和静态检查；异常退出清理未实机演练。 |

## 代码入口

- `crates/desktop-control/macos/bridge.m`、`crates/desktop-control/src/macos.rs`：原生窗口、输入、AX、捕获、Esc。
- `crates/engine/src/computer_use/controller.rs`、`crates/engine/src/computer_use/runner.rs`、`crates/engine/src/rpc/computer_use.rs`：审批、锁、运行资格与终态。
- `crates/engine/src/session/engine/run_task.rs`、`crates/proto/src/view/desktop_projection.rs`、`crates/engine/src/computer_use/preview.rs`、`crates/ui/src/transcript/images.rs`：持久化投影及本地预览。
- `crates/engine/tests/it/computer_use.rs`、`crates/engine/tests/it/computer_use_live.rs`、`scripts/test-computer-use-e2e.sh`：离线回归及隔离 live 入口。

## 本地验证记录

Rust 命令使用 `CARGO_BUILD_JOBS=2 CARGO_TARGET_DIR=/tmp/cu-v1.3-target`。仅复用编译缓存，未安装其中的二进制，未清理共享缓存。以下是本次实际选择的子集，不是完整工作区 CI。

| 命令 | 结果 |
|---|---|
| `cargo fmt --all --check`、`git diff --check 491af997..HEAD` | 通过 |
| `cargo test --locked -p cypher-desktop-control -- --skip native_hit_test --skip native_list_windows --skip native_tcc --skip native_background_ffi --skip macos_native_backend` | 6 个库测试、29 个集成测试通过；显式过滤 5 个会探测真实桌面、光标、应用或 TCC 的用例 |
| `cargo test --locked -p cypher-engine --test it computer_use -- --test-threads=2` | 48 通过，0 失败；2 个已有 `#[ignore]` GUI/LLM 用例未运行 |
| `cargo test --locked -p cypher-engine --lib computer_use` | 8 通过 |
| `cargo test --locked -p cypher-harness --lib desktop` | 4 通过，包括独立 Node 子进程读取匿名管道和 Rust/TS 提示一致性 |
| `cargo test --locked -p cypher-proto --lib desktop` | 3 通过 |
| `cargo test --locked -p cypher-ui --lib transcript::images::tests::desktop -- --test-threads=1` | 5 通过，使用测试上下文，无实际窗口 |
| `cargo clippy --locked -p cypher-desktop-control -p cypher-engine -p cypher-harness -p cypher-proto -p cypher-ui -p cypher-rpc --lib -- -D warnings` | 退出 0 |
| `node --test crates/harness/src/pi/desktop-tools.test.mjs` | 9 通过 |
| `node --test --test-name-pattern='session-context' pi-runtime/pi-worker.test.mjs` | 2 通过 |
| `bash -n scripts/test-computer-use-e2e.sh`、`npm_config_userconfig=/dev/null npm_config_offline=true bash scripts/test-computer-use-e2e.sh --schema-only` | 通过；离线新建 staging，只运行 Claude SDK schema 注册/字段保真 1 项，未启动模型 |
| `swiftc -typecheck -module-cache-path /tmp/cu-lynx-swift` 分别检查 `scripts/cu-e2e/CuDecoyFrontApp.swift` 和 `scripts/cu-e2e/CuTestTarget.swift` | 两者均退出 0，未运行夹具 |

合计 Rust 103 项、Node/SDK 12 项通过，0 失败。Rust 复跑日志 `/tmp/cu-lynx-final.log` 末行为 `EXIT:0`；UI 测试链接器有 `__eh_frame` 大小警告，依赖 `block` 和 `proc-macro-error2` 有 Rust 未来兼容提示。

**交付边界**：本轮不宣称原生后台输入在所有应用可用。`CGEventPostToPid` 无接收回执；未知 first-mouse、系统快捷键处理、跨进程 AX 与无障碍权限变化需在专用登录环境复验。遮挡窗口截图、真实屏幕过滤、物理 Esc、真实审批、连续焦点/光标数据、签名 AppKit 进程、真实 Pi/Claude/Antigravity 会话均未运行。没有以旧版 live 数据代替本次结果。
