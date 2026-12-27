# 遥控器按键状态异常与连续输入丢按键排查报告

- **排查日期**：2026-12-26
- **代码基线**：`main` `ad8465a`（G261225-003 Rust 单技术栈重构合入后）
- **对照基线**：`b56a1bc`（tag `last-node-0.4.0-alpha.1.0.1`，Rust 重构前的 Node/TS 实现）
- **排查方式**：只读代码排查，未修改业务代码
- **重点范围**：`rust/crates/ime-helper`、`rust/crates/ime-remote`（含 Linux 纯 Rust `zbus` BlueZ 驱动、macOS/Windows 平台层与原生壳触发路径），并对照旧 TS 实现 `ime/helper/*.ts`、`ime/remote/**/*.ts`
- **补充信息（2026-12-26 二次反馈）**：问题并非 Linux 独有，**macOS 上也出现类似现象**：
  1. 同样“没有排队”；
  2. 按键按下去之后，可能“按一下错误地进入录音状态”。

---

## 1. 排查的问题

用户反馈重构后输入法（尤其遥控器）出现两类现象：

### 现象 A：按键“按一下开始录音，再按一下停止” / 错误进入录音状态

原始描述：

> 现在这个输入法偶尔会出现遥控器的按键，按一下，然后就开始录音。正常来说应该是按一下松开就跳过，但是它会按一下开始录音，再按一下停止。

补充（macOS 复现）：

> 我在 Mac OS 上也出现过类似的情况，就是没有排队。然后按键按下去之后，可能按一下错误的进入录音状态。

用户预期：

- 正常按住说话时：按下开始录音，松开结束（短按 `<0.3s` 应被取消跳过）；
- 异常表现：按一下进入录音后没有在松开时结束，反而保持录音状态，需要再按一下才停止，或按下一次便错误地卡在录音状态，表现接近 toggle 模式。

### 现象 B：说完一句后马上按第二句没有反应（“排队输入”异常）

原始描述：

> 而且排队输入的能力有问题。遥控器在说完一句话之后，马上按下按键去说第二句话，有概率不能正常的开始录音，表现为和没按下一样。这个属于比较常见的问题。在使用键盘快捷键时，好像没有遇见这个问题。这个问题貌似只存在于遥控器。

补充（macOS 复现）：

> 我在 Mac OS 上也出现过类似的情况，就是没有排队。

用户预期：

- 第一句释放后立即再次按键，应能开始第二句录音，或至少有明确的排队/承接机制；
- 实际表现：大概率/有时无任何反应，表现为按键被丢弃，像没按下一样。

### 背景：代码刚经历整体重构

> 注：来自项目记忆（Hindsight）：`G261225-002` / `G261225-003` 把 `dsh-speech-multi` 的 IME helper、`ime/remote` 遥控器协议栈、Linux BlueZ 驱动（原 Python `dbus`/GLib 脚本）等全部迁到 Rust 单技术栈；基线为 `b56a1bc`，当前 `main` 为 `ad8465a`。本机 Linux 为 CachyOS + fcitx5/Overlay + 物理 G9N9N 遥控器，用户同时在 macOS 上使用 InputMethodKit 壳与同一套 Rust helper。

因此排查重点是：Rust 重新实现时是否丢失了旧 TS/Python 实现中的顺序保证、状态机逻辑或能力协商逻辑；同时结合 macOS 复现，优先锁定**跨平台共享的 Rust helper / 遥控器核心层**，而不是仅 Linux 特有的实现。

---

## 2. 结合 macOS 复现后的结论修正（总览）

macOS 同样复现“没有排队”和“按一下错误进入录音”，说明 **只在 Linux BlueZ Rust 驱动里出现的双 task 乱序不可能是唯一/主要原因**。问题应优先归到 **三端共用的 Rust 代码**：

| 优先级 | 根因 | 位置 | 覆盖平台 | 对应现象 | 是否重构引入 |
|---|---|---|---|---|---|
| **高（跨平台共享）** | helper 对每条控制管道消息、每个 TriggerEvent 各自 `tokio::spawn`，丢失 press/release 顺序；release 先跑会被丢弃，随后 press 开始录音并卡住；下一次 release 才停止 | `rust/crates/ime-helper/src/server.rs:437-440`、`cli.rs:864-869`、`session.rs:820-891` | Linux / macOS / Windows 全部 | A（按一下开始、再按一下停止；错误进入录音） | **是，重构引入**（旧 Node 单线程同步前缀天然保序） |
| **高（跨平台共享）** | `ImeSession` 没有任何 pending utterance/trigger 排队槽位；忙态（`Recording(旧 id)`/`Transcribing`/`Preview`）直接丢弃 remote start 与本地 press；`controller.rs` 又用 `tokio::spawn(finish)` 延迟状态迁移 | `session.rs:913-933, 935-957, 820-869, 1018-1058`；`controller.rs:411-443` | Linux / macOS / Windows 全部 | B（说完一句立刻第二句无反应/没有排队） | **部分遗留 + 重构放大**：旧 Node README 已写明忙态跳过不排队；Rust 异步 spawn 扩大窗口 |
| **高（跨平台共享）** | 重构漏掉“按下时若能力协商未完成则重新请求能力”；macOS helper 内部自动重连并重新 `ready`，但宿主 `darwin/voice.rs` / `voice_session.rs` 忽略 `ended`/`ready`，不重置/不重新协商，可能按下后错误进入录音状态但音频全丢 | `voice_session.rs:113-129, 548`；`platform/darwin/voice.rs:124-126`；`ime/remote/host/platform/darwin/helper/main.swift:259-272, 348-358` | 全平台通用逻辑，macOS 更易触发 | A（按一下错误进入录音/很快被取消） | **是，重构遗漏旧 TS `onStart -> askCapabilities()`** |
| **中（Linux 专属叠加）** | Linux Rust `zbus` 把 AUDIO/CONTROL 拆成两个独立 tokio reader task，顺序不保证；`AudioStop` 先于尾帧时 `VoiceEpisodes::audio()` 自动开孤儿 episode，触发 `on_start` 卡录音；另 `StartNotify` 早于 `receive_signal` | `platform/linux/bluez.rs:165-232`；`voice_episodes.rs:83-101, 115-141` | 仅 Linux（macOS/Windows 走子进程单 stdout 有序流） | A（Linux 遥控器麦克风键短按不跳过、卡录音） | **是，重构引入**（旧 Python BlueZ 单 GLib 回调保序且先订阅后 StartNotify） |
| **中（Linux 专属叠加）** | Linux uinput 注入每次重建/销毁虚拟设备（sleep 150ms + 25ms hold），易丢 down/up 或延迟 | `actions/linux.rs:342-468, 498-506` | 仅 Linux | A/B（快捷键映射偶发无反应、延迟排队） | **是，重构引入**（旧 TS 常驻 Python uinput 子进程） |
| **中（macOS 触发时序放大）** | macOS 遥控器映射快捷键注入仅 keyDown→10ms→keyUp；`DSHHotKeyTap` 会捕获注入事件并分别发 press/release；IMK fallback 用 50ms 轮询发 release；`sendTrigger` 可在 writer/client 两条 socket 间切换 | `ime/macos/Sources/DSHInjector.swift:43-53`；`DSHHotKeyTap.swift:112-129`；`DSHMacInputController.swift:110-128`；`DSHRuntime.swift:280-285` | 仅 macOS（但与 helper spawn 竞态叠加） | A（遥控器按键错误进入录音） | 原生壳未改，但与 Rust helper 新竞态叠加后更易暴露 |
| **设计行为（需确认配置）** | 映射到 `ime: toggle-dictation` 的遥控器键本身只有 Down 事件，按一下开始、再按一下停止 | `cli.rs:711-717`；`session.rs:1018-1058` | 全平台 | A（稳定 toggle，不是偶发） | 否，需检查 `remote.json` |

---

## 3. 现象 A 的详细分析（按路径）

### 3.1 跨平台公共根因一：helper 的 trigger 逐消息/逐事件 spawn，破坏 press/release 顺序

这条路径覆盖：**物理快捷键、macOS/Windows 全局热键、IMK fallback、遥控器映射到 `shortcut` 的按键、任何通过 `{"type":"trigger"}` 的触发**；Linux 与 macOS 都经过同一套 Rust `ImeServer` + `cli.rs` + `session.rs`。

新 Rust 实现：

- `rust/crates/ime-helper/src/server.rs:422-441`：

```rust
let reader_handle = tokio::spawn(async move {
    ...
    let message_shared = Arc::clone(&reader_shared);
    tokio::spawn(async move {
        handle_message(message_shared, socket_id, parsed).await;
    });
});
```

每条 JSON 消息都会新建 task 调 `handle_message`；`trigger` 消息进入 `handle_message` 第 587-595 行调用 `(shared.on_trigger)(action)` -> `keyboard.feed(action)`。

- `rust/crates/ime-helper/src/cli.rs:864-869`：

```rust
let detach_id = hub.subscribe(Arc::new(move |event: TriggerEvent| {
    let session = Arc::clone(&trigger_session);
    tokio::spawn(async move {
        session.handle_trigger(event).await;
    });
}));
```

`TriggerHub` 的订阅者拿到 `press`/`release` 后再次各自 `tokio::spawn` 一个 task。

旧 Node 实现：

- `b56a1bc:ime/helper/server.ts` `accept()` 中：`for (const message of decoded.messages) void this.handle(socket, message)`；
- `b56a1bc:ime/helper/session.ts:775-780` `attach()`：`hub.subscribe((event) => { void this.handleTrigger(event) })`；
- JS 单线程调用 `handleTrigger` 时会同步执行到第一个 `await`：
  - `press` 先同步设置 `startingUtterance = true`、`pendingRelease = false`；
  - `release` 到达时必然看到 `startingUtterance` 或 `state === 'recording'`；
  - `release` 若在启动中到达会被 `pendingRelease = true` 缓存，启动完成后自动 `finishUtterance()`。

Rust 中的竞态路径（Hold 模式）：

1. `press` task 与 `release` task 同时被 spawn；
2. 若 `release` task 先运行：
   - `session.rs:871-891` `handle_release`：当前 `state == Idle` 且 `starting_utterance == false`，直接忽略，release 丢失；
3. 随后 `press` task 运行：
   - `session.rs:831-865` `handle_press`：设置 `starting_utterance=true`，`pending_release=false`，启动录音；完成后 `state=Recording`，无待处理 release，录音保持；
4. 用户再次按一下：
   - Hold 模式下 `handle_press` 第 866-868 行只处理 `Recording && Toggle`，press 不做任何事；
   - 随后的 release 在 `handle_release` 看到 `state == Recording`，调用 `finish_utterance()` 停止录音。

表现：按一下（press+release）后进入录音且不退出（release 被丢）；再按一下（下一次 release）才停止。旧实现中“启动过程中排队 release”（`ime/README.md:299`）在乱序下失效。

**macOS 上的放大因素**：

- 遥控器按键映射的 `shortcut` 通过 `ime/macos/Sources/DSHInjector.swift:43-53` 注入：
  - `down.post(tap: .cghidEventTap)`
  - `usleep(10_000)`（仅 **10 ms**）
  - `up.post(tap: .cghidEventTap)`
- `ime/macos/Sources/DSHHotKeyTap.swift:112-129` 没有过滤 injected event，会在全局事件 tap 捕获这对事件，分别 `sendTrigger("press")` / `sendTrigger("release")`，两消息只差约 10ms；再经 `DSHRuntime.sendTrigger` -> `DSHControlClient` -> Rust `server.rs` 二次 spawn -> `cli.rs` 三次 spawn，乱序概率很高。
- 物理键盘走 IMK fallback（无 Input Monitoring 时）：`ime/macos/Sources/DSHMacInputController.swift:104-128` 用 `Timer(timeInterval: 0.05)` 轮询修饰键释放，按下后约 50ms 就可能发 `release`；快速敲击/低负载抖动下同样可能撞上 spawn 乱序。
- `ime/macos/Sources/DSHRuntime.swift:280-285` 的 `sendTrigger` 优先 `writer` socket，失败回退 `client` socket。若期间 writer 断开，press 与 release 会落到**两个不同 socket**，在 Rust 中对应两个独立 `spawn_connection` reader task，更无顺序保证（且 `DSHControlClient` 的 `writeQueue` 只是单连接串行）。
- Linux 对应情况：`actions/linux.rs` 注入 hold 25ms，Linux fcitx5 addon 走同一 `server.rs` + `cli.rs` 路径，所以两边都出现“按一下错误进入录音”。

---

### 3.2 跨平台公共根因二：能力协商重问缺失 + macOS helper 内部重连不重置

旧 TS 实现 `b56a1bc:ime/remote/host/core/voice-session.ts`：

- 第 150-157 行在 `VoiceEpisodes` 的 `onStart` 回调中显式补问能力：

```ts
onStart: id => {
  // Without the capability reply every audio frame is dropped, and the page
  // is told a recording started that can never produce one. Asking again at
  // the press is the one moment the request is certainly relevant.
  if (this.frameSize === null) this.askCapabilities()
  this.hooks.onStart(id)
}
```

- 第 489-496 行实现 `askCapabilities()`，通过当前 transport 写 `getCapabilitiesFrame()`。

新 Rust 实现 `rust/crates/ime-remote/src/voice_session.rs`：

- `SessionSink`（第 113-129 行）只保留 `hooks`，`on_start` 仅调用 `(self.hooks.on_start)(id)`；
- `ConnectionCore` 中没有 `ask_capabilities`、`ask_capabilities` 函数也不存在；只在连接建立时写一次（第 548 行）；
- 一旦首次能力回复未收到（蓝牙刚唤醒、CoreBluetooth 订阅竞态、写入丢失、链路刚建立等），`frame_size` 会一直为 `None`；
- 之后每次按下：
  - `AudioStart` 仅 4 字节，仍按控制帧解析 -> `on_start` -> `ImeSession::start_remote_utterance` 进入 `Recording`（界面“错误地进入录音状态”）；
  - 所有音频帧在 `VoiceEpisodes::audio()` 第 87-89 行因 `frame_size == None` 直接 return，解码样本数恒为 0；
  - 松开后 `AudioStop` -> `samples == 0` -> `on_empty` -> `cancel` -> 立刻退回 `Idle`；
  - 不会重问能力、不会自愈，除非 watchdog/链路进程重启触发重连。

**macOS 特有的放大/长期化问题**：

- `ime/remote/host/platform/darwin/helper/main.swift` 中 Swift helper 在蓝牙断开（遥控器休眠）时**不会退出进程**：
  - 第 259-272 行 `didDisconnectPeripheral`：`subscribed.removeAll()`、`announced = false`、发送 `{"event":"ended","reason":"the remote disconnected"}`，并直接 `central.connect(peripheral)` 自行重连；
  - 第 348-358 行 `announceIfReady()` 重连并重新订阅成功后再次发送 `{"event":"ready", ...}`。
- Rust 侧：
  - `child_transport.rs` 在已经 ready 后不把 `ended` 当进程结束（与旧 TS 注释一致，否则睡眠会杀掉 helper）；
  - `platform/darwin/voice.rs:124-126` 的 `on_message` 只处理 `bound` 和 `frame`，**忽略 `ended` 和重连后的 `ready`**；
  - `voice_session.rs` 的 `run_session` 不会因此重置 `frame_size`/`version` 或重发 `get_capabilities_frame()`。
- 结果：macOS 上只要在第一次 ready 阶段能力回复未成功，或休眠重连后需要重新协商，`frame_size` 可能长期为 `None`（或停留在旧状态），之后按遥控器麦克风键会反复出现“按下就错误进入录音 -> 音频全丢 -> 松开取消”，直到宿主侧重连（子进程重启或 10 分钟 watchdog）。旧 TS 至少每次 `onStart` 会再发一次能力请求。

---

### 3.3 Linux 专属叠加根因：BlueZ 双 reader task 乱序 + 孤儿 episode

在 Linux 上，还有一层受重构影响的问题，可单独解释 Linux 遥控器麦克风键的“按一下开始、松开不跳过、再按一下停止”。

旧实现（`b56a1bc:ime/remote/host/platform/linux/bluez-driver.ts`）：

- 单个 Python GLib 主循环；
- `bus.add_signal_receiver(on_props, ...)` 只有一个 `on_props` 回调（第 84-112 行）；
- 先注册 `add_signal_receiver`，再调用 `audio.StartNotify()` / `ctl.StartNotify()`；
- 所有 `AUDIO` 与 `CONTROL` 通知由同一回调按 D-Bus 到达顺序串行 `emit`，stdout 行协议按顺序交给 host。

新 Rust 实现（`rust/crates/ime-remote/src/platform/linux/bluez.rs`）：

- 第 165-232 行：对 `uuids::AUDIO` 和 `uuids::CONTROL` 分别创建 `PropertiesChanged` 流，并各 `tokio::spawn` 一个独立 reader task（第 196 行）；
- 两个 reader task 都调用 `handlers_for_task.emit(...)`，向同一个 `frame_tx` 发送；`mpsc` 只保证 send 调用顺序，不保证两 task 调度顺序；
- 一次按键结束时，最后一个音频通知（AUDIO）与 `AudioStop`（CONTROL）可能倒序进入 `VoiceSession`；
- 此外 `bluez.rs:177` 先 `StartNotify`，`bluez.rs:189` 才 `receive_signal`，与旧 Python 顺序相反，启动瞬间存在漏通知窗口。

孤儿 episode 触发时序（一次短按，本应 `<0.3s` 被取消跳过）：

1. `AudioStart`（CONTROL）先到，打开 episode id=1，`on_start(1)` -> `ImeSession::start_remote_utterance(1)` -> `Recording`。
2. `AudioStop`（CONTROL）在音频帧（AUDIO）之前被处理：
   - `VoiceEpisodes::release` 关闭 episode id=1，`samples == 0`；
   - `close()` 走 `on_empty(1)`（`voice_episodes.rs:157-176`）；
   - `controller.rs:446-453` -> `remote_voice.cancel(1)`；`ImeSession::cancel_remote_utterance(1)` 回到 `Idle`。
3. 迟到的单个音频帧进入 `VoiceSession`：
   - `VoiceEpisodes::audio()`（`voice_episodes.rs:83-86`）发现 `episode.is_none()`，自动 `start_episode(None)`；
   - `start_episode` 触发 `sink.on_start(id=2)`；
   - `controller.rs:411-421` -> `remote_voice.start(2)` -> `ImeSession` 为 `Idle`，于是进入 `Recording`；
   - 此孤儿 episode 无对应 `AudioStop`，录音一直保持。
4. 再按一下：
   - `AudioStart(s2)` 到达，`VoiceEpisodes::press(Some(s2))` 看到当前孤儿 episode `session.is_none()`，只补上 `current.session = Some(s2)` 并 `return`（`voice_episodes.rs:115-120`），不重发 `on_start`；
   - 松开后 `AudioStop` 关闭该孤儿 episode，`controller.rs:435-441` 以原 id=2 调 `finish_remote_utterance(2, wav)`；
   - `remote_episode_id == Some(2)` 匹配 -> `Transcribing` -> 识别/回 `Idle`，录音停止。

即使短按已解出少量音频（但 `<0.3s`），`controller.rs:429-433` 会 `cancel(id)`，只要还有尾帧晚于 `AudioStop` 到达，同样会开启孤儿 episode。

> **注意**：macOS 遥控器语音通过 `g9n9n-helper` 的**单 stdout 行流**传输（`child_transport.rs` 单 `Supervise_child` 事件循环按行顺序处理），不会发生 AUDIO/CONTROL 跨 task 乱序。因此该条仅解释 **Linux 上遥控器麦克风键**的额外卡录音/短按不跳过；不能解释 macOS 上的同类现象。

---

### 3.4 Linux 专属叠加根因：uinput 注入改为每次新建/销毁设备

旧实现 `b56a1bc:ime/remote/actions/linux.ts`：

- 启动一次常驻 Python `UINPUT_SCRIPT` 子进程；
- 进程创建一次虚拟设备（`UI_DEV_CREATE`、sleep 150ms、输出 `ready`），之后所有 `inject` 复用同一个 fd/设备；
- 每次发送 `{id, codes, holdMs: 25}`，等 `done` 返回。

新 Rust 实现 `rust/crates/ime-remote/src/actions/linux.rs`：

- `LinuxKeyInjector::inject`（第 498-506 行）每次调用 `spawn_blocking(inject_codes)`；
- `inject_codes`（第 455-468 行）每次都：
  1. `open("/dev/uinput")`、`UI_SET_EVBIT`、`UI_SET_KEYBIT`、`UI_DEV_SETUP`、`UI_DEV_CREATE`；
  2. 固定 `std::thread::sleep(Duration::from_millis(150))` 等设备就绪；
  3. 发 key down、SYN、sleep 25ms、key up、SYN；
  4. 函数返回时 `Drop` 立刻 `UI_DEV_DESTROY` 并关闭设备。

潜在问题：

- 每次按键约 175ms 延迟，且 udev/KWin/fcitx5 对新设备的就绪时间没有硬保证，固定 150ms 可能偶发不足；
- 发完 release 后立刻销毁设备，存在按键事件尚未被合成器/输入法完全消费就设备消失的风险；
- 偶发丢失 down/up 或只留下半状态 -> “没按下”或录音卡住；
- `RemoteActionExecutor`（`executor.rs:61-90, 145-215`）是串行 worker 队列，会串行放大该延迟（队列本身语义与旧 TS 一致）。

> 该条也仅限 Linux。macOS 映射快捷键通过 `DSHInjector.injectKey` 每次启动短命 CLI 进程发 CGEvent（10ms down/up），但不存在 uinput 重建设备问题；其问题是另一条：10ms 极短脉冲 + helper spawn 乱序。

---

### 3.5 需要确认的配置项：是否映射到 `ime: toggle-dictation`

如果遥控器某键被映射为 `ime: toggle-dictation`：

- `rust/crates/ime-helper/src/cli.rs:703-717` `SessionImeActions::toggle_dictation` -> `self.session.toggle_local_dictation(TriggerSourceKind::Remote)`；
- `rust/crates/ime-helper/src/session.rs:1018-1058` `toggle_local_dictation`：
  - 仅在 `Idle` 启动、`Recording`（且 `recording.is_some()`）停止；
  - 没有 release 处理；`RemoteActionExecutor::handle_key` 在 `EdgeKind::Down` 时只执行一次，`EdgeKind::Up` 只停止长按连发；
- 因此该映射天然就是“按一下开始录音，再按一下停止”（且使用系统麦克风），与 hold-to-talk 不同；macOS 与 Linux 表现一致且稳定复现。

这属于既定行为而非重构回归，但若用户期望的是“按一下松开即结束/跳过”，需要确认 `remote.json` 中对应按键未绑定到 `toggle-dictation`。

---

## 4. 现象 B 的详细分析（说完一句立刻按第二句无反应）

### 4.1 直接机制：忙态直接丢弃，没有排队槽位（跨平台一致）

`rust/crates/ime-helper/src/session.rs`：

- `start_remote_utterance`（第 913-933 行）：

```rust
if state.stopped || state.state != SessionStateKind::Idle {
    false
} else {
    state.remote_episode_id = Some(id);
    state.state = SessionStateKind::Recording;
    true
}
```

- `finish_remote_utterance`（第 935-957 行）：

```rust
if state.stopped
    || state.remote_episode_id != Some(id)
    || state.state != SessionStateKind::Recording
{
    false
} else {
    state.remote_episode_id = None;
    state.state = SessionStateKind::Transcribing;
    true
}
```

`rust/crates/ime-remote/src/controller.rs`：

- `on_start`（第 411-421 行）：`remote_voice.start(id)` 返回 false 时只写状态：
  - `status.last_error = Some("remote voice key pressed while the IME was busy")`；
  - 不缓存该 episode，不重试，不排队。
- `on_capture`（第 424-443 行）：`< 0.3s` 时同步 `cancel`；`>= 0.3s` 时 `tokio::spawn` 异步执行 `remote_voice.finish(...)`。
- `on_empty`（第 446-453 行）：同步 `cancel`。

`session.rs`：

- `finish_remote_utterance` 对于被 `start` 拒绝过的 id 会因 `remote_episode_id != Some(id)` 静默 return，因此 `VoiceEpisodes` 其实已经完整录下的第二句 WAV 会被整体丢弃；
- `handle_press`（第 820-869 行）：只有 `Idle` 开始录音、`Recording && Toggle` 结束；在 `Transcribing`/`Preview` 期间直接 `return`；
- `toggle_local_dictation`（第 1018-1058 行）：同样只有 `Idle` / `Recording` 分支，`Transcribing` 期间 no-op；
- `pending_release` 只用于缓存“启动过程中到达的 release”（`handle_release` 第 881-885 行），不排队新的 press。

因为 `ImeSession`/`controller`/`voice_session` 都是跨平台共享 crate，macOS 与 Linux 会**同样没有排队**，与用户二次反馈完全一致。

### 4.2 Rust 重构额外放大的竞争窗口（跨平台）

1. **`on_capture` 中的 `tokio::spawn(finish)` 延迟状态迁移**
   - Rust `controller.rs:435-441`：

   ```rust
   if let Some(remote_voice) = remote_voice_capture.clone() {
       let state = state_for_capture.clone();
       tokio::spawn(async move {
           if let Err(error) = remote_voice.finish(capture.id, capture.wav).await {
               lock_recover(&state).status.last_error = Some(error);
           }
       });
   }
   ```

   - 旧 TS `controller.ts` 是直接同步调用 `void finish(...)`，在 `onCapture` 返回前 `finishRemoteUtterance` 已同步执行到 `await transcribeAudio(audio)` 之前，先把 `state` 置为 `'transcribing'`。
   - Rust 中 `VoiceSession` 在单 task 的 `select!` 循环中处理帧；若 `AudioStop(id1)` 之后紧跟着 `AudioStart(id2)`（已在 `frame_rx` 中排队），当前 task 可能不经调度就让下一个 `on_frame` 同步调用 `on_start(id2)` -> `start_remote_utterance(id2)`。
   - 此时 spawn 出去的 `finish(id1)` 尚未运行，`ImeSession.state` 仍是 `Recording(remote_episode_id = Some(id1))` -> `start_remote_utterance(id2)` 必然返回 false（丢弃第二句）。
   - 即使 `finish` task 及时运行，state 也会是 `Transcribing`（引擎转写期间），同样拒绝。
   - 该路径与平台无关，macOS/Windows/Linux 都会出现。

2. **G9N9N 固件的“press 排在 stop 后”行为没有宿主侧承接**
   - `rust/crates/ime-remote/src/voice_firmware.rs` 定义了：
     - `stop_delay_ms`：参考固件 1000ms，26.2 为 14ms，26.5 为 24ms；
     - `queues_press_behind_stop`：参考固件 `true`（“Whether a press waits until the previous press's stop frame has been sent”），26.2/26.5 为 `false`。
   - 这些字段在 `voice_firmware.rs` 第 16-57 行与解析代码第 208-239 行被保留，但全仓没有任何消费逻辑（旧 TS 同样只定义未使用）。
   - 当固件把第二次按下排在 stop 后立即发送时，宿主端看到的就是 `AudioStop(session1)` + `AudioStart(session2)` 紧接到达；叠加 Rust 的异步 finish 与 `ImeSession` 只接受 `Idle`，第二句会被确定性丢弃。

3. **被拒绝的 episode 不在任何地方挂起**
   - `VoiceEpisodes` 照常接收第二句 `AudioStart` 与音频帧并生成 capture；
   - `controller.on_start` 只记录 `lastError`；
   - 松开后 `controller.on_capture` 仍会 spawn `finish(id2, wav2)`；
   - `ImeSession::finish_remote_utterance(id2)` 因 `remote_episode_id != Some(id2)` 直接返回；
   - 结果：音频完整但无任何提示/上屏/报错给用户，看起来就是“没按下”。

### 4.3 与键盘快捷键的差异，以及是否重构引入

- **旧 Node 版本已有该限制**：
  - `b56a1bc:ime/README.md`（当前仓库仍保留在 `ime/README.md:281-285`）明确写着：
    - “Known IME remote limitation: If the remote microphone key is pressed while the IME is already transcribing or showing a preview, that press is currently skipped (the settings status records the busy press) instead of being queued.”
  - 旧 `ime/helper/session.ts` 的 `startRemoteUtterance` 同样只在 `state === 'idle'` 接受，`handleTrigger` 同样在 `transcribing` 期间丢弃新的 press。
- **为何用户感觉键盘快捷键没问题**：
  - 代码层面键盘快捷键并不天然免疫：`handle_press` 只在 `Idle` 启动，`Transcribing` 期间同样静默丢弃；`server.rs`/`cli.rs` 的 spawn 乱序也影响键盘，只是物理按住间隔较长不易触发。
  - 可能的实际差异：物理键盘操作有自然的抬手/再按间隔，或用户不会在第一句还在识别时立刻按；而遥控器拇指就按在键上，且 G9N9N 固件可能把下一次 press 排在 stop 后紧发，再加上 `controller.rs` 的 `tokio::spawn(finish)` 窗口，所以远程几乎必现。
- **macOS 复现后的判断**：
  - macOS 与 Linux 共享同一套 `ImeSession` / `controller.rs`，因此“没有排队”在 macOS 上同样复现，进一步印证这是跨平台公共层行为（遗留限制 + Rust 异步窗口），不是 Linux BlueZ 独有问题。
  - “按键按下去之后可能按一下错误进入录音状态”在 macOS 上更可能由上面 **§3.1 跨平台 trigger spawn 乱序** 与 **§3.2 缺失能力重问 / macOS helper 内部重连不重置** 触发，而不是 Linux BlueZ 双 task 乱序。

---

## 5. 具体表现与对应关系汇总

### 5.1 “按一下开始、再按一下停止 / 短按不跳过 / 按一下错误进入录音”

| 场景/平台 | 具体表现 | 对应根因 |
|---|---|---|
| Linux 遥控器麦克风键短按 | 快速点按本应 `<0.3s` 取消跳过；偶尔反而进入录音并保持，再按一下并松开才结束/识别 | §3.3 BlueZ AUDIO/CONTROL 双 task 乱序 + `VoiceEpisodes::audio()` 孤儿 episode；§3.2 缺失能力重问 |
| Linux/macOS 遥控器麦克风键按下 | 按下 HUD 进入录音，但音频全被丢，松开瞬间取消；无法自愈（直到重连/10min watchdog） | §3.2 缺失 `askCapabilities()`；macOS helper 内部重连 `ended`/`ready` 被 `darwin/voice.rs` 忽略，`frame_size` 可能长期为 None/旧值 |
| Linux/macOS 遥控器映射 HID 快捷键（shortcut） | 按一下进入录音但不停止；再按一下并松开才停止；偶发完全无反应 | §3.1 `server.rs`/`cli.rs` 逐消息/逐事件 spawn 乱序；Linux 叠加 §3.4 uinput 重建；macOS 叠加 10ms CGEvent 脉冲/IMK 50ms release timer |
| macOS/任意平台物理热键快速点按（IMK fallback 更明显） | 偶发按一下卡在录音，下一次 release 才停止 | §3.1 spawn 乱序 + macOS `DSHMacInputController` 50ms release watch |
| 任意平台映射到 `ime: toggle-dictation` 的遥控器键 | 稳定表现为按一下开始（系统麦克风）、再按一下停止 | 设计行为，需确认 `remote.json` 配置 |

### 5.2 “说完一句马上按第二句没反应”

触发条件（任一条即可，Linux 与 macOS 共用）：

1. 第一句已发 `AudioStop`，`controller.rs` 已 `tokio::spawn(finish(id1))`，但 spawned task 尚未执行，`ImeSession` 仍是 `Recording(Some(id1))`；
2. 第一句正在 `Transcribing`（引擎推理耗时期间，`state != Idle`）；
3. 第一句处于 `Preview`（`autoCommit=false` 等待确认，`start_remote_utterance` 同样拒绝，通常需先确认/取消）；
4. 第二句的 `AudioStart(id2)` 在这些窗口内到达 -> `start_remote_utterance(id2)` 返回 false -> `controller` 写 `lastError = "remote voice key pressed while the IME was busy"` -> 后续 capture 因 id 不匹配被静默丢弃。

可观察线索：

- 设置页/状态中的 `status.last_error` 会出现 `"remote voice key pressed while the IME was busy"`（只记录，不影响 UI 直接告知）；
- HUD 对第二句完全不显示录音状态；
- 无第二句文字上屏，也没有报错。

---

## 6. 重构前后差异清单（与问题直接相关）

| 项目 | 旧实现（`b56a1bc`） | 新 Rust（`ad8465a`） | 平台范围 | 影响 |
|---|---|---|---|---|
| 控制管道 trigger 顺序 | Node 单线程，`handleTrigger` 同步前缀保序 | `server.rs` 逐消息 spawn + `cli.rs` 逐 trigger spawn | 全平台 | press/release 乱序，release 丢失导致录音卡住；`pending_release` 失效 |
| 远程采集结束→转写 | `controller.ts` 直接调用 `finish`，同步前缀立即切 `transcribing` | `controller.rs:437` `tokio::spawn(finish)` | 全平台 | 增加 `Recording` 未迁移窗口，紧邻下一句 `AudioStart` 必撞忙态 |
| 远程忙态排队 | `startRemoteUtterance` 仅 idle；README 明确“skipped instead of queued” | 同样仅 idle，未新增队列，`on_start` 返回 false 只记 lastError | 全平台 | 第一句后立刻第二句高概率被丢弃（老限制 + 新窗口） |
| 能力协商补问 | `voice-session.ts:150-156` `onStart` 中 `frameSize === null` 时 `askCapabilities()` | `voice_session.rs` 无此逻辑，仅连接时请求一次 | 全平台；macOS 更易长期失效 | 能力回复丢失后按下会开录但音频全丢，无法自愈 |
| macOS helper 内部重连 | helper 自发重连并重发 `ready`（旧 TS 同样忽略 `ended/ready`），但 `onStart` 有补问能力兜底 | `darwin/voice.rs` 忽略 `ended`/`ready`；`voice_session.rs` 无补问、不重置协商状态 | macOS | 休眠重连后能力协商可能长期缺失/过期，按一下错误进入录音并取消 |
| Linux BlueZ 语音通道顺序 | Python 单 GLib 回调 `on_props`，AUDIO/CONTROL 串行 | `bluez.rs` 两个特征各 spawn 独立 tokio task | 仅 Linux | 控制帧/音频帧可能乱序，触发孤儿 episode 卡录音 |
| BlueZ 订阅顺序 | 先 `add_signal_receiver` 再 `StartNotify` | 先 `StartNotify` 再 `receive_signal` | 仅 Linux | 启动瞬间可能漏通知 |
| 固件 `queuesPressBehindStop` | TS 定义但未消费 | Rust 定义但未消费 | 全平台 | 固件把按下排在 stop 后时宿主无承接 |
| Linux uinput 注入 | 常驻 Python 子进程、单一虚拟设备 | 每次 `inject` 新建 `/dev/uinput` 设备，sleep 150ms + 25ms 后立刻销毁 | 仅 Linux | 延迟高、偶发丢键/状态不一致 |
| macOS 遥控器 shortcut 注入 | CGEvent keyDown → 10ms → keyUp（原生壳未变） | 同上，但经过 Rust helper 双层 spawn | macOS（叠加放大） | 10ms 极短 press/release 对极易被 spawn 乱序；`DSHHotKeyTap` 捕获注入事件 |
| 遥控器动作执行队列 | JS `chain = chain.then(...)` 串行 | `executor.rs` mpsc 单 worker 串行 | 全平台 | 语义基本一致（无回归），Linux 下串行放大 uinput 延迟 |

---

## 7. 建议修复方向（仅建议，尚未改动代码）

按优先级排列：

1. **恢复 helper trigger 串行处理（P0，跨平台首要）**
   - 将 `server.rs` 的 `trigger` 消息与 `cli.rs` 的 `TriggerEvent` 统一送入单一串行 channel/actor（或直接在 `ImeServer` 读循环内同步处理 `trigger`，再由单个 session worker 顺序消费），恢复旧 Node 的“press 先于 release 留下状态、release 可排队 `pending_release`”保证；
   - 同时处理安全网：`server.rs` 对非长耗时消息可顺序 await（`trigger` 本身快），避免逐行无限 spawn 造成同 socket 乱序；
   - 若保留 `DSHRuntime.sendTrigger` 的 writer/client 双 socket，最好确保同一控制序列落到同一 socket（或在 helper 侧按到达顺序合并）。

2. **补回能力重问，并处理 macOS helper 重连（P0/P1，跨平台 + macOS）**
   - 在 `voice_session.rs` 的 `SessionSink::on_start` 或 `ConnectionCore::on_frame` 处理 `AudioStart` 时，若 `frame_size.is_none()`，通过当前 transport 重发 `get_capabilities_frame()`（需要 `ConnectionCore`/sink 能访问当前 transport 写句柄）；
   - macOS：`darwin/voice.rs` 将 helper 重发 `ready`（内部重连完成）通知给 `VoiceSession`，让 `VoiceSession` 重置协商状态（`frame_size`/`version`/episodes 状态）并重新请求能力；至少 `ended` 时应清理 episode/keepalive 状态。

3. **为远程语音补“挂起/排队”状态（P1，跨平台）**
   - 在 `ImeSession`（或 `controller`/`VoiceSession` 之间）增加 pending remote episode 槽位：
     - `start_remote_utterance` 在 `Recording`/`Transcribing` 忙时不直接丢弃，而是记录 pending episode id（保留 `VoiceEpisodes` 已捕获的音频）；
     - 上一句转写完成回 `Idle` 后，自动启动 pending episode 或直接触发其 finish/转写；
     - 至少在 `on_capture` 同步把第一句状态切到 `Transcribing`（把 `finish` 的状态切换部分同步完成，仅转写异步），避免 `Recording` 窗口；
   - 对 `Preview` 状态定义明确策略（例如按麦克风键先确认/替换/排队），并同步考虑本地键盘 `handle_press` 在 `Transcribing` 的排队或提示。

4. **恢复 Linux uinput 持久设备模型（P1，Linux）**
   - 在 `actions/linux.rs` 中维护一个常驻 `UinputDevice`（lazy 创建、drop 时销毁），复用同一虚拟键盘；避免每次按键 150ms 等待与刚发 release 就销毁设备；
   - 保持 `hold_ms` 与 `executor.rs` 串行队列即可。

5. **修复 Linux BlueZ 帧顺序与订阅顺序（P1，Linux）**
   - 要么将 AUDIO 与 CONTROL 的 `PropertiesChanged` 统一到单一 reader/fan-in（单 task 或按到达序号合并），要么在 `VoiceSession`/`VoiceEpisodes` 中不允许迟到音频在 `AudioStop` 之后自动开启新 episode（记录“刚结束”状态并丢弃尾帧，或仅在明确 `AudioStart` 后开录）；
   - 调整 `open_atvv` 顺序：先 `receive_signal` / 添加 match，再 `StartNotify`。

6. **补齐单元/集成测试（P1）**
   - 测试 `AudioStop` 先于尾帧到达时不会创建孤儿 episode / 不触发 `on_start`；
   - 测试 `frame_size=None` 时按下会重发能力请求；
   - 测试 press/release 连续到达（乱序注入）仍能保持 hold 状态机正确；
   - 测试 `Transcribing` 期间第二句 remote start 被排队并在 Idle 后恢复；
   - Linux uinput 持久设备复用测试。

---

## 8. 关键代码位置索引

### 跨平台 helper / 会话 / 遥控器核心

- `rust/crates/ime-helper/src/session.rs`
  - `handle_trigger` / `handle_press` / `handle_release`：810-891
  - `start_remote_utterance` / `finish_remote_utterance` / `cancel_remote_utterance`：913-992
  - `toggle_local_dictation`：1018-1058
  - `finish_utterance` / `transcribe_audio` / `cancel_utterance`：1190-1390（约）
- `rust/crates/ime-helper/src/server.rs`
  - `spawn_connection` 逐消息 `tokio::spawn`：392-441（关键 437-440）
  - `handle_message` 中 `trigger` / `toggle-dictation`：572-607
- `rust/crates/ime-helper/src/cli.rs`
  - `SessionImeActions`：703-741（`toggle_dictation` 711-717）
  - `SessionRemoteVoice`：743-763
  - `command_serve` 中 `hub.subscribe` 逐 trigger `tokio::spawn`：864-869
- `rust/crates/ime-remote/src/controller.rs`
  - `on_start` / `on_capture` / `on_empty`：409-453
  - 忙态错误文案：416-419
  - `<0.3s` 取消：429-433
  - `tokio::spawn(finish)`：435-441
- `rust/crates/ime-remote/src/voice_session.rs`
  - `SessionSink` / `on_start`：113-129
  - `ConnectionCore::new` / `reset_for_connection`：170-199
  - 连接时写能力请求：548
- `rust/crates/ime-remote/src/voice_episodes.rs`
  - `audio()` 自动开 episode：83-101
  - `press()` / `release()`：115-141
  - `start_episode()` / `close()`：143-181
- `rust/crates/ime-remote/src/voice_firmware.rs`
  - `stop_delay_ms` / `queues_press_behind_stop` 字段与各固件 profile：16-58
  - 配置解析：208-239

### Linux 平台路径

- `rust/crates/ime-remote/src/platform/linux/bluez.rs`
  - 特征查找与 `AUDIO`/`CONTROL` 双 reader loop：150-232
  - `StartNotify`（177）与 `receive_signal`（189）顺序
  - `tokio::spawn` reader（196）
  - writer 任务（242 起）
- `rust/crates/ime-remote/src/actions/linux.rs`
  - `UinputSetup` / `open`：342-453
  - `inject_codes`：455-468
  - `LinuxKeyInjector::inject`：498-506
- `rust/crates/ime-remote/src/actions/executor.rs`
  - `QueueItem` / `handle_key` / `start_repeat` / `run_worker`：61-215

### macOS 平台路径

- `ime/macos/Sources/DSHInjector.swift:43-53`：遥控器 shortcut 注入 keyDown → `usleep(10_000)`（10ms）→ keyUp
- `ime/macos/Sources/DSHHotKeyTap.swift:112-129`：全局 tap 捕获 keyDown/keyUp/flagsChanged 并发送 trigger press/release（不过滤注入事件）
- `ime/macos/Sources/DSHMacInputController.swift:104-128`：IMK fallback 仅收 keyDown，用 50ms `Timer` 轮询修饰键发 release；`deactivateServer`（30-35）也会发 release
- `ime/macos/Sources/DSHRuntime.swift:280-285`：`sendTrigger` 优先 writer，失败回退 client（两条不同 socket）；`DSHControlClient.swift:91-95` 每个 client 内部 writeQueue 串行
- `ime/remote/host/platform/darwin/helper/main.swift`
  - `didDisconnectPeripheral` 内部重连：259-272（发 `ended`，`announced = false`，`central.connect`）
  - `announceIfReady` 重连后再次发 `ready`：348-358
- `rust/crates/ime-remote/src/platform/darwin/voice.rs:124-126`：`on_message` 仅处理 `bound`/`frame`，忽略 `ended`/`ready`
- `rust/crates/ime-remote/src/link/child_transport.rs:207-312`：子进程 `ready`/`ended`/`error` 处理（已 ready 后 `ended` 只转发不杀进程；重连后 `ready` 仅转发 on_message）
- `rust/crates/ime-remote/src/platform/darwin/keys.rs`：native 与 log 双路径同时 deliver（与旧 TS 相同；若 log 延迟可能产生额外边沿，次要）

### 历史对照（`git show b56a1bc:...`）

- `ime/helper/server.ts`：`accept` 顺序处理循环
- `ime/helper/session.ts:775-780`：`attach` 同步前缀 `handleTrigger`
- `ime/remote/host/core/voice-session.ts:150-156, 489-496`：`onStart` 中 `askCapabilities()`
- `ime/remote/host/core/voice-episodes.ts`：相同 `audio()` 自动开 episode 逻辑
- `ime/remote/controller.ts`：`onCapture` 直接 `void finish(...)`
- `ime/remote/host/platform/linux/bluez-driver.ts:84-112`：单 `on_props` 回调、先注册再 `StartNotify`
- `ime/remote/actions/linux.ts`：常驻 Python uinput 子进程
- `ime/README.md:281-285, 299`：忙碌跳过不排队、启动中排队 release 的既有说明
