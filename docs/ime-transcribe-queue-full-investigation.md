# 转写队列满 / 卡死排查报告

- 日期：2026-12-26
- 范围：只读排查，未修改任何代码、配置或进程
- 当前基线：`ad8465a`（Rust 统一实现）
- 旧实现对比基线：`b56a1bc`（Node/TS 实现）
- 现象：录音正常，但转写失败；错误为 `speech-multi queue for <providerId> is full`；重启 IME helper / 重载插件后仍可能复现；Linux 与 macOS 均出现。

## 结论摘要

直接原因不是录音失败，而是 provider 的 `pending` 计数和串行 `queue` 锁被**未取消的转写请求**占满。默认 `maxPending = 2`：只要前面有 1 个正在卡住的转写 + 1 个等待中的转写，后续任何新转写都会立刻返回 `speech-multi queue for <providerId> is full`。

根因是 Rust 重构后丢失了旧 Node 实现中的整条取消链路：

1. 旧后端在客户端 socket 断开时通过 `connection.abort` 中止 `provider.transcribe`；Rust 后端只传 `shared.shutdown`，没有 per-connection / per-request 取消。
2. 旧 IME 在取消时 abort `AbortController`，TS 客户端销毁 socket，旧后端随即取消转写；Rust IME 只取消本地 `CancellationToken`，不通知后端，也不关闭连接。
3. 协议层没有“取消正在转写”的请求；`Cancel` 只取消模型准备。
4. HTTP 响应体读取（`response.text().await`）不在取消/超时保护内；超时或断开后底层 worker / llama-server / crispasr 可能继续卡住并被后续请求复用。
5. backend 是共享常驻进程，`active_requests > 0` 时不会 idle exit；`Unload` 返回 busy，`Cancel` 无效，同连接 `Shutdown` 被串行阻塞，所以重启 IME 不会清掉队列。

---

## 一、队列满的直接机制

三个 provider 的队列实现一致：

- `rust/crates/speech-engine/src/onnx_provider.rs:461-469`，`PendingGuard` 在 `611-617`
- `rust/crates/speech-gpu/src/provider.rs:693-701`，`PendingGuard` 在 `895-901`
- `rust/crates/speech-crisp/src/provider.rs:680-688`，`PendingGuard` 在 `771-777`

流程：

1. 检查 `pending.load() >= max_pending`，满足就立即返回 `speech-multi queue for <id> is full`，**不等待**；
2. `pending.fetch_add(1)`，创建 `PendingGuard`（Drop 时减 1）；
3. `let _queue = self.inner.queue.lock().await;`，持有串行锁直到整个转写结束；
4. 转写返回或 future 被 drop 时，`PendingGuard` 和 `_queue` 才释放。

默认配置（`rust/crates/speech-protocol/src/shared_config.rs:241-244`）：

- `prepare_timeout_ms = 3_600_000`（1 小时）
- `inference_timeout_ms = 600_000`（10 分钟）
- `idle_timeout_ms = 7_200_000`（2 小时）
- `max_pending = 2`

因此看到 `queue is full` 时，说明该 provider 的 `pending` 已经是 2：**至少一个请求正持有 `queue`，另一个在等锁**；第三个请求才会立刻报错。`PendingGuard` 本身的 Drop 逻辑没有发现计数泄漏；问题在于请求长期不结束，或结束后底层进程仍卡死导致下一次请求继续长期占用。

---

## 二、具体缺陷清单

### D1（P0）后端丢失“连接断开 → 取消转写”的链路

**位置：**

- `rust/crates/speech-engine/src/backend.rs:609-640`：`handle_connection` 逐条 `await handle_request(...)`；
- `rust/crates/speech-engine/src/backend.rs:1033-1063`：`transcribe_attempt` 只把 `&shared.shutdown` 传给 `provider.transcribe`。

**机制：**

- 客户端断开 socket 时，后端正在 `await handle_request`，不会读取 EOF；
- 即使读到 EOF，也没有 per-connection / per-request token 去取消正在执行的 `provider.transcribe`；
- 客户端取消/关闭连接后，后端转写继续运行，继续持有 `pending` 和 `queue`；
- 如果该请求还在等 `queue.lock().await`，它也会继续留在队列里，等前一个转写结束后**继续执行**，而不是被取消。

**旧实现对比（`b56a1bc`）：**

- `src/engine/backend.ts:417`：`const signal = AbortSignal.any([connection.abort.signal, serverAbort.signal])`，传给 `provider.transcribe`；
- `src/engine/backend.ts:472-479`：socket `close`/`error` 时执行 `connection.abort.abort(...)`；
- `src/engine/backend.ts:461-469`：每条消息并发 `void handleRequest(...)`，不会阻塞同连接后续请求。

**影响：** 任何客户端断开（插件 `AbortSignal`、IME 取消、helper/插件重启、连接异常）都会留下僵尸转写，占住队列直到转写自然结束或外层 10 分钟超时。

**建议：** 为每个连接建立 `CancellationToken`，在 socket 关闭/出错时 cancel，并与 `shared.shutdown` 合并后传给 `provider.transcribe`；`handle_connection` 需要并发处理请求，或在转写期间同时监听 socket EOF。

---

### D2（P0）协议层没有取消转写的请求；`Cancel` 只取消模型准备

**位置：**

- `rust/crates/speech-protocol/src/protocol.rs:134-169`：`EngineRequest` 只有 `Cancel`，没有按 request id 取消转写的消息；
- `rust/crates/speech-engine/src/backend.rs:828-865`：`EngineRequest::Cancel` 调用 `provider.cancel()`；
- `rust/crates/speech-engine/src/onnx_provider.rs:265-284`：`cancel()` 只取消准备任务；
- `rust/crates/speech-gpu/src/provider.rs:431-448`：同上；
- `rust/crates/speech-crisp/src/provider.rs:494-510`：同上。

**机制：** 即使客户端发送 `Cancel`，也只会取消模型下载/加载/准备，不会释放正在转写的 `queue` 和 `pending`。当前协议没有任何办法取消一个已经在执行的转写。

**旧实现对比：** 旧实现也没有显式的“取消转写”请求，但通过连接断开触发 `connection.abort` 实现了转写取消；Rust 重构去掉连接断开取消后，等于完全没有取消转写的能力。

**建议：** 增加按 request id 取消转写的协议消息，或让 `Cancel` 同时取消当前活动转写；至少保证连接断开能取消该连接上的所有转写。

---

### D3（P1）`handle_connection` 串行 await 阻塞同连接后续请求

**位置：** `rust/crates/speech-engine/src/backend.rs:609-640`，关键在 `636` 行 `let close = handle_request(...).await;`。

**机制：** 同一连接上，只要一个 `Transcribe` 在等待，后端就不会读取后续的 `Cancel`、`Status`、`Unload`、`Shutdown` 或第二个 `Transcribe`。旧实现是每条消息 `void handleRequest(...)` 并发处理。

**影响：**

- 同一连接上的 `Cancel` / `Status` / `Unload` / `Shutdown` 会被转写阻塞；
- `EngineClient::shutdown()` 在等待 `Shutdown` 响应时可能一直挂住（`rust/crates/speech-engine/src/client.rs:554-572`）；
- 客户端无法通过同一连接观察/干预正在进行的转写。

**建议：** 每条请求 `tokio::spawn` 并发处理，或至少把转写放到独立 task，连接循环继续读取并分发控制请求。

---

### D4（P0）IME 取消/退出不中止后端请求，且 `dispose` 会卡在 client 锁上

**位置：**

- `rust/crates/ime-helper/src/session.rs:1235-1259`：`transcribe_audio` 创建本地 `CancellationToken`，持有 `client.lock().await` 跨整个 `guard.transcribe(...).await`；
- `rust/crates/ime-helper/src/session.rs:1330-1358`：`cancel_utterance` 只调用本地 `cancel.cancel()`，没有通知后端，也没有关闭连接；
- `rust/crates/ime-helper/src/session.rs:1257-1259`：只在 `await` 返回后检查 `cancel.is_cancelled()`；
- `rust/crates/ime-helper/src/session.rs:1655-1693`：`dispose` 先 `cancel_utterance()`，再 `client.lock().await; guard.close()`。

**机制：**

- 用户取消时，后端请求继续执行并占住队列；
- 如果转写卡住，`transcribe_audio` 一直持有 `client` 的 `tokio::sync::Mutex`，后续 `start_utterance` 的 `status()`、`cancel_prepare()`、`dispose()` 都会卡在 `client.lock().await`；
- 正常退出 IME 可能卡住；如果被强杀，socket 关闭但后端仍不取消（见 D1）。

**旧实现对比（`b56a1bc`）：**

- `ime/helper/session.ts:551-558`：把 `AbortController.signal` 传给 `client.transcribe`；
- `ime/helper/session.ts:601-604`：`cancelUtterance` 中 `abort()`；
- `src/engine/client.ts:361-363`：abort 时 `drop(connection)` 销毁 socket；
- 旧后端通过 `connection.abort` 取消 provider 转写。

**建议：** Rust `EngineClient` 增加取消/超时能力；IME 取消时关闭连接或发送按 request id 的取消；`dispose` 不应无限等待 `client.lock()`，应先中止在途请求。

---

### D5（P1）HTTP 响应体读取不在取消/超时保护内

**位置：**

- `rust/crates/speech-gpu/src/server.rs:473-495`：`post_json` 只把 `send()` 放在 `select!`，`response.text().await` 在外部（486 行）；
- `rust/crates/speech-gpu/src/server.rs:529-537`：OpenAI 转写路径同样只保护 `send()`，`response.text().await` 在 537 行；
- `rust/crates/speech-crisp/src/server.rs:320-328`：`send()` 在 `select!`，`response.text().await` 在 328 行；
- `rust/crates/speech-engine/src/onnx_provider.rs:500-530`：`timeout`/`select!` 只包住 `request`（`send()`），`response.text().await` 在 527-530 行；
- 以上都使用 `reqwest::Client::new()`，没有总超时。

**机制：** 如果 worker / llama-server / crispasr 返回响应头后卡在响应体，provider 会一直等到外层 backend 的 `inference_timeout_ms`（默认 10 分钟）触发；如果外层超时被调大或未生效，等待更久。旧 Node 的 `fetch(..., { signal: call })` 会连响应体一起 abort（`b56a1bc:src/provider.ts:468-475`、`b56a1bc:src/gpu/server.ts:275,293`）。

**建议：** 把 `response.text().await` 也放进 `tokio::select!` / `tokio::time::timeout`；超时或取消时中止请求并清理底层 worker/server。

---

### D6（P0/P1）ONNX worker 卡死后会被继续复用

**位置：**

- `rust/crates/speech-engine/src/onnx_provider.rs:527-540`：`response.text().await` 出错或 JSON 解析失败时直接 `?` 返回，没有 `stop_worker()`；
- 外层 10 分钟超时是直接 drop `provider.transcribe` future，也不会执行清理；
- `rust/crates/speech-engine/src/onnx_provider.rs:336-346`：`ensure_worker` 只检查 `child.try_wait() == Ok(None)` 且 `hotwords_key` 相同，就复用已有 worker；
- `rust/bins/dsh-speech-engine/src/worker.rs:209-243`：worker 只有一个识别线程，所有 HTTP 请求通过 channel 排队；
- `rust/bins/dsh-speech-engine/src/worker.rs:421-424`：HTTP handler 用 `spawn_blocking` 等待识别结果。

**机制：** 一旦识别线程卡在某个 native 推理上，provider 超时后 worker 进程仍活着；下一次请求 `ensure_worker` 看到进程存活且 hotwords 相同，继续复用同一个 worker，把新任务塞进 channel，导致每次转写都卡到超时。旧 CPU provider 在非 `TranscriptRejectedError` 错误时会 `await this.stop()` 杀掉 worker（`b56a1bc:src/provider.ts:491-496`）。

**建议：** ONNX 在响应体读取失败、JSON 解析失败、超时、取消时都调用 `stop_worker()`；`ensure_worker` 复用前做健康检查，或记录 worker 是否处于可疑状态。

---

### D7（P1）GPU / Crisp 常驻 server 卡死后会被继续复用

**位置：**

- `rust/crates/speech-gpu/src/provider.rs:481-493`：`ensure_server` 只判断 `server.running()`（进程活着、port 存在）；
- `rust/crates/speech-crisp/src/provider.rs:535-544`：同上。

**机制：** 如果 llama-server / crispasr 进程还活着但推理卡死，`ensure_server` 会直接复用，不会重启；后续请求继续发给同一个卡死服务，直到外层超时。旧实现中 GPU/Crisp 在 abort 时也不一定停 server，但旧客户端会立即 abort HTTP 请求；Rust 缺少 per-request 取消，且等待 10 分钟才 drop future，问题更严重。

**建议：** 超时/取消/连续失败时停止并重建常驻 server；复用前增加健康检查或失败计数。

---

### D8（P0）backend 持久化，重启 IME 不会清掉队列

**位置：**

- `rust/crates/speech-protocol/src/shared_config.rs:241-244`：`idle_timeout_ms = 7_200_000`（2 小时）；
- `rust/crates/speech-engine/src/backend.rs:249-257`：`idle_exit_due` 在 `active_requests > 0` 时直接返回 `false`；
- `rust/crates/speech-engine/src/backend.rs:287-304`、`1003-1004`：`ActiveGuard` 在整个转写期间保持 `active_requests > 0`；
- `rust/crates/speech-engine/src/backend.rs:880-887`：`Unload` 在 `active_requests > 0` 时返回 `busy`；
- `rust/crates/speech-engine/src/backend.rs:943-966`：`Shutdown` 如果发在同一个被转写阻塞的连接上，读不到。

**机制：** backend 是按 `(dataRoot, providerId)` 共享的独立进程，IME 和插件共用。关闭 IME/插件连接不会停止 backend；僵尸转写让 `active_requests > 0`，backend 永远不会 idle exit。`Unload` 返回 busy，`Cancel` 只取消准备，同连接 `Shutdown` 被串行阻塞，所以**重启 IME helper 或重载插件不会清掉队列**；通常只能杀掉 `dsh-speech-engine` 后端进程。等 10 分钟外层超时最多释放 Rust future，如果底层 worker/server 已经卡死，下一次请求还会重新卡住。

**建议：** 修复 D1/D2 后，连接断开/取消能及时释放 `active_requests` 和队列；另外可考虑提供强制取消/重置 provider 的管理接口，避免只能杀进程。

---

### D9（P1）`terminate_child` 存在无界等待

**位置：**

- `rust/crates/speech-engine/src/onnx_provider.rs:33-49`
- `rust/crates/speech-gpu/src/server.rs:130-146`
- `rust/crates/speech-crisp/src/server.rs:61-77`

**机制：**

```rust
let wait = child.wait();
let terminate = platform.terminate_tree(pid, grace_ms);
let mut terminate_done = false;
loop {
    tokio::select! {
        _ = &mut wait => break,
        _ = &mut terminate, if !terminate_done => { terminate_done = true; }
    }
}
```

如果 `terminate_tree` 返回（例如 SIGKILL 后进程仍处于 D 状态/驱动卡死，返回 `false`），`terminate_done = true`，循环只等 `child.wait()`，没有最终超时。在 `Unload`/`dispose` 这类没有外层超时的路径里会永久挂住；在转写路径里会被外层 10 分钟超时 drop 掉，但底层进程仍可能残留。

**建议：** `terminate_tree` 返回后加最终等待上限（例如 1-2 秒），超时后返回错误并记录日志，不要无限等 `child.wait()`。

---

### D10（P2）配置热更新忽略 `inference_timeout_ms`，且卡住时无法重建 provider

**位置：**

- `rust/crates/speech-engine/src/backend.rs:77-91`：`fields_requiring_restart` 把 `inference_timeout_ms` 清零后比较，所以修改 `inferenceTimeoutMs` 不会触发 provider 重建；
- `rust/crates/speech-engine/src/onnx_provider.rs:507-510`：ONNX provider 自己的 HTTP send 超时使用 `self.inner.config.inference_timeout_ms`，会一直用旧值直到 backend 重启；
- `rust/crates/speech-engine/src/backend.rs:192-198`：`maybe_restart_provider` 在 `active_requests > 0` 时直接返回。

**影响：** 用户尝试调整 `inferenceTimeoutMs` 或 `maxPending` 时，如果队列正卡住，配置不会生效；ONNX provider 的 send 超时也可能与 backend 外层超时不一致。

**建议：** 把 `inference_timeout_ms` 纳入 provider 重建判断，或让 provider 每次读取最新配置；提供不依赖 `active_requests == 0` 的强制重置路径。

---

### D11（P2）取消/超时 drop future 时可能泄漏 VRAM reservation

**位置：**

- `rust/crates/speech-gpu/src/provider.rs:521-529`：`ensure_server` 先 `reserve_vram` 并写入 `reservation_id`，再在 543 行 `server.start(signal).await`；
- `rust/crates/speech-crisp/src/provider.rs:568-576`：同样先写 `reservation_id`，再在 624 行 `server.start(signal).await`。

**机制：** 如果外层 10 分钟超时或取消在 `server.start` 期间 drop future，`ensure_server` 的错误清理分支（GPU 545-551、Crisp 626-633）不会执行，`reservation_id` 和 VRAM ledger 条目可能残留，后续请求可能报 `insufficient-vram`。

**建议：** 用 RAII guard 管理 reservation，在 future drop 时自动释放；或在 `server.start` 外层加 `scopeguard`/Drop 清理。

---

### D12（P2）Rust `EngineClient` 没有请求超时/取消，pending sender 可能残留

**位置：**

- `rust/crates/speech-engine/src/client.rs:320-351`：`request_raw` 插入 `pending` 后 `receiver.await`，没有超时/取消参数；
- `rust/crates/speech-engine/src/client.rs:512-529`：`transcribe` 直接等待响应；
- 如果调用方 future 被 drop，`pending` map 中的 sender 不会立即移除，直到响应到达或连接关闭。

**影响：** 客户端侧无法主动超时/取消；与 D4 叠加导致 IME 卡在 `client.lock()`。不是队列满的直接原因，但会放大卡死表现。

**建议：** 为 `request_raw` 增加取消 token / timeout，并在 future drop 时清理 `pending` 条目。

---

## 三、复现路径与时间线

### 路径 A：插件取消/断开

1. 插件通过 `EngineClient.transcribe(..., signal)` 发送转写；
2. 宿主 abort `signal`，TS 客户端 `drop(connection)` 销毁 socket（`src/engine/client.ts:361-363`）；
3. Rust backend 正在 `await handle_request(Transcribe)`，不读 EOF，也不取消 provider 转写（D1）；
4. 该转写继续持有 `pending=1` 和 `queue`；
5. 插件重连后再次转写，进入 `pending=2` 等待；如果再次 abort，第二个请求也留在队列；
6. 第三次请求检查 `pending >= 2`，立即返回 `speech-multi queue for <id> is full`。

### 路径 B：IME 取消/重启

1. IME `transcribe_audio` 持有 `client.lock()` 等待后端；
2. 用户取消：`cancel_utterance` 只取消本地 token，不通知后端（D4）；
3. 用户重启 IME：正常 `dispose` 卡在 `client.lock()`；强杀则 socket 关闭，但后端仍不取消（D1）；
4. 新 IME 进程发送新转写，后端 `pending` 已满，直接返回 queue full。

### 路径 C：底层 worker/server 卡死

1. ONNX worker 识别线程卡住，或 llama-server/crispasr 卡住；
2. 外层 10 分钟超时 drop Rust future，释放 `pending`/`queue`，但底层进程未停止（D5/D6/D7）；
3. 下一次请求复用同一个卡死 worker/server，再次卡 10 分钟；
4. 期间第二个请求等待，第三个请求 queue full；表现为持续不可用。

---

## 四、运行时确认方法（只读）

本次排查环境无法访问宿主机进程和 `~/.dsh/speech-to-text/multi` 日志，因此未直接确认具体卡住的 provider/子进程。可在宿主机只读执行：

```bash
ps -ef | grep -E 'dsh-speech-engine|llama-server|crispasr|dsh-speech-engine worker'
ls -la ~/.dsh/speech-to-text/multi/run/
ls -la ~/.dsh/speech-to-text/multi/logs/
```

查看：

- `run/*.lock` 中的 backend pid；
- `logs/engine-*.log` 中 `starting backend` / `reloaded` / 超时相关日志；
- `config.json` 中 `maxPending`、`inferenceTimeoutMs` 是否被修改。

---

## 五、修复建议（按优先级）

### P0

1. **恢复连接级取消**：`handle_connection` 为每个连接创建 `CancellationToken`，socket 关闭/出错时 cancel；`transcribe_attempt` 使用 `shared.shutdown` + 连接 token 的组合 token 传给 `provider.transcribe`。
2. **并发处理同连接请求**：`handle_connection` 对每条请求 `tokio::spawn`，或至少把 `Transcribe` 放到独立 task，连接循环继续读取 `Cancel`/`Status`/`Unload`/`Shutdown`。
3. **让取消真正到达 provider**：增加按 request id 取消转写的协议消息，或让 `Cancel` 同时取消活动转写；IME 的 `cancel_utterance`/`dispose` 应关闭连接或发送取消，不能只取消本地 token。
4. **保护 HTTP 响应体读取**：`response.text().await` 放入 `select!`/timeout；超时/取消时停止并重建 worker/server。
5. **ONNX 错误清理**：`response.text()` 失败、JSON 解析失败、超时、取消都调用 `stop_worker()`；复用 worker 前做健康检查。

### P1

6. **`terminate_child` 加最终超时**：`terminate_tree` 返回后最多再等固定时间，避免无界等待。
7. **GPU/Crisp 卡死重建**：超时/连续失败时停止并重建常驻 server，不要只检查 `running()`。
8. **VRAM reservation RAII**：`ensure_server` 的 reservation 在 future drop 时自动释放。
9. **配置热更新**：`inference_timeout_ms` 纳入 provider 重建判断，或 provider 每次读取最新配置。

### P2

10. **Rust `EngineClient` 请求超时/取消**：`request_raw` 支持取消 token/timeout，future drop 时清理 `pending` 条目。
11. **管理接口**：提供强制取消/重置 provider 的只读状态或管理命令，避免只能杀 backend 进程。

---

## 六、验收测试建议

1. **断开取消测试**：客户端发送 `Transcribe` 后立即断开 socket，断言 provider `pending` 在短时间内回到 0，`queue` 可被下一次请求获取。
2. **连续取消测试**：连续两次发送转写并断开，第三次正常转写必须成功，不能返回 `queue is full`。
3. **IME 取消测试**：IME 转写中触发 `cancel_utterance`，断言后端转写被取消、队列释放；`dispose` 在短时间内返回。
4. **HTTP body 卡死测试**：测试 server 返回响应头后卡住 body，断言 provider 在超时/取消后停止 worker/server，下一次请求能重新启动并成功。
5. **同连接控制请求测试**：同一连接上 `Transcribe` 进行中发送 `Status`/`Cancel`/`Shutdown`，断言能及时响应（或明确协议限制）。
6. **配置热更新测试**：修改 `inferenceTimeoutMs` 后，ONNX provider 的 send 超时和 backend 外层超时一致。
7. **进程终止测试**：子进程忽略 SIGTERM 且 SIGKILL 后仍存活（模拟 D 状态）时，`terminate_child` 在有限时间内返回，不永久挂住。

---

## 七、关键代码索引

| 主题 | 位置 |
| --- | --- |
| 后端连接循环（串行 await） | `rust/crates/speech-engine/src/backend.rs:609-640` |
| 后端 Transcribe 处理 | `rust/crates/speech-engine/src/backend.rs:967-1029` |
| 后端转写超时与取消 token | `rust/crates/speech-engine/src/backend.rs:1033-1063` |
| 后端 Cancel（只取消准备） | `rust/crates/speech-engine/src/backend.rs:828-865` |
| 后端 Unload busy | `rust/crates/speech-engine/src/backend.rs:880-887` |
| 后端 Shutdown | `rust/crates/speech-engine/src/backend.rs:943-966` |
| 后端 idle exit | `rust/crates/speech-engine/src/backend.rs:249-257` |
| 后端配置热更新 | `rust/crates/speech-engine/src/backend.rs:77-91`、`192-198` |
| 协议请求类型 | `rust/crates/speech-protocol/src/protocol.rs:134-169` |
| 默认配置 | `rust/crates/speech-protocol/src/shared_config.rs:241-244` |
| ONNX 队列与 pending | `rust/crates/speech-engine/src/onnx_provider.rs:461-469`、`611-617` |
| ONNX worker 启动/复用 | `rust/crates/speech-engine/src/onnx_provider.rs:336-444` |
| ONNX HTTP body 读取 | `rust/crates/speech-engine/src/onnx_provider.rs:500-540` |
| ONNX terminate_child | `rust/crates/speech-engine/src/onnx_provider.rs:33-49` |
| GPU 队列与 pending | `rust/crates/speech-gpu/src/provider.rs:693-701`、`895-901` |
| GPU ensure_server | `rust/crates/speech-gpu/src/provider.rs:481-553` |
| GPU HTTP body 读取 | `rust/crates/speech-gpu/src/server.rs:473-495`、`529-537` |
| GPU terminate_child | `rust/crates/speech-gpu/src/server.rs:130-146` |
| Crisp 队列与 pending | `rust/crates/speech-crisp/src/provider.rs:680-688`、`771-777` |
| Crisp ensure_server | `rust/crates/speech-crisp/src/provider.rs:535-648` |
| Crisp HTTP body 读取 | `rust/crates/speech-crisp/src/server.rs:320-328` |
| Crisp terminate_child | `rust/crates/speech-crisp/src/server.rs:61-77` |
| IME transcribe_audio | `rust/crates/ime-helper/src/session.rs:1235-1259` |
| IME cancel_utterance | `rust/crates/ime-helper/src/session.rs:1330-1358` |
| IME dispose | `rust/crates/ime-helper/src/session.rs:1655-1693` |
| Rust EngineClient request_raw | `rust/crates/speech-engine/src/client.rs:320-351` |
| Rust EngineClient transcribe | `rust/crates/speech-engine/src/client.rs:512-529` |
| Rust EngineClient shutdown | `rust/crates/speech-engine/src/client.rs:554-572` |
| TS EngineClient abort/drop | `src/engine/client.ts:339-363`、`438-474` |
| Worker 单识别线程 | `rust/bins/dsh-speech-engine/src/worker.rs:209-243` |
| Worker HTTP spawn_blocking | `rust/bins/dsh-speech-engine/src/worker.rs:421-424` |

旧 Node 实现对比（`b56a1bc`）：

- `src/engine/backend.ts:417`、`461-469`、`472-479`
- `ime/helper/session.ts:551-558`、`601-604`
- `src/engine/client.ts:361-363`
- `src/provider.ts:468-475`、`491-496`
- `src/gpu/server.ts:275`、`293`

---

## 八、与之前“遥控器排队/按键”问题的关系

之前排查的文档：`docs/ime-remote-trigger-voice-investigation.md`。

### 8.1 两个“队列”不是同一个队列

| 维度 | 之前的问题 | 本次问题 |
| --- | --- | --- |
| 用户说法 | “排队输入能力有问题”“说完一句马上按第二句没反应/没有排队” | “队列满了”“转写不出来” |
| 所在层 | IME 会话状态机 / 遥控器触发层 | provider 后端推理层 |
| 具体队列 | `ImeSession` 没有 pending utterance/trigger 槽位；`start_remote_utterance` 只在 `Idle` 接受 | provider 的 `pending` 计数 + `tokio::sync::Mutex` 串行 `queue`，默认 `maxPending=2` |
| 主要代码 | `rust/crates/ime-helper/src/session.rs:913-957`、`rust/crates/ime-helper/src/cli.rs:864-869`、`rust/crates/ime-remote/src/controller.rs:411-443` | `rust/crates/speech-engine/src/backend.rs:609-640,1033-1063`、三个 provider 的 `transcribe` |
| 直接后果 | 第二句 remote start 被丢弃，表现为“没按下” | 第三个转写立即返回 `speech-multi queue for <id> is full` |

### 8.2 是否有因果关系

**没有直接因果关系：**

- 之前的问题里，第二句在 `Recording`/`Transcribing`/`Preview` 忙态被 `start_remote_utterance` 直接拒绝，**不会向后端发送第二个 `Transcribe` 请求**，因此不会直接占满 provider 的 `pending`/`queue`。
- 之前发现的 press/release 乱序、`controller.rs` 异步 `spawn(finish)` 也不会产生多个并发后端转写：`finish_remote_utterance` 会检查 `remote_episode_id` 和 `state == Recording`，只有一个能进入 `Transcribing`。

**但存在明显的间接叠加：**

1. **本次后端队列卡死会放大之前的“没有排队”症状。**
   - `finish_remote_utterance` 把状态切到 `Transcribing` 后 `await transcribe_audio`（`session.rs:935-956`）；
   - `transcribe_audio` 持有 `client.lock()` 等待后端（`session.rs:1251-1256`）；
   - 如果后端转写卡住或队列满，IME 会长期停留在 `Transcribing`；
   - 此时第二句 remote start 到达，`start_remote_utterance` 因为 `state != Idle` 直接返回 `false`（`session.rs:913-933`），表现就是“按了没反应/没有排队”。
   - 也就是说：**即使之前的问题不修，后端队列卡死也会让“第二句没反应”变成必然且持续的现象。**

2. **如果只修之前的“没有排队”而不修本次后端取消问题，可能让队列满更容易出现。**
   - 若在 `ImeSession` 增加 pending utterance 槽位，第一句还在转写时自动把第二句也发到后端；
   - 后端 `maxPending=2` 下，第一句占 `queue`、第二句占 `pending=2`；
   - 此时任何第三句/重试都会立刻 `queue full`；
   - 如果第一句是僵尸请求（D1/D4），第二句会一直等锁，队列长期满。

3. **两者是同一轮 Rust 重构中同类的“队列/顺序/取消语义缺失”。**
   - 之前：逐消息/逐 trigger `tokio::spawn` 丢失 press/release 顺序；`ImeSession` 没有 utterance 排队；
   - 本次：`handle_connection` 串行 await 且没有连接级取消；provider 队列被未取消请求占满；
   - 共同模式是：旧 Node 实现依赖单线程同步前缀/连接 abort 隐式保证的顺序与取消，Rust 异步化后没有显式补回。

### 8.3 修复顺序建议

1. **先修本次后端取消/队列问题（P0）**：连接断开/取消能释放 provider `pending` 和 `queue`，否则任何 utterance 排队都会继续卡死。
2. **再修之前遥控器触发顺序与 utterance 排队（P1）**：统一串行消费 trigger，增加 pending remote episode 槽位，并让 `finish` 的状态迁移同步完成。
3. 两者都修完后补联合测试：第一句转写中第二句 remote start 被排队；第一句完成后第二句自动转写；连续取消/断开后第三句仍能正常转写，不出现 `queue full`。
