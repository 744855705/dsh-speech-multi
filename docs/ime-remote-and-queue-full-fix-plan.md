# 修复计划：遥控器按键状态异常 / 连续输入丢键 + 转写队列满卡死

- **日期**：2026-12-26
- **代码基线**：`main` `ad8465a`
- **输入文档**：
  - [ime-remote-trigger-voice-investigation.md](./ime-remote-trigger-voice-investigation.md)（下称 **报告 R**）
  - [ime-transcribe-queue-full-investigation.md](./ime-transcribe-queue-full-investigation.md)（下称 **报告 Q**，缺陷编号 D1–D12）
- **状态**：仅规划，未改代码

---

## 0. 总体思路

两份报告的共同根因是：旧 Node 实现依赖“单线程同步前缀 + 连接断开即 abort”隐式提供的**顺序**与**取消**语义，Rust 异步化后没有显式补回。修复按以下三条原则进行：

1. **单一顺序域**：同一 IME 会话的所有触发（键盘 trigger、toggle-dictation、遥控器 IME 动作、远程语音 start/finish/cancel）进入**同一个串行 actor**；actor 内只执行“同步状态决策前缀”，长耗时部分（开录音、停录音、转写）作为 continuation 再 spawn，等价复刻 JS 同步前缀语义，且不阻塞后续 Cancel。
2. **取消可达**：IME 取消 / 插件 abort / 连接断开 → 后端请求级 token → provider 队列等待、worker 启动、HTTP send **和 body** 全部可中断；底层卡死的 worker/server 不再被复用。
3. **采集与转写解耦**（排队能力）：录音（capture）状态与转写流水线分开；忙于转写时允许开始下一句录音，完成的音频进入 **IME 侧本地 FIFO**，由单 worker 逐个发给后端（同一时刻后端只看到 1 个 IME 请求，不占满 `maxPending`）。

修复顺序遵循报告 Q §8.3：**先后端取消（否则任何排队都会继续卡死），再触发顺序，再遥控器链路，最后 utterance 排队**。

```mermaid
flowchart LR
    P1["PR1 后端取消与 provider 自愈"] --> P2["PR2 EngineClient 并发与 IME 取消"]
    P2 --> P5["PR5 采集/转写解耦排队"]
    P3["PR3 触发单一顺序域"] --> P5
    P4["PR4 遥控器语音链路修复"] --> P5
    P5 --> P6["PR6 联合测试/文档/手测矩阵"]
```

PR1 与 PR3、PR4 涉及的 crate 基本不重叠，可并行；PR2、PR3、PR5 都改 `ime-helper/src/session.rs`，需按序合入。

---

## 1. 需要用户拍板的决策点

| # | 问题 | 推荐默认 | 备选 |
|---|---|---|---|
| Q1 | `Preview`（`autoCommit=false` 等待确认）期间再按说话键 | **先自动确认（上屏）当前预览，再开始新录音** | 保持拒绝但 HUD 明确提示；或丢弃预览后开录 |
| Q2 | 排队中用户按 Cancel 的语义 | **取消当前录音 + 中止在途转写 + 清空本地队列** | 只取消当前录音，已排队的继续转写 |
| Q3 | IME 本地转写队列深度 | **2**（在途 1 + 等待 2，超出 HUD 报“转写排队已满”） | 1 / 3 / 可配置 |
| Q4 | 是否新增协议消息做请求级取消 | **新增附加型 `Abort { id, target }`，旧后端回 protocol-error 时客户端回退为断开连接** | 不改协议，仅靠断开连接取消（会连带中断同连接上的 status/prepare） |
| Q5 | 用户取消时是否杀掉底层 worker/server | **仅超时/响应体异常时重建；用户取消不杀（避免 GPU/ONNX 重新加载模型）**，ONNX worker 侧跳过已取消排队任务 | 取消也重建 |

> 以下计划按“推荐默认”编写；若选择备选，仅影响 PR2/PR5 局部实现。

---

## 2. PR1 — 后端取消链路与 provider 自愈（报告 Q：D1/D2/D3/D5/D6/D7/D9/D10/D11，P0）

**涉及**：`speech-engine`（`backend.rs`、`onnx_provider.rs`、`provider_factory.rs`）、`speech-gpu`、`speech-crisp`、`speech-protocol`、`rust/bins/dsh-speech-engine/src/worker.rs`、`src/engine/protocol.ts`（TS 镜像）。

### 2.1 连接级 / 请求级取消（D1、D3）

- `handle_connection`（`backend.rs:573-645`）：
  - 新建 `conn_cancel = shared.shutdown.child_token()`；`ConnectionState` 增加 `requests: Mutex<HashMap<u64, CancellationToken>>` 与 `tasks: JoinSet`/句柄表。
  - 读循环中：`Hello`、`Status`、`Subscribe`、`Cancel`、`Unload`、`Shutdown`、`Abort` **内联处理**（快速，且保证 Hello 先于其它请求）；`Transcribe`、`Prepare` **spawn** 到连接任务集，读循环继续读取后续请求。
  - `Transcribe` 的请求 token = `conn_cancel.child_token()`，登记到 `requests`，完成后移除。
  - 读到 EOF / 读错误 / 写失败 → `conn_cancel.cancel()`，然后对连接任务做有限等待（例如 2s）后 abort。
  - `Prepare` **不**挂到连接 token（模型准备为多客户端共享，单个客户端断开不应中止下载），保持现有 `provider.cancel()` 语义。
- `transcribe_attempt`（`backend.rs:1033-1063`）：签名加 `cancel: &CancellationToken`，传给 `provider.transcribe` 代替 `&shared.shutdown`；超时分支同样触发 `cancel.cancel()`，让 provider 有机会执行清理路径（而不是仅 drop future）。
- 响应写回仍走现有 `write` Mutex；客户端（Rust `pending` map、TS client）均按 id 匹配，乱序响应无问题——**需在 PR 中确认 TS `src/engine/client.ts` 按 id 匹配**。

### 2.2 请求级取消协议（D2，见 Q4）

- `speech-protocol/src/protocol.rs` 与 `src/engine/protocol.ts` 增加 `EngineRequest::Abort { id, target }`：取消本连接上 id=`target` 的请求；未找到时回 ok（幂等）。`ENGINE_PROTOCOL_VERSION` 保持 1（附加型，旧后端会回 `protocol-error`，客户端据此回退）。
- `Cancel` 语义**不变**（仍只取消准备），避免影响插件现有行为；在协议注释中写明。

### 2.3 provider 内部可中断点（D5）

三个 provider（ONNX/GPU/Crisp）统一：
- `queue.lock().await` 改为 `select! { lock, signal.cancelled() }`，取消时 `PendingGuard` 立即释放。
- HTTP：把 `send()` **与** `response.text()`/JSON 解析整体放进同一个 `select!{ signal.cancelled(), timeout(...) }`（`speech-gpu/src/server.rs:473-495, 529-537`、`speech-crisp/src/server.rs:320-328`、`onnx_provider.rs:500-540`）。
- 结果分类为 `Cancelled` / `TimedOut` / `BodyError` / `Ok`，供 2.4 决定是否重建。

### 2.4 卡死 worker/server 不再复用（D6、D7，见 Q5）

- ONNX：`TimedOut` / `BodyError` / JSON 解析失败 → `stop_worker()`；`ensure_worker` 增加“可疑”标记，标记存在时强制重建。
- `worker.rs`：每个识别任务携带 `cancelled: Arc<AtomicBool>`（HTTP handler 侧连接断开/receiver drop 时置位），识别线程取任务时先检查，跳过已取消任务（解决“取消后旧任务仍占住单识别线程”）。
- GPU / Crisp：`TimedOut` / `BodyError` / 连续 N 次（建议 2）失败 → 停止并重建常驻 server；`Cancelled` 仅中止 HTTP（不重建）。`ensure_server` 复用前若存在“可疑”标记则重建。

### 2.5 其它稳健性

- **D9** `terminate_child`（三处：`onnx_provider.rs:33-49`、`speech-gpu/src/server.rs:130-146`、`speech-crisp/src/server.rs:61-77`）：`terminate_tree` 返回后最多再等 2s，超时记日志并返回错误。顺带抽到 `speech-platform` 共用一份实现（可选）。
- **D11** VRAM reservation：`ensure_server` 中 reservation 改为 RAII guard，`server.start` 成功后 `guard.commit()`，future 被 drop 时自动释放 ledger 条目。
- **D10** `fields_requiring_restart`（`backend.rs:77-91`）把 `inference_timeout_ms` 纳入比较，或让 ONNX provider 每次读取 `shared.current_config()`（推荐后者，避免无谓重建）。`maybe_restart_provider` 在 `active_requests > 0` 时记下 pending-restart，请求归零后执行。
- **D8** 随 2.1–2.4 自然解决（僵尸请求被取消 → `active_requests` 归零 → 可 idle exit / Unload）。管理接口（强制 reset）列入 backlog，不在本轮。

### 2.6 测试（对应报告 Q §6）

- 后端集成测试（使用 mock provider，可注入“永不返回”/“响应头后卡 body”）：
  1. `Transcribe` 后立即断开 → provider `pending` 在 200ms 内回 0；
  2. 连续两次“发送后断开”，第三次正常成功，不出现 `queue is full`；
  3. 同连接 `Transcribe` 进行中发 `Status` / `Abort` / `Shutdown` 能及时响应；
  4. body 卡死 → 超时后 worker/server 被重建，下一次成功；
  5. `terminate_child` 对“杀不死”的假进程在有限时间返回；
  6. 修改 `inferenceTimeoutMs` 后 ONNX send 超时与外层一致。
- worker 单测：已取消任务被跳过。

---

## 3. PR2 — EngineClient 并发化与 IME 取消（报告 Q：D4/D12，P0）

**涉及**：`speech-engine/src/client.rs`、`ime-helper/src/session.rs`（`transcribe_audio`、`cancel_utterance`、`dispose`、`start_utterance` 的 `status()` 调用、`client_for`）。

### 3.1 EngineClient 改为 `&self` 可共享

- 现状：所有方法 `&mut self`，IME 用 `tokio::Mutex<EngineClient>` 包裹并在 `transcribe` 全程持锁 → 转写卡住时 `start_utterance` 的 `status()`、`dispose` 全部卡在 `client.lock()`（这也是“第二句没反应”的又一放大因素）。
- 改造：内部 `Arc<Inner>`，`next_id: AtomicU64`，`connection: RwLock<Option<Arc<Connection>>>`（连接重建在写锁内），`request_raw(&self, build, cancel: Option<&CancellationToken>, timeout: Option<Duration>)`。
- `request_raw` 用 RAII guard 保证 future 被 drop / 取消 / 超时时从 `pending` 移除条目（D12）。
- 新增 `transcribe_cancellable(audio, language, hotwords, &CancellationToken)`：取消时发送 `Abort { target }`；若回 `protocol-error`（旧后端）则 `drop_connection()` 回退。
- 调用方迁移：插件侧不经过 Rust client（TS），仅需迁移 IME 与 helper CLI 中的调用点；保留旧签名的薄包装以减少改动面。

### 3.2 IME 会话

- `transcribe_audio`：不再持有 client 锁；使用 `transcribe_cancellable` + `state.transcribe_cancel` token。
- `cancel_utterance`：cancel token 即可（请求级 Abort 由 client 完成），不再只是本地标记。
- `dispose`：先 cancel 在途请求，再 `close()`，整体包 3s 超时，超时记日志直接返回。
- `start_utterance` 的 `status()` 加短超时（建议 3s），失败时 HUD 报错并确保 `starting_utterance` 复位（目前所有提前 return 分支都依赖调用方复位，PR3 中统一用 guard 处理）。

### 3.3 测试

- client 单测：取消 / 超时后 `pending` 为空；旧后端回退路径断开连接。
- session 测试（mock backend）：转写卡住时 `cancel()` 在 100ms 内回 Idle，后端收到 Abort；`dispose()` 在 3s 内返回；转写进行中 `status()` 不被阻塞。

---

## 4. PR3 — 触发单一顺序域（报告 R：§3.1，P0，跨平台）

**涉及**：`ime-helper/src/server.rs`、`cli.rs`、`session.rs`、`trigger hub`；macOS `ime/macos/Sources/DSHRuntime.swift`。

### 4.1 helper 控制管道保序

- `server.rs:422-441`：读循环中对 `trigger`、`toggle-dictation` 消息**内联**调用（`on_trigger` 本身是同步闭包，只把事件投递进 hub/actor，不会阻塞）；其它可能耗时的消息（settings、status 查询等）保留 spawn。
- 结果：同一 socket 上 press/release 严格按到达顺序进入 actor。

### 4.2 会话 actor（核心）

- `cli.rs:864-869`：`hub.subscribe` 回调改为向 **单个 `mpsc::UnboundedSender<SessionCommand>`** 发送，由一个常驻 consumer task 顺序处理；`SessionImeActions`（toggle/cancel/confirm）与 `SessionRemoteVoice`（start/finish/cancel）也改为投递到同一 actor（remote `start` 需要同步返回值的，PR5 改为“总是接受/入队”，此处先用 oneshot 同步等待 actor 的同步决策结果，actor 决策是纯内存操作，不会阻塞）。
- `ImeSession` 拆分为“同步决策 + 异步 continuation”：
  - `press`（Idle）：同步置 `starting_utterance=true`、`pending_release=false`，spawn `start_utterance` continuation；continuation 结束后再次投递 `StartCompleted` 命令给 actor，由 actor 判定 `pending_release` 是否立即 finish（避免 continuation 与 actor 并发改状态）。
  - `release`：同步判定；若 `Recording` 则同步执行 `finish_utterance` 的前缀（取出 `recording`、停计时器、`state=Transcribing`、emit transcribing），spawn 剩余的 `stop + transcribe`。
  - `cancel`：同步取出 recording / token、置 Idle、emit idle，spawn `recording.cancel()`。
  - `confirm`、`toggle-dictation`：同理。
  - 录音上限计时器、VAD 自动停也改为“投递 `AutoStop` 命令”而不是直接调用 `finish_utterance`。
- 用 `StartingGuard`（Drop 时投递复位）保证 `start_utterance` 任一失败分支都能复位 `starting_utterance`。

### 4.3 macOS 原生壳

- `DSHRuntime.sendTrigger`（`DSHRuntime.swift:280-285`）：所有 trigger 走同一个串行 `DispatchQueue`，并固定使用同一条 socket（writer 失败时整段切换到 client 并保持，不在 press/release 之间来回切换）。
- `DSHInjector` 的 10ms 脉冲、IMK fallback 的 50ms release 轮询在保序后属于正常“短按跳过”，本轮不改；在测试矩阵中验证。

### 4.4 测试

- 多线程 runtime 下对 actor 连续投递 press/release 1000 轮（含 0 间隔），断言最终 `Idle` 且无残留录音；release 落在 starting 期间时 `pending_release` 生效。
- server 层：同一 socket 连续写入 press/release 行，断言 hub 收到顺序一致。
- 转写进行中投递 Cancel，断言立即生效（不被转写阻塞）。

---

## 5. PR4 — 遥控器语音链路修复（报告 R：§3.2/§3.3/§3.4，P0/P1）

**涉及**：`ime-remote`：`voice_session.rs`、`voice_episodes.rs`、`platform/mod.rs`、`platform/darwin/voice.rs`、`platform/linux/bluez.rs`、`actions/linux.rs`、`controller.rs`。

### 5.1 补回能力重问（全平台，P0）

- `ConnectionCore::on_frame` 处理 `AudioStart`（或 `VoiceEpisodes` 开新 episode）时，若 `frame_size.is_none()`，置 `needs_capabilities`；`run_session` 在处理完该帧后通过当前 `transport.write(&get_capabilities_frame())` 重发。节流：同一连接内每次按键最多一次、两次间隔 ≥ 500ms。
- 状态页：`frame_size` 未协商时 `status.last_error` 写明“遥控器语音能力未协商，已重新请求”。

### 5.2 macOS helper 内部重连（P0/P1）

- `VoiceHandlers`（`platform/mod.rs:254`）新增可选 `on_link_event: Fn(LinkEvent)`，`LinkEvent::{Ended, Ready}`。
- `darwin/voice.rs:124-126`：`ended` → `LinkEvent::Ended`；首次之后的 `ready` → `LinkEvent::Ready`。
- `ConnectionCore`：`Ended` → `episodes.link_ended()`（交付已录内容或 on_empty）+ `reset_for_connection()` + `on_link(false)`；`Ready` → 重发能力请求 + `on_link(true)`。
- Linux/Windows 驱动不发该事件时行为不变。

### 5.3 孤儿 episode 防护（全平台，P1）

- `VoiceEpisodes::audio()`：记录最近一次 `EpisodeEnd::Remote` 的时间；在 grace 窗口内（`max(300ms, profile.stop_delay_ms + 100ms)`）到达的音频视为尾帧丢弃，不自动开新 episode。窗口外仍保留“无 AudioStart 时由音频开 episode”的旧兼容行为。
- 单测：`AudioStop` 先于尾帧 → 不触发 `on_start`；窗口外音频仍能开 episode。

### 5.4 Linux BlueZ 保序（P1）

- `bluez.rs:165-232`：AUDIO/CONTROL 两条 `PropertiesChanged` 合并为**单一 `MessageStream`**（match rule：`interface=org.freedesktop.DBus.Properties, member=PropertiesChanged, path_namespace=<device path>`），单 task 按总线到达顺序按 object path 分发，替代两个独立 reader task。
- 调整顺序：先建立 match/stream，再 `StartNotify`。

### 5.5 Linux uinput 常驻设备（P1）

- `actions/linux.rs`：新增常驻注入线程（`std::thread` + channel），lazy 创建一次虚拟设备（仅首次 sleep 150ms），之后复用；写失败时重建一次再重试；进程退出/`Drop` 时 `UI_DEV_DESTROY`。
- 保留 `hold_ms=25` 与 `executor.rs` 串行队列。

### 5.6 配置核查（非代码）

- 手测前检查本机 `remote.json` 中麦克风/语音相关键是否绑定了 `ime: toggle-dictation`（报告 R §3.5，属设计行为）。在设置页该映射旁加说明文案“按一次开始、再按一次结束”（可选）。

---

## 6. PR5 — 采集/转写解耦与排队（报告 R：§4，P1）

**依赖**：PR1（取消可达）、PR2（client 不持锁）、PR3（actor）。

### 6.1 状态模型

- 将 `SessionStateKind` 拆为两维：
  - `capture`：`Idle | Starting | Recording(local|remote(id))`
  - `pipeline`：`in_flight: Option<JobId>` + `queue: VecDeque<TranscribeJob>`（深度见 Q3）+ `preview: Option<String>`
- 对外 HUD/壳协议保持现有事件名：
  - 正在录音 → `recording`（即使后台有转写在跑）；
  - 未录音且 pipeline 非空 → `transcribing`；
  - 两者都空 → `idle`（或 `preview`）。
- `TranscribeJob { seq, audio, source, settings_snapshot, hotwords }`；单 transcription worker（actor 的 continuation）按 FIFO 逐个调用 `transcribe_cancellable`，结果按 `seq` 顺序 emit `Commit`。

### 6.2 行为变化

- `handle_press` / `start_remote_utterance` / `toggle_local_dictation`：只看 `capture == Idle`，不再看 pipeline；pipeline 满时拒绝并 HUD 报“转写排队已满”（区别于后端的 `queue is full`）。
- `Preview` 期间按键：按 Q1 推荐先 emit 当前预览的 `Commit` 再开录。
- `finish`（本地 release / 远程 capture）：同步把音频入队并切 `capture=Idle`；**`controller.rs:435-441` 的 `tokio::spawn(finish)` 改为同步调用 `RemoteVoiceSink::enqueue(id, wav) -> bool`**，消除 `Recording(旧 id)` 窗口。
- `controller.on_start` 拒绝时（会话 stopped / 队列满）：除 `last_error` 外，通过 `session.report_error` 给 HUD 明确提示，并在 `finish` 时不再静默丢弃。
- Cancel：按 Q2 推荐，取消当前录音 + Abort 在途 + 清空队列。
- 固件 `queues_press_behind_stop` 在本模型下不再需要宿主侧承接，在 `voice_firmware.rs` 注释说明。

### 6.3 原生壳兼容性核查（必须在实现前完成）

- 逐一确认 fcitx5 addon（`ime/linux/src`）、IBus（`ime/linux/ibus`）、macOS IMK（`ime/macos/Sources`）、Windows TSF（`ime/windows`）在 **`recording` 状态下收到 `commit` 事件**时能正确上屏且不打断 HUD 录音态；若某壳以“当前状态”门控上屏，需同步修改。
- 确认焦点切换时排队结果上屏到当前焦点（与现状一致）。

### 6.4 测试

- 第一句转写中（mock 后端延迟 2s）按第二句：第二句正常录音；第一句先上屏、第二句后上屏；
- 连续 3 句超过队列深度：第 4 句 HUD 报排队已满，不发后端请求；
- 后端始终只收到 ≤1 个来自 IME 的并发 `Transcribe`；
- Preview 期间按键：预览先上屏再开录；
- 排队中 Cancel：在途 Abort、队列清空、回 Idle。
- 更新 `ime/README.md:281-285`，删除 “Known IME remote limitation”，补充排队语义说明。

---

## 7. PR6 — 联合验证与手测矩阵

| 场景 | Linux (CachyOS + fcitx5 + G9N9N) | macOS (IMK + g9n9n-helper) | Windows |
|---|---|---|---|
| 遥控器麦克风键短按 <0.3s 被跳过，不卡录音 | ✔ | ✔ | ✔(若有遥控器) |
| 遥控器映射快捷键连按 50 次，无“按一下开始再按一下停” | ✔ | ✔ | — |
| 物理热键快速点按（含 IMK fallback） | ✔ | ✔ | ✔ |
| 说完一句立即第二句，两句按序上屏 | ✔ | ✔ | ✔ |
| 遥控器休眠唤醒后首次按键能正常录音（能力重协商） | ✔ | ✔（重点） | — |
| 转写中取消 → 立即可再次转写，无 `queue is full` | ✔ | ✔ | ✔ |
| 插件侧 abort 转写 3 次后，第 4 次成功 | ✔ | ✔ | ✔ |
| 重启 IME helper 后立即转写成功（后端无僵尸请求） | ✔ | ✔ | ✔ |

观测点：`~/.dsh/speech-to-text/multi/logs/engine-*.log`（新增 abort/cancel/rebuild 日志行）、设置页 `status.last_error`、`ps` 中 worker/llama-server/crispasr 不出现残留。

门禁：`cargo test --workspace`、`cargo clippy --workspace -- -D warnings`、TS `vitest`（protocol 镜像）、三端 CI 工作流。

---

## 8. 风险与回滚

| 风险 | 缓解 |
|---|---|
| 后端并发处理请求后出现新的竞态（如 `Unload` 与在途 `Transcribe`） | `Unload` 仍在 `active_requests > 0` 时返回 busy；`Transcribe` spawn 前先 `ActiveGuard`；补对应测试 |
| 新 `Abort` 协议与已运行的旧后端混用 | 客户端收到 `protocol-error` 回退为断开连接；后端由 lock 文件按 `(dataRoot, providerId)` 复用，升级后首次重启即为新版 |
| actor 化改动面大，可能引入卡死（actor 内误 await 长操作） | 约定 actor 内禁止 await 除 oneshot 回复外的任何 future；加 debug 断言/超时日志（单条命令处理 >50ms 打 warn） |
| 采集/转写解耦影响原生壳显示 | 实现前完成 6.3 核查；协议事件名不变；PR5 可通过设置项 `queueUtterances`（默认开）快速关闭回退到旧“忙即拒绝”行为 |
| GPU/Crisp 自愈重建导致长时间重新加载模型 | 仅超时/body 异常/连续失败触发；用户取消不重建（Q5） |

每个 PR 独立可回滚；PR5 带开关。

---

## 9. 工作量粗估

| PR | 主要内容 | 估计 |
|---|---|---|
| PR1 | 后端取消、provider 可中断与自愈、D9/D10/D11 | 2–3 天 |
| PR2 | EngineClient `&self` 化 + IME 取消/dispose | 1–1.5 天 |
| PR3 | 触发 actor + server 保序 + macOS sendTrigger | 1.5–2 天 |
| PR4 | 能力重问、macOS 重连、孤儿防护、BlueZ 单流、uinput 常驻 | 2 天 |
| PR5 | 采集/转写解耦排队 + 壳核查 | 2–3 天 |
| PR6 | 联合测试、手测矩阵、文档 | 1 天 |

---

## 10. 缺陷 → PR 映射速查

| 来源 | 缺陷 | PR |
|---|---|---|
| Q | D1 连接断开不取消 / D3 同连接串行 | PR1 §2.1 |
| Q | D2 无转写取消协议 | PR1 §2.2 + PR2 §3.1 |
| Q | D4 IME 取消不达后端 / dispose 卡锁 | PR2 |
| Q | D5 响应体读取无保护 | PR1 §2.3 |
| Q | D6/D7 卡死 worker/server 复用 | PR1 §2.4 |
| Q | D8 后端常驻不清队列 | PR1（随 D1–D7 解决） |
| Q | D9 terminate 无界等待 / D10 热更新 / D11 VRAM 泄漏 | PR1 §2.5 |
| Q | D12 client 无超时/取消 | PR2 §3.1 |
| R | §3.1 trigger 逐消息/逐事件 spawn 乱序 | PR3 |
| R | §3.2 能力重问缺失 + macOS 重连不重置 | PR4 §5.1/§5.2 |
| R | §3.3 BlueZ 双 task 乱序 + 孤儿 episode | PR4 §5.3/§5.4 |
| R | §3.4 uinput 每次重建设备 | PR4 §5.5 |
| R | §3.5 toggle-dictation 配置 | PR4 §5.6（配置核查） |
| R | §4 忙态丢弃无排队 + `spawn(finish)` 窗口 | PR5 |
