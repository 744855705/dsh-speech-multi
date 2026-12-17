# dsh-speech-multi 语音转换引擎改动说明

> 适用对象：需要使用/排查 dsh-speech-multi 语音转换能力的其他插件和客户端。
>
> 整理对象：当前工作区 `dsh-speech-multi`（版本 `0.3.0-rc.2.0.2`）相对 HEAD `776450b` 的未提交改动中与语音转换引擎相关的部分。IME 前端、Windows 源码和文档等外围改动只列出与引擎交互的部分。

## 1. 一句话结论

语音转换已经从「DSH 插件进程内的 provider 实现」抽离为**共享的纯 Node 引擎 + 每个 provider 一个独立后端进程**。DSH 插件、Linux fcitx5 IME、CLI 都只是引擎的本地 IPC 客户端。

- **没有引入全局引擎守护进程，也没有全局锁**。
- 后端按 `(dataRoot, providerId)` 区分和加锁；同一 provider 被插件和 IME 共用，不同 provider 各自独立。
- **DSH 官方语音接口没有被删除或改签名**：插件仍按官方 `SpeechProvider` 接口注册 provider，官方 `speechToText` 服务仍通过 `register / resolve / transcribe` 调用我们。
- 因此，正常调用官方接口的插件不应该因为这次引擎拆分而「调不到」接口。若某个插件仍然失败，需要看它的具体失败点、错误文本和所用 provider，而不能只归因于引擎拆分。

## 2. 给调用方的推荐方式

### 2.1 通过官方 Host 服务（推荐）

在 Host 代码中使用 DSH 的 `speechToText` 服务，沿用官方调用方式：

```ts
const spec = ctx.speechToText.resolve({ audio }) // audio: 16 kHz 单声道 PCM16 WAV 的 Uint8Array
const transcript = await ctx.speechToText.transcribe(spec, signal)
// transcript => { text, audioSeconds, inferenceSeconds }
```

也可以显式传 provider 或语言：

```ts
const spec = ctx.speechToText.resolve({ audio, providerId, language })
```

官方服务当前的公开流程仍然是：

- `register(provider)`：插件注册 provider；
- `snapshot()` / `subscribe()`：读取 provider 列表和准备状态；
- `prepare(id)` / `cancelPreparation(id)`：准备或取消准备；
- `configure(...)`：更改用户 provider/语言偏好；
- `resolve(request)`：按当前选择解析出 `SpeechSpec`；
- `transcribe(spec, signal)`：只把音频交给 `spec` 指定的 provider。

我们的新引擎只是这些 provider 的实现后端，官方服务本身没有被本仓库替换。

### 2.2 通过官方 Remote 入口

Web 页面上的官方语音按钮通过 `remote.speech` 调用，最终仍在 Host 侧落到上面的 `resolve` / `transcribe` 流程。调用官方页面的语音输入不受引擎拆分影响；当前页面的语音输入也确实可以正常使用。

### 2.3 不要依赖本仓库的内部引擎模块

`package.json` 目前公开的 `exports` 仍然只有插件入口、`worker`、配置/资源等；**新的 `src/engine/*` 和 `src/plugin/*` 不是稳定的对外包 API**。其他插件如果以前直接 import 过本仓库内部的 provider/worker 文件，需要改为：

1. 通过官方 `speechToText` / `remote.speech`；
2. 或由维护方明确增加一个受支持的 engine 公共导出后再调用，不要私自从 `lib/engine/*` 读取。

直接依赖内部文件的插件会随本次重构失效，这属于「使用了未承诺的内部实现」，不是官方接口的破坏。

## 3. 引擎改动前

改动前，`src/index.ts` 在插件激活时直接组装并注册 provider：

- 在插件进程内创建 `ModelProvider`（ONNX/CPU）、`GpuProvider`（llama.cpp GPU）和 `MimoProvider`（CrispASR MiMo）；
- GPU 服务、GPU registry/ledger、进程清理、模型准备、转写都在插件进程的直接控制下；
- 旧 provider 列表来自 `src/catalog.ts`、`src/gpu/spec.ts`、`src/mimo/spec.ts`；旧版本可见的 ID 包括：
  - `multi-xasr`
  - `multi-funasr`
  - `multi-gpu-qwen3-1.7b-bf16`
  - `multi-gpu-qwen3-1.7b-q8`
  - `multi-gpu-qwen3-06b-bf16`
  - `multi-gpu-qwen3-06b-q8`
  - `multi-mimo-q8`
  - `multi-mimo-q6`

插件退出时，插件进程会直接释放自己持有的 GPU 资源。

## 4. 引擎改动后

### 4.1 架构

```
DSH 插件 ── SpeechProvider 适配器 ──┐
Linux fcitx5 IME / helper ──────────┼── EngineClient ── provider backend（每个 provider 一个进程）
CLI / 测试 ─────────────────────────┘        │
                                             └── ModelProvider / GpuProvider / MimoProvider / XasrProvider
```

- 引擎核心在 `src/engine/`，只使用 Node 标准能力，不依赖 cordis/DSH；
- 每个 provider 一个 backend 进程，监听本地 IPC（Linux Unix socket，Windows named pipe）；
- backend 自己负责：provider 实例创建、准备、转写、准备状态、GPU/模型驻留、空闲卸载、清理孤儿和日志；
- 客户端连上已有 backend 时直接复用；没有 backend 时由客户端拉起；
- 最后一个客户端离开后，backend 按空闲策略退出；不再由插件退出直接关掉所有 GPU 服务。

### 4.2 新增的引擎文件

| 文件 | 作用 |
|---|---|
| `src/engine/backend.ts` | 单个 provider 的后端进程：监听本地 socket、认证、单实例锁、请求处理、prepare/transcribe/status/subscribe/shutdown、空闲退出 |
| `src/engine/backend-entry.ts` | backend 可执行入口：`backend-entry <providerId> <dataRoot>` |
| `src/engine/client.ts` | `EngineClient`：连接/启动 backend、请求与响应、事件订阅、音频 base64 传输、错误类型 |
| `src/engine/protocol.ts` | 引擎协议：`ENGINE_PROTOCOL_VERSION = 1`、JSON 行协议、请求/响应/事件类型、端点计算 |
| `src/engine/catalog.ts` | 插件/引擎/IME 共用的 provider 目录、可见性判断、隐藏 provider、默认 IME provider、设备能力 |
| `src/engine/provider-factory.ts` | 在 backend 进程内按 descriptor 创建实际的 `ModelProvider` / `GpuProvider` / `MimoProvider` / `XasrProvider` |
| `src/engine/selection.ts` | 客户端对 provider 的选择持有（selection）、切换顺序、VRAM 预检、旧 provider 的卸载 |
| `src/engine/shared-config.ts` | 机器级共享配置 `<dataRoot>/config.json` 的读写、schemaVersion、默认值和校验 |
| `src/engine/file-lock.ts` | 跨进程文件锁 |
| `src/engine/prepare-lock.ts` | 准备操作锁与过期锁清理 |
| `src/engine/state-file.ts` | 状态文件读写辅助 |
| `src/engine/gpu-ledger.ts` | 按 provider/GPU 记录显存占用与 VRAM 预检 |
| `src/engine/local-inspect.ts` | 本地 provider 检查辅助 |
| `src/engine/backend-log.ts` | 后端日志尾部读取 |
| `src/engine/standalone-subprocess.ts` | 脱离 DSH subprocess 服务时使用的 standalone 进程上下文 |

### 4.3 插件入口和官方适配器

- `src/index.ts` 现在只做四件事：
  1. 解析共享可见 provider 列表；
  2. 把机器级配置写到 `<dataRoot>/config.json`；
  3. 为每个可见 provider 创建一个 `EngineSpeechProvider`，按官方 `SpeechProvider` 注册；
  4. 启动 `SelectionSync`，把插件当前选择同步成引擎的 provider 持有。
- 旧入口中的 GPU 探测/启动/清理、ONNX 模型 provider 直接构造、MiMo provider 直接构造等逻辑已移出插件进程，转到引擎 backend。
- 新增 `src/plugin/engine-provider.ts`：官方 `SpeechProvider` 适配器。它把官方的 `info / preparation / transcribe` 转成 `EngineClient` 调用；`snapshot()`、`prepare()`、取消准备和转写仍按官方接口暴露给 DSH 服务。
- 新增 `src/plugin/selection-sync.ts`：观察 DSH 侧的 provider 选择，维护引擎里的 selection 持有，并在切换时释放旧 provider 的持有、必要时卸载。

### 4.4 Provider 实现

原有的实现类仍然存在，但现在**只在 backend 进程里使用**：

- `src/provider.ts`：ONNX/CPU 路径；
- `src/gpu/provider.ts`、`src/gpu/*`：llama.cpp GPU 路径、构建、文件、registry、server、ledger；
- `src/mimo/provider.ts`、`src/mimo/*`：CrispASR MiMo 路径；
- 新增 `src/xasr/provider.ts`、`src/xasr/server.ts`、`src/xasr/spec.ts`：CrispASR 的 X-ASR provider 实现（当前隐藏，见下）。

`src/engine/provider-factory.ts` 按 `ProviderDescriptor.kind` 创建对应 provider；`EngineClient` 和 backend 之间的业务请求统一是准备、转写和状态，不再由插件进程直接调用 provider 方法。

### 4.5 共享配置

- 机器级配置位置：`<dataRoot>/config.json`；
- 当前 `schemaVersion = 1`；
- 插件是该文件的**唯一写入者**：激活时和 DSH 重新应用配置时写入；
- 引擎、IME 和其他客户端只读；
- 共享字段包含数据目录、模型/线程/VAD/录音上限/超时/GPU 构建与后端、MiMo 等机器级配置；
- 插件独占字段（如 `enabledModels`、`lockFile`、热词字段）不写入共享文件；
- 文件损坏或版本不匹配会抛出 `SharedConfigError`，不会静默使用错误配置；
- `dataRoot` 不能由配置文件重定向，始终使用调用方选择的目录。

IME 自己的每用户设置（热键、触发方式、自动上屏、IME provider 等）仍在 `~/.config/dsh-speech-ime/config.json`，与共享的机器级配置分开。

### 4.6 协议和进程生命周期

- 协议版本：`1`；
- 传输：按行 JSON；音频字段为 base64 字符串（WAV 完整字节）；
- 请求类型包括：`hello`、`status`、`prepare`、`cancel`、`unload`、`subscribe`、`shutdown`、`transcribe`；
- 事件类型当前只有 `event: "state"`，承载准备状态变化；
- 认证：backend/客户端通过 0600 权限的 token 文件握手；
- 单实例：同一 `(dataRoot, providerId)` 只有一个 backend 持有运行锁；
- 同一个 backend 可以被多个客户端共享（插件、IME、其他 IPC 客户端）；
- 客户端关闭连接不会直接停止 backend；backend 在无人持有且空闲超时后释放资源并退出。

### 4.7 当前 provider 可见性（重要变更）

隐藏列表集中在 `src/engine/catalog.ts` 的 `HIDDEN_PROVIDER_IDS`：

```
multi-funasr
multi-xasr-q8-cpu
multi-xasr-q8-gpu
multi-xasr-f16-gpu
```

- `multi-funasr` 是旧 provider，现在从注册目录中隐藏；
- 新增的三个 CrispASR X-ASR provider 也处于隐藏状态；
- 当前这台主机通过共享引擎看到的可见 provider 是：

| provider id | 显示名 | 设备 |
|---|---|---|
| `multi-gpu-qwen3-1.7b-bf16` | Qwen3-ASR 1.7B BF16 (GPU) | gpu |
| `multi-gpu-qwen3-1.7b-q8` | Qwen3-ASR 1.7B Q8_0 (GPU) | gpu |
| `multi-gpu-qwen3-06b-bf16` | Qwen3-ASR 0.6B BF16 (GPU) | gpu |
| `multi-gpu-qwen3-06b-q8` | Qwen3-ASR 0.6B Q8_0 (GPU) | gpu |
| `multi-mimo-q8` | MiMo-V2.5-ASR Q8_0 | gpu |
| `multi-mimo-q6` | MiMo-V2.5-ASR Q6_K | gpu |
| `multi-xasr` | X-ASR zh-en (int8, punctuation) | cpu |

不同机器的可见列表会随 GPU、显存和设备等级变化；插件和 IME 使用同一份可见性判断。

### 4.8 音频契约

引擎延续了原来的要求：

- RIFF/WAVE 文件；
- 16 kHz；
- 单声道；
- PCM16（未压缩 PCM，16-bit）；
- 转写时 `decodeWave` 会校验这些条件，不满足直接报错，不会静默重采样。

页面官方的 `Remote` 路径还会额外校验 base64 和字节上限；直接通过 Host 服务或引擎调用时，provider/引擎仍会对 WAV 做上述校验。

### 4.9 状态与其他行为变化

- provider 的准备状态现在由各 backend 维护；`snapshot()` 中每个 provider 的 `preparation` 是后端当前状态；
- `prepare(id)` 会加入已有准备，重复调用通常不会重复启动模型/下载；
- selection 切换时会先释放旧 provider 的持有，再检查新 provider 的显存条件；显存不足时保留新选择并报告 `insufficient-vram`；
- provider 的错误通过 `EngineClientError`/backend 响应返回，可能包含 `not-prepared` 等 code；调用方应把错误文本和 code 透传给用户，而不是静默重试；
- 插件退出不再终止其他客户端（例如 IME）仍在使用的 backend；GPU 资源释放由最后持有者和空闲策略决定。

## 5. 对官方接口调用方的影响

### 5.1 不受到影响的部分

- DSH 官方的 `speechToText` 服务名称和调用路径未改；
- `SpeechProvider` 注册形状仍是 `{ info, preparation, transcribe }`；
- 官方服务仍保留 `resolve(request)` → `transcribe(spec, signal)` 的流程；
- 页面的官方语音输入仍然正常使用；
- 通过 `remote.speech` 调用的页面流程不需要为本引擎改动做适配。

### 5.2 需要留意的可见变化

1. **provider 列表变了**：`multi-funasr` 以及隐藏的 X-ASR 不再出现在官方目录里。如果其他插件/配置硬编码了这些 ID，`resolve` 会以「provider 不可用」失败；应改用当前 catalog 的 provider 列表或 `auto` 选择。
2. **provider 的资源生命周期变了**：插件卸载不再保证 GPU 后端立刻退出；不要依赖「卸载插件就会释放 GPU」。
3. **共享配置是插件单写**：其他进程不要依赖直接手改 `<dataRoot>/config.json` 持久化设置；插件重新激活时会覆盖它。
4. **准备状态来自共享 backend**：准备操作可能由插件或 IME 任一客户端发起，其他客户端看到的是共享状态；等待准备完成时请按状态轮询/订阅，不要假设调用 `prepare` 后立即 `ready`。
5. **WAV 格式要求未变但必须满足**：16 kHz 单声道 PCM16。遥控器设备若协商到 8 kHz PCM（ATVV codec `0x01`）而输出 8 kHz WAV，会直接被引擎拒绝。
6. **直接使用内部 provider/client 的代码会失效**：它们不在公开 exports 中；官方服务才是兼容边界。

### 5.3 对 dsh-g9n9n-remote（遥控器插件）的初步核对

此前查看其调用路径时看到：

- Host 侧通过 `ctx.get('speechToText')` 获取官方服务；
- 录音结束后调用官方 `resolve({ audio: capture.wav })`，再用 `transcribe(spec, signal)`；
- 它不直接 import `dsh-speech-multi` 的内部引擎模块。

官方服务当前仍有 `resolve` 和 `transcribe`，所以从接口层面看，引擎拆分不应该让这两个方法「消失」。它失败时可能是：

- 所选 provider 不在当前可见目录/准备失败；
- 遥控器提交的 WAV 不满足 16 kHz/单声道/PCM16；
- 官方服务或遥控器插件版本不匹配；
- 遥控器录音链路本身没有产生有效音频；
- 插件把某个 provider 错误或超时归类成失败。

另外，之前查看其代码时注意到一处与 provider 状态读取有关的旧写法（从 `snapshot()` 的 provider 视图读取 `item.info?.id`，而当前官方视图把 `id` 放在顶层）。这会影响阶段徽标的判断，但不是转写请求被调用的必要条件；最终仍需以实际错误为准。

## 6. 建议的排查顺序（遥控器/第三方插件）

1. **确认失败阶段**：是遥控器按键后根本没有音频/没有进入转写，还是已经有音频但转写返回错误？
2. **记录错误原文**：页面提示、浏览器控制台、DSH 终端/宿主日志中与 `speech`、`transcribe`、`resolve`、`provider` 相关的完整行。
3. **确认当前 provider**：页面当前选择的 provider 是什么？同一 provider 下页面官方语音输入是否正常？遥控器插件是否需要指定不同 provider？
4. **确认官方服务版本**：宿主 DSH 版本、插件版本；`speechToText` 是否确实提供 `snapshot / resolve / transcribe`。
5. **检查音频**：遥控器发出的 WAV 是否为 16 kHz、单声道、PCM16；长度是否超过当前设备等级的 `maxRecordingSeconds`/`maxAudioBytes`。
6. **检查准备状态**：`snapshot().providers` 中选中 provider 的 `preparation.phase` 是否为 `ready`/`standby`，是否卡在 `loading`/`waking`/`failed`。

## 7. 变更文件索引（引擎相关）

新增：

- `src/engine/`：`backend.ts`、`backend-entry.ts`、`backend-log.ts`、`catalog.ts`、`client.ts`、`file-lock.ts`、`gpu-ledger.ts`、`local-inspect.ts`、`prepare-lock.ts`、`protocol.ts`、`provider-factory.ts`、`selection.ts`、`shared-config.ts`、`standalone-subprocess.ts`、`state-file.ts`
- `src/plugin/engine-provider.ts`、`src/plugin/selection-sync.ts`
- `src/xasr/provider.ts`、`src/xasr/server.ts`、`src/xasr/spec.ts`
- `ime/helper/*`（IME helper/客户端；IME-only 代码，已从 `src/`/DSH 插件包移出；不是 DSH provider 的公开 API）
- `tests/engine.spec.ts`、`tests/engine-integration.spec.ts`、`tests/ime-helper.spec.ts`、`tests/xasr.spec.ts`、`tests/plugin.spec.ts`

主要修改：

- `src/index.ts`：插件入口改为注册 `EngineSpeechProvider`、写共享配置、启动 selection 同步；
- `src/provider.ts`、`src/gpu/provider.ts`、`src/gpu/build.ts`、`src/gpu/files.ts`、`src/gpu/ledger.ts`、`src/gpu/registry.ts`、`src/gpu/server.ts`；
- `src/mimo/build.ts`、`src/mimo/provider.ts`、`src/mimo/server.ts`、`src/mimo/spec.ts`、`src/mimo/files.ts`；
- `src/runtime/prepare.ts`、`src/runtime/assets.ts` 等运行时准备路径。

验证：当前工作区 `pnpm typecheck`、`pnpm build`、`pnpm test` 已通过（369 个测试）；新增引擎/插件/IME 测试也在其中。
