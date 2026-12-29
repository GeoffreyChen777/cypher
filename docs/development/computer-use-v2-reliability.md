# Computer Use 2.1 隔离回归续测

基线 `75b8b2be`。仅本次生成的两个非激活子应用、本地非持久页面；不是 Safari。`scripts/cu-e2e/test-search.sh` 走生产桥，`--accept-first` 是对照，`CU_ROUNDS=12 scripts/cu-e2e/test-search.sh --cold-only` 只开窗和检查首帧。每一轮都是新 PID、bundle、窗口、数据目录，编译一次；某轮失败不会被后续通过覆盖。

## 修前证据

- 原版标准页 0/1，地址栏和网页 Return 成功后，点按钮 DOM `downs=0, submits=1`；首击对照 1/1，`downs=2, submits=2`（含编辑框一次）。加接收端探针后再次得到相同结果。两者 AppKit 本地 monitor 都记录 `primary=1, key=0, active=0, web=1, x=295, y=245`；切换事件 subtype 3 → 0 后标准页仍 0/1，已撤回实验。问题在 AppKit 收到事件与非 key WKWebView 接受首击之间，不是 Y 轴反转、打错窗口或键盘窗口错误。不能推断 PID 投递必有鼠标回执。应用级 AX 点查返回 `-25208`，窗口对象返回 `-25201`；不做系统级点查或邻近猜测。
- 首次检查三批为 11/12、14/16、18/20。最后一批在生产 walk 临时记录属性状态：第 6、14 轮 DOM load 后 36.6、26.3 ms 开始 inspect，宿主 AXGroup 的 AXChildren 返回 `kAXErrorNoValue` (-25212)，21.3、24.5 ms 后检查结束，原生框可见，网页缺失。同一个窗口容器再测，18.4、28.8 ms 内子项数变为 1，且 `element_host` 证明是可信的不同进程。不是签名校验误拒；页面 load 不等于挂接完成。诊断不重放操作，迟到子树不算首检通过。
