# Computer Use 2.1 隔离回归续测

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
