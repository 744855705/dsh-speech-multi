# `dsh-speech-multi` 架构评估、完整问题清单与三端输入法统一对齐方案

> 文档生成日期：2026-12-24  
> 适用仓库：`dsh-speech-multi`（DeepSeek-Harness 语音输入插件 + Linux / Windows / macOS 多系统纯语音输入法）  
> 核心架构约束：不引入全局引擎守护进程与全局锁；推理后端按 `(dataRoot, providerId)` 按需启动与共享驻留；机器级配置 `<dataRoot>/config.json` 由插件单写且引擎/IME 只读；插件与 IME 独立分包发布；显存不足采用准入报错而非静默回退 CPU；macOS 保持单进程 InputMethodKit 与 Bundle ID 固定 ad-hoc 签名。

---

## 一、总体架构与综合评价

### 1.1 系统整体拓扑

```mermaid
flowchart TD
    subgraph Clients["客户端层（共享推理后端，配置相互独立）"]
        DSH["DSH 语音插件 (src/index.ts + src/plugin/)"]
        LIN["Linux IME (fcitx5 addon + Qt6/LayerShellQt overlay)"]
        WIN["Windows IME (Tray + WH_KEYBOARD_LL + TSF DLL + WASAPI)"]
        MAC["macOS IME (Swift IMK App + CGEventTap + AVAudioEngine)"]
    end

    subgraph Helper["IME 控制层 (ime/helper/ + ime/remote/ + ime/settings-web/)"]
        SRV["ImeServer (Unix Socket / Named Pipe)"]
        SES["ImeSession (状态机 / 录音 / 静音自停 / 选型持有)"]
        REM["RemoteController (G9N9N BLE/HID/动作注入)"]
        WEB["SettingsWeb (Loopback HTTP 设置页)"]
    end

    subgraph Engine["共享纯 Node 推理引擎层 (src/engine/) — 按 (dataRoot, providerId) 隔离"]
        CLI["EngineClient + Selection + VRAM Ledger"]
        B1["Backend: multi-xasr (ONNX Worker / sherpa-onnx)"]
        B2["Backend: multi-gpu-qwen3-* (llama-server / llama.cpp)"]
        B3["Backend: multi-mimo-* (crispasr --server / CrispASR)"]
    end

    subgraph SharedState["共享磁盘状态 (<dataRoot>)"]
        CFG["config.json (插件单写 / 引擎&IME 只读)"]
        VRAM["gpu/vram-ledger.json + selections.json + servers.json"]
        LOCKS["locks/*.lock (准备锁) + run/*.lock/*.sock"]
    end

    DSH -->|"EngineClient IPC"| CLI
    LIN -->|"control.sock"| SRV
    WIN -->|"named pipe"| SRV
    MAC -->|"control.sock"| SRV
    SRV <--> SES
    REM <--> SES
    WEB <--> SES
    WEB <--> REM
    SES -->|"EngineClient IPC"| CLI

    CLI --> B1
    CLI --> B2
    CLI --> B3
    B1 & B2 & B3 <--> SharedState
    DSH -->|"单写镜像"| CFG
```

### 1.2 架构评价总览

| 评估维度 | 当前水准 | 核心结论 |
|---|---|---|
| **插件与 IME 共享推理后端架构** | ★★★★☆（设计正确，落地存在显存账本漏洞） | 按 `(dataRoot, providerId)` 拆出无全局守护进程的按需纯 Node 后端完全契合「共享显存 + 无 DSH 独立运行」目标，但旧的单进程 `src/gpu/registry.ts` 与新跨进程 `vram-ledger.json` 存在语义错配，导致二次转写 + 空闲卸载后出现幽灵显存泄漏。 |
| **多模型适配（ONNX / llama.cpp / CrispASR）** | ★★★☆☆（能力完备，但契约不统一） | 三个推理运行时均可工作，但 `ModelProvider`、`GpuProvider`、`MimoProvider`、`XasrProvider` 在并发排队、超时控制、转写健康检查拒绝策略、保活机制、`unload()` 生命周期与 `setupEstimate` 元数据上存在明显分裂。 |
| **多平台适配（Linux / Windows / macOS / Android）** | ★★★☆☆（抽象分层好，但存在致命回归与泄漏） | `PlatformProfile`（GPU 构建/探测）与 `ime/remote/host/platform/`（遥控器）分层清晰，但 GPU 引擎层存在 `Vulkan` 门禁一行误杀全平台、Windows/macOS 孤儿进程与进程树终止硬编码 `llama-server`、Android 缓存重启崩溃、以及多处绕过 `PlatformProfile` 直接判断 `process.platform` 的问题。 |
| **三端输入法一致性（功能 / 悬浮窗 / 菜单 / 设置页）** | ★★☆☆☆（同源不同貌，分裂明显） | 三端均复用同一个 Node helper 和 Web 设置页，但悬浮球呈三种造型/三套配色、HUD 样式文案割裂且 Linux 缺失、托盘图标/菜单不对齐、设置页以遥控器为主且缺少独立输入法必备的模型准备/准备锁/麦克风/独立权限诊断能力，且三端各有高危交互 Bug。 |

---

## 二、全仓库扫描问题清单（6 大模块，共 67 项）

### 模块 A：共享推理引擎、多模型与多平台底层（`E-01` ~ `E-16`）

| 编号 | 级别 | 位置 | 问题描述与根因 | 解决方案 |
|---|---|---|---|---|
| **E-01** | **P0** | `src/gpu/backend.ts:461-472` | **Vulkan 后端在所有操作系统上被无条件禁用**：第 465 行 `if (platform.runtimeSource === 'build') return false` 本意排除 Android 交叉编译，但 4 个 `PlatformProfile`（Linux/macOS/Windows/Android）全为 `runtimeSource: 'build'`，导致 Linux/Windows 永远探测不到 Vulkan GPU。 | 改为 `if (platform.runtimePreference === 'build-first') return false`，并新增 Linux/Windows `detectGpu('vulkan', ...)` 回归测试。 |
| **E-02** | **P0** | `src/gpu/provider.ts:241-258`, `src/mimo/provider.ts:276-294`, `src/xasr/provider.ts:218-231`, `src/engine/gpu-ledger.ts:116-140`, `src/gpu/registry.ts:261` | **二次转写 + 空闲卸载导致「幽灵显存泄漏」**：第 1 次转写调 `reserveVram()` 生成 `id=A` 并绑进 server 的 `onStopped`；第 2 次转写再调 `reserveVram()` 生成新 `id=B` 覆写 `id=A`，但 `reserveGpu()` 复用既有 server 不再执行工厂函数。空闲卸载时 `onStopped` 只删失效的 `id=A`，新 `id=B`（2–9.7 GB）永久滞留 `vram-ledger.json` 直到后端 Node 进程退出。 | 将 VRAM 预留与常驻 server 实例 1:1 绑定（仅在启动新 server 或当前无预留时预留，且 `onStopped` 直接调用 `releaseVram(dataRoot, providerId)` 清理本进程持有的该 provider 条目）；补充集成测试。 |
| **E-03** | **P0** | `src/engine/backend.ts:201-207`, `ime/helper/session.ts:154-174`, `src/plugin/engine-provider.ts:199-201` | **客户端长连接滞留，后端进程永不空闲退出（放大 E-02）**：后端在 `connections.size > 0` 时不退出；IME 缓存所有历史 `EngineClient` 永不关闭；插件 `unloadExisting()` 也会建立并保持持久连接。 | ① IME `select()` 切换后关闭并移出旧 provider 的 `EngineClient`；② `EngineClient.unloadExisting()` 使用短连接发完即关；③ 插件 `SelectionSync` 切走旧 provider 时主动断开其长连接。 |
| **E-04** | **P0** | `src/gpu/platform.ts:487-490`, `src/gpu/platform.ts:754-839` | **Win/macOS 孤儿进程识别与进程树终止硬编码 `llama-server`**：`DARWIN.commandLine`、`WINDOWS.commandLine`、`terminateTree()` Windows `alive()` 均硬编码 `listProcesses('llama-server')`。Win/macOS 无法清理孤儿 `crispasr`（macOS 单测 `tests/gpu.spec.ts:717` 已复现失败），Windows 取消 CMake/编译任务跳过 `taskkill`。 | 按 PID 通用查询：macOS 用 `ps -p <pid> -o command=`；Windows 用 `Get-CimInstance Win32_Process -Filter "ProcessId = ${pid}"` 查命令行，用 `process.kill(pid, 0)` 判存活；修复 `listProcesses()` 防止重复 `.exe` 与未转义注入。 |
| **E-05** | **P0** | `src/engine/catalog.ts:384-387`, `src/gpu/provider.ts:141-154,276-284`, `src/engine/backend.ts:436`, `ime/helper/session.ts:125` | **Android 缓存重启转写崩溃 + CPU 回退漏传 `environment`**：重启后 `inspect()` 命中磁盘缓存直接 `standby`，但 `device.vramBytes` 仍为占位符 `0`，转写时 `reserveVram()` 抛错触发 CPU 回退，而 `transcribeWithLlama()` 漏传 `environment` 导致动态库解析失败；独立后端与 IME 也漏调 `withSuppliedRuntime()`。 | ① `GpuProvider.run()` 在 `this.devicePending && this.device.vramBytes <= 0` 时先调 `resolveDevice(built)`；② CPU 回退 `transcribeWithLlama()` 传入 `environment: profile.libraryEnvironment(batch)`；③ `backend.ts` / `session.ts` / `cli.ts` 统一调用 `withSuppliedRuntime()`。 |
| **E-06** | **P1** | `src/engine/selection.ts:171-211`, `src/plugin/selection-sync.ts:83-90`, `ime/helper/session.ts:206` | **显存准入 TOCTOU 超卖、不可用状态僵死与插件驱逐盲区**：`switchSelection()` 仅做只读预检；一方释放显存后另一方 `availabilityError` 永不自愈；插件 `SelectionSync` 无法驱逐不在 `this.providers` 内的 IME 启动 provider。 | ① `SelectionSync` 驱逐未知 `providerId` 时使用短连接 `EngineClient`；② 转写/录音前若处于 `insufficient-vram`，自动重跑一次 `switchSelection` / `precheckVram` 实现无感自愈。 |
| **E-07** | **P1** | `src/gpu/provider.ts:183-214`, `src/engine/provider-factory.ts:74-79` | **`GpuProvider` 契约残缺**：无串行队列与 `maxPending` 限流、不执行 `inferenceTimeoutMs`、忽略设备等级 `maxRecordingSeconds`、未实现 `unload()` 与 `dispose()`。 | 补齐串行队列 `tail`、`maxPending`、`withDeadline(signal, inferenceTimeoutMs)`、接收设备等级 `maxRecordingSeconds` 以及显式 `unload()`/`dispose()`。 |
| **E-08** | **P1** | `src/provider.ts:463-478`, `src/gpu/provider.ts:201-208`, `src/mimo/provider.ts:299-302`, `src/xasr/provider.ts:169-172` | **转写健康检查策略分裂**：`ModelProvider` 在 `!verdict.ok` 时抛错拒绝并重启 worker，而 `GpuProvider`/`MimoProvider`/`XasrProvider` 仅打 warn 日志却仍返回坏文本。 | 统一健康检查策略：对控制 token 泄漏与严重重复/空文本明确拦截报错（同时保证正常短语音与单测不受误伤）；ONNX 侧仅内容拒绝时不暴力杀健康 worker。 |
| **E-09** | **P1** | `src/gpu/server.ts:199-203`, `src/mimo/server.ts:207-212` | **常驻服务启动轮询不可取消**：`serverReady()` 最长等 120s / 300s 且不监听 `AbortSignal`。 | 把 `signal` 传入公共 `waitServerReady(port, deadline, signal)`，abort 时立即退出轮询并 `stop()` 终止子进程。 |
| **E-10** | **P1** | `src/mimo/spec.ts:73`, `src/mimo/server.ts:86`, `src/gpu/platform.ts:230-241`, `src/engine/file-lock.ts:131` | **`PlatformProfile` 抽象被 `process.platform` 绕过**：`mimo/spec.ts` 与 `mimo/server.ts` 自行判断平台后缀与库路径变量；`which()` 用宿主 `delimiter` 且忽略 Windows `Path` 大小写；`file-lock.ts` 仅 Linux 检查 PID 命令行。 | 统一经 `hostProfile()` 读取 `executableSuffix` 与 `libraryEnvironment()`；修复 `which()` 按 `platform` 选分隔符并大小写无关读 `PATH`/`Path`。 |
| **E-11** | **P1** | `src/engine/backend.ts:436` | **运行中后端不感知 `<dataRoot>/config.json` 更新**：DSH 修改 `threads`/`idleTimeoutMs`/`keepAliveSeconds` 对已运行后端不生效。 | 后端检查 `<dataRoot>/config.json` `mtimeMs` 变化，自动刷新热配置参数（`idleTimeoutMs`、`inferenceTimeoutMs`、`maxRecordingSeconds`、`keepAliveSeconds` 等）。 |
| **E-12** | **P1** | `src/gpu/registry.ts:222-265`, `src/engine/backend.ts:315-326` | **旧单进程 `registry.ts` 残留与状态语义不一致**：`unload` 后 ONNX 进入 `standby` 而 GPU/MiMo 停在 `ready`。 | 保持 `registry.ts` 兼容导出同时收口单后端驻留语义；`GpuProvider.unload()` 释放模型后刷新状态。 |
| **E-13** | **P2** | `src/mimo/server.ts:251-258`, `src/mimo/provider.ts:34-41`, `src/mimo/build.ts:53-55,184-205`, `src/gpu/build.ts:575` | **CrispASR 与 llama.cpp 构建/元数据不一致**：`mimoProviderInfo` 缺 `setupEstimate`；`ensureCrispBinary` 不做 `isUsableBinary` 校验且不清理旧版本目录；`gpu/build.ts` 非 HIP 时也调 `amdGpuTargets()`；`CrispServer.ping()` 仅查 `/health`。 | 补齐 `mimoProviderInfo.setupEstimate`、`isUsableBinary` 校验、旧构建清理；`gpu/build.ts` 仅 `backend === 'hip'` 时探测 AMD targets。 |
| **E-14** | **P2** | `src/gpu/provider.ts:340-341`, `src/gpu/build.ts:511`, `src/runtime/prepare.ts:138-169`, `src/runtime/tar.ts:86-97` | **准备进度卡 0 字节 & 大文件缓存重下 & tar 解析限制**：`GpuProvider.install()` 在模型已缓存时编译全程显示 `0 B`；`prepare.ts:138` 分片包未校验已合并文件导致解压失败重下 3.7–8.8 GB；`prepare.ts:169` 错把压缩包路径传给 `isInstalled()`；`tar.ts` 忽略 ustar `prefix`。 | `ensureLlamaBinary` 转发下载进度并在 `extract`/`compile` 清空 `this.download`；分片下载前校验已合并文件；修正 `prepare.ts:169`；`tar.ts` 支持 ustar `prefix`。 |
| **E-15** | **P2** | `src/engine/catalog.ts:202-300`, `src/config.ts:272-285`, `src/engine/protocol.ts:34`, `src/gpu/ledger.ts:70-129`, `src/provider.ts:340-345` | **启动探测重复、配置校验遗漏、Socket 路径长度与账本细节**：`resolveVisibleProviders` 最多重复 3 次 `detectGpu()`；`validateConfig` 重复校 `dataRoot`/`lockFile` 漏校 `gpuLocalRoot`/`gpuToolchainRoot`；macOS `sun_path` 104 字节上限风险；`writeLedger` 固定 `.tmp` 且外置 `gpuBinary`+`gpuLocalRoot` 漏认 `llama-server`。 | 单次缓存 `detectGpu()`；补齐 `validateConfig`；macOS 超长 socket 路径自动落短路径；`writeLedger` 改用 `writeJsonState()` 且通过 `--mmproj` + `--no-webui` 辅助识别外置 `llama-server`。 |
| **E-16** | **P2** | `tests/gpu.spec.ts:1183,1648-1661` | **测试夹具硬编码 Linux ELF 魔数**：在 macOS 上跑 `pnpm test` 必败 3 个用例。 | 测试夹具使用跨平台有效可执行头（按 `process.platform` 写 ELF/Mach-O/PE 或 `#!/bin/sh`）。 |

---

### 模块 B：共享 IME 控制层、设置页与打包（`H-01` ~ `H-12`）

| 编号 | 级别 | 位置 | 问题描述与根因 | 解决方案 |
|---|---|---|---|---|
| **H-01** | **P0** | `ime/helper/session.ts:428-462`, `ime/helper/status-notifier.ts:47-62` | **`error` 后紧跟 `state: 'idle'` 瞬间冲掉三端错误反馈**：录音停止或转写失败后连续发 `error` + `state:'idle'`，立即关闭 Linux `notify-send`、清空 preedit、重置 Linux/Windows 托盘 tooltip；而 `startUtterance()` 报错不发 `state:'idle'` 导致 Linux preedit 永久挂错。 | `error` 事件携带 `expiresMs: 5000`，紧随其后的 `state: 'idle'` 携带 `preserveError: true`；`status-notifier.ts` 与三端前端在 5 秒窗口内不被 `idle` 抹掉错误展示。 |
| **H-02** | **P1** | `ime/helper/session.ts:454-455`, `ime/linux/overlay/main.cpp:225-237`, `ime/windows/src/tray-helper.cpp:332-351` | **`preview` 后紧跟 `state: 'preview'` 覆盖预览 Tooltip**：刚设置的预览文字摘要瞬间被覆盖成 `"— 预览"`。 | 先发射 `state: 'preview'`（附带 `previewText`）再发射 `preview` 事件，避免覆盖预览摘要。 |
| **H-03** | **P1** | `ime/helper/session.ts:346-350` | **`toggleLocalDictation()` 缺 `startingUtterance` 重入保护**：快速双击悬浮球会在 120ms 启动窗口并发启动两个录音子进程并泄漏第一个。 | 复用 `startingUtterance` 互斥锁，并在 `state` 事件中携带 `triggerSource`（`hold-key` / `toggle-key` / `floating-mic` / `remote`）。 |
| **H-04** | **P1** | `ime/helper/session.ts:451-456` | **空识别文本仍进入 `preview` 态**：`autoCommit=false` 且返回空串时，Windows HUD 隐藏但钩子隐形拦截 Enter/Esc。 | `result.text.trim().length === 0` 时直接回 `idle` 并通过 `error` 通道提示「未识别到有效语音」，不进入空 `preview`。 |
| **H-05** | **P1** | `ime/helper/hotkey-spec.ts`, `ime/helper/settings-web.ts:95-103` | **热键解析与校验三端割裂**：缺少 `linuxHotkeySpec`；`settings-web.ts` 仅校验 `darwin`，Win/Linux 可保存无效键位。 | 新增 `linuxHotkeySpec` 与统一 `platformHotkeySpec(hotkey, platform)`，在 `hello`/`settings` 下发三端，并在 `settings-web.ts` 按当前平台校验。 |
| **H-06** | **P1** | `ime/helper/server.ts:74-320` | **控制服务缺优雅 `shutdown` 指令 & 状态载荷不足**：Windows 退出只能 `TerminateProcess` 强杀；前端拿不到 `providerName`/`preparationPhase`/`hudEnabled`/`floatingMicPosition`。 | 新增 `shutdown`、`set-mic-position`、`reset-mic-position` 控制消息；在 `hello`/`settings`/`state` 补齐引擎名、准备阶段、HUD 开关与悬浮球位置。 |
| **H-07** | **P1** | `ime/helper/recorder.ts:117-185` | **`recorder.ts` 跨平台缺陷**：`wasapi`/`macos` 丢弃 `options.device`；第 165 行仅判 `'/'` 漏判 Windows `\`；第 182 行 `spawn` 漏传 `options.environment`；`maxSeconds` 未使用。 | 透传 `--device` 至 `wasapi`/`macos`；新增跨平台 `listAudioInputDevices()`；修复 `\` 路径判断与 `env: environment` 透传。 |
| **H-08** | **P1** | `ime/settings-web/{index.html,app.js,style.css}`, `ime/helper/settings-web.ts` | **共享 Web 设置页定位失衡且缺核心能力**：标题/胶囊以遥控器为主；缺模型准备状态与「准备/取消准备」按钮；缺准备锁管理与二次确认清除；缺录音麦克风选择；系统权限面板藏在遥控器开关内；暴露已隐藏模型的内部字段 `hotwordsModels`；热词上限 200 与插件 400 不一致；标签硬编码 OS 名。 | 全面重构为统一的「DSH 语音输入法设置中心」（5 大卡片：模型管理与准备锁、录音与听写、悬浮窗与外观、独立系统权限与诊断、折叠遥控器），新增准备/取消/准备锁/麦克风/系统诊断/重置位置 API，热词上限对齐 400。 |
| **H-09** | **P1** | `ime/helper/settings-ui.ts:51`, `ime/windows/settings.ps1`, `ime/helper/cli.ts:109-134` | **竞争设置页与废弃代码残留**：`settings-ui.ts` 无入口且 `kdialog --menu` 错传 `'40' '16'`；`settings.ps1` 仍被打包；`cli.ts config set` 拒绝 `floatingMicSize`。 | 删除 `settings-ui.ts` 与 `settings.ps1`；精简 Linux fcitx5 配置页为单按钮打开 `settings-web`；`cli.ts config set` 支持 `floatingMicSize` 与 `hudEnabled`。 |
| **H-10** | **P1** | `ime/helper/cli.ts:259-319`, `ime/helper/settings-web.ts:346-487` | **Standalone `settings-serve` 不同步 live helper + 安全隐患**：独立服务保存不重载运行中的 helper；`?token=` 暴露在浏览器命令行与历史中；`.mobileconfig` 无鉴权且在全平台暴露。 | `settings-serve` 保存后若检测到运行中的 control socket 自动发 `reload`；支持一次性短码 `?code=` 换取 `HttpOnly` Cookie（兼容 `?token=`）；`.mobileconfig` 限 `platform === 'darwin'` 且鉴权后下载。 |
| **H-11** | **P2** | `ime/build-{linux,windows,macos}-package.mjs` | **打包脚本重复与漂移**：三份复制的 `copyPackageClosure`；Linux 缺旧 `imelib` 清理与引擎文件校验；Linux/Windows 误打包 macOS `.mobileconfig`。 | 抽取公共 `ime/scripts/package-common.mjs` 统一闭包复制、清理重建与引擎完整性校验；仅 macOS 打包 `.mobileconfig`。 |
| **H-12** | **P2** | `ime/helper/status-notifier.ts:75-122` | **Linux 通知文案写死**：`toggle` 与悬浮球点击也提示 `● 录音中… 松开结束`。 | 按 `triggerSource` 动态切换提示文案，且配合 `preserveError` 不误关报错通知。 |

---

### 模块 C：多平台遥控器子系统 `ime/remote/`（`R-01` ~ `R-07`）

| 编号 | 级别 | 位置 | 问题描述与根因 | 解决方案 |
|---|---|---|---|---|
| **R-01** | **P1** | `ime/remote/actions/{chord,linux,win32,darwin}.ts`, `ime/macos/Sources/DSHInjector.swift:117-127` | **三端键码表与 `parseChord()` 不一致**：`F13-F24`/`Numpad*`/`Insert`/`PrintScreen`/`Pause`/`ContextMenu` 各端缺失不同；macOS `MediaStop` 未被 `DSHInjector.swift` 支持。 | 补全三端键码表并在保存时按平台校验，补充全键位交叉回归测试。 |
| **R-02** | **P1** | `ime/remote/actions/executor.ts:90-101`, `actions/{darwin,win32}.ts` | **Win/macOS 长按连发每 80ms 并发拉起新进程且无串行排队**。 | 在 `RemoteActionExecutor` 增加串行队列防止连发乱序与并发风暴。 |
| **R-03** | **P1** | `ime/remote/actions/win32.ts:175`, `ime/helper/settings-web.ts:487` | **Windows 启动器经 `cmd.exe /c start` 存在 `&` 截断与元字符注入风险**。 | 改用 PowerShell `-EncodedCommand` 调用 `Start-Process -FilePath`（零 shell 拼接风险）。 |
| **R-04** | **P1** | `ime/remote/controller.ts:157`, `ime/remote/host/platform/darwin/access.ts:63-77` | **`POST /api/refresh` 忽略 `{ fresh: true }` & macOS 权限不区分固件批次**。 | `describe({ fresh })` 透传 `{ fresh }`；macOS `probeAccess` 按固件批次判断是否需要 `.mobileconfig`。 |
| **R-05** | **P2** | `ime/remote/actions/linux.ts:251`, `linux/atvv-bluez.ts:44`, `ime/remote/config.ts:80` | **Linux `uinput` 不识别 `shutdown`、`atvv-bluez` 忽略 `DSH_SPEECH_IME_PYTHON`、`config.ts` 硬拼 `/`**。 | 补全 `shutdown` 退出分支、支持 `DSH_SPEECH_IME_PYTHON`、改用 `join()`。 |
| **R-06** | **P2** | `darwin/helper-process.ts:42-64`, `win32/helper-process.ts:56-76` | **macOS 遥控器 helper 环境变量在模块加载期读死，与 Windows 动态解析不一致**。 | 改为调用期动态解析，支持 `DSH_SPEECH_REMOTE_HELPER` 并兼容旧 `G9N9N_HELPER_PATH`。 |
| **R-07** | **P2** | `ime/remote/shared/protocol.ts`, `darwin/media-keys.ts:24`, `core/voice-firmware.ts:234` | **遗留未接线死代码**：`media-keys.ts` 硬编码 `15.8.3` 且未被暴露、`resolveFirmwareProfile` 未在 `RemoteController` 接入。 | `RemoteController` 接入 `resolveFirmwareProfile` 以支持环境变量覆盖，清理或按规范标注未用模块。 |

---

### 模块 D：Windows 端输入法（`W-01` ~ `W-11` — 属 Phase 3C）

| 编号 | 级别 | 位置 | 问题描述与根因 | 解决方案 |
|---|---|---|---|---|
| **W-01** | **P0** | `ime/windows/src/tray-helper.cpp:443-452` | 按住模式超过 500ms 自动连发按键泄漏进前台应用。 | `!release && gHotkeyDown` 且 `vkCode == hotkey.vk` 时直接 `return 1;` 吞掉，断连时复位 `gHotkeyDown`。 |
| **W-02** | **P0** | `ime/windows/src/tray-helper.cpp:645-658` | UIA 同步 COM 查询跑在 `WH_KEYBOARD_LL` UI 线程，卡顿超 300ms 触发系统永久卸钩。 | 移至独立后台线程（仅 HUD 显示时唤醒），补 `TextPattern2` 与元素框兜底。 |
| **W-03** | **P0** | `ime/windows/src/tray-helper.cpp:1158-1163` | 退出时 `TerminateProcess` 强杀 helper 跳过清理且 `reader.join()` 可能挂死。 | 发 `{"type":"shutdown"}` 等 2s 优雅退出；用 `CancelSynchronousIo()` 唤醒阻塞 `ReadFile`。 |
| **W-04** | **P0** | `ime/windows/installer.iss:13-59` | 完成页勾选启动以管理员拉起托盘破坏 TSF 互斥量；卸载 `taskkill` 竞态且漏删旧哈希 DLL；开始菜单设页闪黑框。 | 加 `runasoriginaluser`；卸载调 `install-cleanup.exe` + `waituntilterminated` 并清理旧 DLL；托盘加 `--open-settings` 供开始菜单无黑框调用。 |
| **W-05** | **P1** | `ime/windows/tsf/tsf-service.cpp:457-483,676-681` | 缺 `GUID_TFCAT_TIPCAP_IMMERSIVESUPPORT`（UWP 不可用）、提交缺 `SetSelection`、失败静默丢字、`tryConnect<->refreshFocus` 互递归风险。 | 补注册类别与 `SetSelection`、失败回执触发 `SendInput` 回退、切断递归。 |
| **W-06** | **P1** | `ime/windows/src/tray-helper.cpp:885-1056` | 进程非 DPI 感知；`CreateRoundRectRgn` 锯齿且半径仅 20.5%；`WM_PAINT` 永远刷蓝底导致红/灰/绿露蓝边；32×32 图标放大发糊；无屏幕夹紧。 | Per-Monitor DPI v2 manifest + GDI+ `UpdateLayeredWindow` 抗锯齿矢量绘制（统一 28% 圆角方形 + 5 态配色/角标）+ 工作区夹紧 + 位置持久化。 |
| **W-07** | **P1** | `ime/windows/src/tray-helper.cpp:702-881` | HUD 缺 `WS_EX_LAYERED` 导致假穿透；硬直角不透明；无 5s 错误展示；预览宽度漏算 `smallWidth`。 | 升级为 `WS_EX_LAYERED \| WS_EX_TRANSPARENT` + GDI+ 10px 圆角半透明深色卡片 + 5s 错误展示。 |
| **W-08** | **P1** | `ime/windows/src/tray-helper.cpp:284-293,898-957` | 托盘图标永驻蓝色、`pipeReader` 跨线程调 `Shell_NotifyIconW` 竞态、缺 `WM_TASKBARCREATED`、菜单项与他端不齐。 | 统一切 UI 线程更新托盘图标与 tooltip；监听 `WM_TASKBARCREATED`；对齐统一菜单项。 |
| **W-09** | **P2** | `ime/windows/src/tray-helper.cpp:179-224,428-541` | `SendInput` `\r\n` 双回车、手写 JSON 破坏代理对（Emoji 乱码）、预览未滤修饰键、`const_cast` UB、外部 helper 存在时重复拉进程。 | 跳过 `\r\n` 的 `\r`、正确拼代理对、预览滤修饰键、可写缓冲、连上管道不重复拉进程。 |
| **W-10** | **P2** | `ime/windows/src/wasapi-recorder.cpp:61-204` | 缺 `--device`/`--list-devices`、无实时 `fflush`、设备失效返回 0、`< 8` 误判。 | 补选麦与枚举、每包 `fflush`、正确退出码、修正 `< 44`。 |
| **W-11** | **P2** | `ime/windows/CMakeLists.txt:19-20`, `compile-check.sh` | 显式链接库与 `#pragma` 漂移、`compile-check.sh` 漏检目标。 | 显式链接 `ole32 oleaut32 uuid`，移除无用库，补全检查脚本。 |

---

### 模块 E：Linux 端输入法（`L-01` ~ `L-09` — 属 Phase 3B，其中 `L-02` 在 Phase 2 收口）

| 编号 | 级别 | 位置 | 问题描述与根因 | 解决方案 |
|---|---|---|---|---|
| **L-01** | **P0** | `ime/linux/src/addon.cpp:242-249` | 非语音输入法激活时 `PostInputMethod` 监听漏调 `keyEvent.filterAndAccept()`，热键/预览键漏进应用。 | `if (handleKey(keyEvent)) keyEvent.filterAndAccept();` |
| **L-02** | **P0** | `ime/linux/src/addon.cpp:224-378` | fcitx5 原生设置页与 Web 设置页互相覆盖（`config_` 启动读一次永不刷新）。 | 精简 `DshSpeechImeConfig` 为单按钮 `ExternalOption`「打开 DSH 语音输入设置…」（调 `settings-web`）。 |
| **L-03** | **P0** | `ime/linux/overlay/` | 缺失同款深色圆角状态/预览/报错 HUD。 | 新增点击穿透的 `OverlayHudWindow`（Qt6 + `LayerShellQt`，Wayland 锚定悬浮球上方/底中，X11 锚定光标附近）。 |
| **L-04** | **P1** | `ime/linux/overlay/overlaymenuwindow.cpp:32-209` | Wayland 右键菜单未移入直接点桌面会永久卡死且 `Esc` 无效；硬编码深色、未按工作区夹紧。 | 增加透明点击捕获背景或键盘 `Esc` + 失焦自动关，按工作区夹紧并对齐统一菜单结构。 |
| **L-05** | **P1** | `ime/linux/src/addon.cpp:118-696` | 残缺热键解析器、`helperSpawned_` 永锁、`closeHelper()` 未清缓冲/状态、`writeJson` `EAGAIN` 半包截断、`clearPreedit` 清错 IC。 | 消费 `linuxHotkeySpec`、支持 `KP_Enter` + `normalize()`、全状态复位、非阻塞写队列、记录 `preeditIc_`。 |
| **L-06** | **P1** | `ime/linux/overlay/iconpainter.cpp:23`, `main.cpp:109-253` | 误把 Win32 直径 `0.41` 当 Qt 半径；托盘图标永不刷新；断连点击误入队等重连触发；托盘菜单缺状态/引擎/取消/确认。 | 改为 `28%` 圆角方形 + 统一 5 态配色/角标；实时 `tray.setIcon()`；断连丢弃点击；对齐统一菜单。 |
| **L-07** | **P1** | `ime/linux/data/dshspeechime.conf:10-14` | `OnDemand=True` 导致首次不切输入法全局热键无效。 | 改为 `OnDemand=False`（保持轻量按需连 helper）。 |
| **L-08** | **P2** | `ime/linux/overlay/overlaywindow.cpp:80-137`, `ibus/dsh_speech_ime.py` | 写死主屏、信号重复绑定、Plasma 屏索引映射、非 KDE Wayland 面板、`LayerShellQt` 强依赖、IBus 骨架缺陷。 | 修复信号断开、按几何匹配屏、支持位置持久化、可选 `LayerShellQt`。 |
| **L-09** | **P2** | `ime/linux/PKGBUILD:11-14`, `addon.cpp:233-365` | `PKGBUILD` 漏声明录音/通知/打开浏览器/Python 依赖，错放 `nlohmann-json`、残留 `zenity`/`kdialog`；`/tmp` 未检属主。 | 修正 `PKGBUILD` 依赖清单与 `/tmp` 权限属主检查。 |

---

### 模块 F：macOS 端输入法（`M-01` ~ `M-10` — 属 Phase 3A）

| 编号 | 级别 | 位置 | 问题描述与根因 | 解决方案 |
|---|---|---|---|---|
| **M-01** | **P0** | `DSHHotKeyTap.swift:92-97`, `DSHMacInputController.swift:48-58` | 录音中按 `Esc` 无法取消（与 HUD 提示矛盾）。 | 在 `recording` 态拦截无修饰键 `keyCode == 53` 发 `cancel`；预览 Enter/Esc 过滤修饰键。 |
| **M-02** | **P0** | `DSHRecorder.swift:56-138` | `vadAutoStop` 在 macOS 彻底失效（内存攒 PCM 停止才写盘）；不支持 `--device`；首次 TCC 等待与 120ms 判定错配。 | 改为流式写 WAV + 停止回填头，支持 `--device`/`--list-devices`，真正启动录音后输出 `ready\n`。 |
| **M-03** | **P0** | `ime/build-macos-package.mjs:121-123`, `build-darwin-helper.mjs:44` | `--universal` 传 `-arch` 给 `swiftc` 直接编译失败；`manifest.json` 写死 `app/node`。 | 双 `-target` 编译 + `xcrun lipo -create` 合并，修正 `manifest.json`。 |
| **M-04** | **P1** | `DSHFloatingMic.swift:117-179` | 50% 纯圆 + SF Symbols + 系统色，与 Win/Linux 截然不同；无手型指针；拖动/缩放无边界夹紧，不监听显示器变化。 | CoreGraphics 绘制统一 28% 圆角方形 + 白色麦克风 + 状态角标 + 统一 Hex；加手型光标、工作区夹紧、屏参监听与位置持久化。 |
| **M-05** | **P1** | `DSHHud.swift:291-483`, `DSHHotKey.swift:62-84` | HUD 视觉文案未对齐、空闲定时器常开、主线程同步 AX 无超时拖累 `CGEventTap`、每次 `refreshUI` 同步读 plist。 | 对齐统一 HUD Token、隐藏时停定时器、AX 设超时并移后台队列、冲突检测缓存异步刷新。 |
| **M-06** | **P1** | `DSHControlClient.swift:70-105` | `send()` 在锁外主线程同步 `Darwin.write`（含 `CGEventTap` 内）且缺 `EINTR` 重试。 | 串行 `DispatchQueue` 异步写队列 + `EINTR` / 部分写循环。 |
| **M-07** | **P1** | `DSHMacInputController.swift:147-168`, `DSHRuntime.swift:530-664` | IMK 降级模式实时 `showState`/`showPreview` 从未被 `DSHRuntime` 调用；写死 `松开结束`。 | `refreshUI()` 在 `!globalUIReady` 时同步驱动 `activeController`，动态文案。 |
| **M-08** | **P1** | `DSHRuntime.swift:96-103`, `ime/helper/settings.ts:73-75` | Swift 与 Node 对 `XDG_CONFIG_HOME` / `DSH_SPEECH_IME_APP_SUPPORT` 解析优先级相反。 | 统一优先级并由 Swift 透传一致路径。 |
| **M-09** | **P1** | `DSHHotKey.swift:129-157`, `DSHInjector.swift:67-109`, `DSHRuntime.swift:367-392` | `Delete`/`Backspace` 键码反置且拒单键 `F5`；`injectText` 主线程 `usleep` 且 `\n` 不转回车；不监测权限撤销；macOS 11–12 键盘设置 URL 失效。 | 对齐键码表、后台注入并处理 `\n`、检测权限撤销、macOS <13 回退旧 URL。 |
| **M-10** | **P2** | `DSHStatusBar.swift`, `DSHRuntime.swift`, `build-macos-package.mjs:256` | 菜单代码重复、死代码、`helper.log` 无上限、废弃 `codesign --deep`。 | 抽统一 `buildUnifiedMenu`、删死代码、日志上限截断、逐目标签名。 |

---

## 三、三端输入法「完全一致」统一设计规范（`ime/shared/ui-spec.json`）

### 3.1 悬浮球（Floating Mic）
- **形状**：圆角方形（Squircle），圆角半径 = 边长 × `28%`，逻辑边长 `20–64 px`（默认 `30 px`），全端 HiDPI 抗锯齿矢量渲染。
- **状态配色与角标**（全状态保留白色麦克风主体 + 右下角白底圆形状态角标）：
  - `idle`：`#1F6FEB`，无角标，100% 不透明
  - `recording`：`#CF222E`，白圆 + 红圆角停止方块，100% 不透明
  - `busy`（`transcribing` / `preparing` / `loading`）：`#6E7781`，白圆 + 灰三点/沙漏，100% 不透明
  - `preview`：`#1A7F37`，白圆 + 绿对勾，100% 不透明
  - `error`（5 秒临时态）：`#D97706`，白圆 + 橙色 `!`，100% 不透明
  - `disconnected`：`#57606A`，白圆 + 灰断连斜杠，70% 不透明
- **交互**：手型光标、置顶不抢焦点、4 px 拖动阈值、三端工作区夹紧、拖动后位置持久化（显隐默认每次启动可见）、断连点击不入队。

### 3.2 状态悬浮窗（Status HUD）
- **样式**：背景 `#1C1C20` @ 92% 不透明度、圆角 `10 px`、`1 px` 描边 `rgba(255,255,255,0.12)`、柔和阴影、真点击穿透、内边距 `12 × 14 px`、宽 `220–420 px`、主行 `14px Semibold`、副行 `12px Regular` (`#BEBEC6`)。
- **状态文案与主色**：
  - `recording`：`● 录音中…`（`#FF9E94`） / `松开结束 · Esc 取消` 或 `再次点击或按键结束 · Esc 取消`
  - `transcribing`：`… 识别中`（`#FFD88A`） / `正在转换语音…`
  - `preparing` / `loading`：`… 准备中`（`#B6CCFF`） / `正在加载语音模型…`
  - `preview`：`<识别文本>`（`#F5F5F5`） / `Enter 上屏 · Esc 取消`
  - `error`（独立 5 秒不被 `idle` 冲掉）：`<错误摘要>`（`#FF8A80`） / `语音输入失败`
  - 目标名可用时副行拼接 ` · 输入到：<目标名>`；Linux Wayland 锚定悬浮球上方（或底中），X11/Win/macOS 跟随光标或鼠标。

### 3.3 托盘 / 状态栏与右键菜单
- 托盘/状态栏图标三端均随状态实时更新；菜单顺序与文案逐字统一：
  1. `状态：<状态标签>`（禁用）
  2. `引擎：<显示名>[（未准备）]`（禁用）
  3. *(可选)* `最近错误：<前 40 字>`（禁用）
  4. *(可选)* `提示：<平台告警>`（禁用）
  5. `---`
  6. *(录音中)* `取消录音` / *(预览中)* `确认上屏`、`取消预览` + `---`
  7. `打开设置…`
  8. `隐藏麦克风悬浮窗` / `显示麦克风悬浮窗`
  9. `打开配置目录`
  10. *(平台需要时)* `权限与授权…`
  11. `---`
  12. `退出`

### 3.4 统一共享 Web 设置中心（`ime/settings-web/`）
1. 顶部标题 `DSH 语音输入法设置` + 双状态胶囊（语音引擎状态 + 遥控器状态）；
2. 卡片 1 **语音引擎与模型管理**：引擎列表（CPU/GPU 标签）、准备状态、进度条、「准备当前模型」/「取消准备」、折叠「准备锁管理」（二次确认清除）；
3. 卡片 2 **录音与听写设置**：语言、录音麦克风选择、热键录制（按当前平台键码表校验 + macOS 冲突告警）、触发方式、自动上屏/预览、末尾静音自停、最大录音时长、热词开关与热词列表（上限 400，移除内部 `hotwordsModels` 框）；
4. 卡片 3 **悬浮窗与外观**：悬浮球大小（20–64 px）、状态悬浮窗 HUD 开关、「重置悬浮球位置」；
5. 卡片 4 **系统权限与环境诊断**（独立常显，不藏在遥控器里，支持 `{ fresh: true }` 刷新）；
6. 卡片 5 **遥控器设置（默认折叠关闭）**：保留 G9N9N SVG 与 14 键映射。

---

## 四、分阶段实施路线

- **Phase 0（引擎与平台底座修复）**：处理 `E-01` ~ `E-16`。
- **Phase 1（统一 UI 规范、控制协议与遥控器修补）**：处理 `H-01` ~ `H-07`、`H-12`、`R-01` ~ `R-07`，落盘 `ime/shared/ui-spec.json`。
- **Phase 2（统一 Web 设置中心与清理）**：处理 `H-08` ~ `H-11`、`L-02`，重构 `ime/settings-web/`，删除 `settings-ui.ts`/`settings.ps1`，抽取 `ime/scripts/package-common.mjs`。
- **Phase 3（三端原生外壳对齐）**：3A macOS (`M-01`~`M-10`)、3B Linux (`L-01`,`L-03`~`L-09`)、3C Windows (`W-01`~`W-11`)。
- **Phase 4（全量回归测试与文档同步）**：新增引擎与三端契约测试，产出构建产物并同步 README。

---

## 五、实施与验收状态汇总

> 汇总日期：2026-12-24（任务组 `G001`，Base Commit `d306d85`）。本节仅追加实施与验收状态，第一至四章的原有审计内容和 67 项问题清单保持不变。

### 5.1 分阶段落地状态

| 阶段 | 范围 | 落地内容 | 状态 |
|---|---|---|---|
| Phase 0 | `E-01`~`E-16` | 共享引擎与多平台底座修复：Vulkan 门禁、显存账本、进程树终止、provider 契约、健康检查、可取消启动轮询、平台抽象、镜像与跨平台测试夹具 | 已完成 |
| Phase 1 | `H-01`~`H-07`、`H-12`、`R-01`~`R-07` | 统一控制协议（`preserveError`、`triggerSource`、`providerName`、`hudEnabled`、`floatingMicPosition`、`set-mic-position`、`shutdown`）、`ime/shared/ui-spec.json`、`ime/helper/ui-spec.ts`、遥控器串行队列与三端键码对齐 | 已完成 |
| Phase 2 | `H-08`~`H-11`、`L-02` | 统一 Web 设置中心 `ime/settings-web/`（模型准备与准备锁、选麦、热键录制、HUD/悬浮窗外观、位置重置、独立权限诊断），删除 `ime/helper/settings-ui.ts` 与 `ime/windows/settings.ps1`，抽取公共打包模块 `ime/scripts/package-common.mjs` | 已完成 |
| Phase 3A | `M-01`~`M-10` | macOS IMK 悬浮球/HUD/菜单/流式录音/选麦/Universal 构建对齐 | 已完成（`G001-T01` pass） |
| Phase 3B | `L-01`、`L-03`~`L-09` | Linux fcitx5 插件、Qt6 统一悬浮球、新增 `OverlayHudWindow`、统一菜单与 IBus/PKGBUILD 修复 | 已完成（`G001-T02` pass） |
| Phase 3C | `W-01`~`W-11` | Windows 托盘/GDI+ 28% 悬浮球与半透明 HUD、Per-Monitor DPI v2、TSF、WASAPI 选麦、安装包 | 已完成（`G001-T03` pass） |
| Phase 4 | 三端契约回归与文档收口 | 新增 `tests/ime-three-platform-alignment.spec.ts`（5 例）与 `tests/ime-packaging.spec.ts`（3 例），同步 `README.md`、`ime/macos/README.md`、`ime/windows/README.md` 与本文件 | 已完成（`G001-T04` pass） |

### 5.2 验收命令与结果

| 验收项 | 命令 | 结果 |
|---|---|---|
| 类型检查与构建 | `pnpm typecheck && pnpm build && pnpm build:ime` | rc=0 |
| 全量回归 | `pnpm test` | rc=0：Test Files 41 passed / 1 skipped，Tests 487 passed / 5 skipped / 0 failed |
| macOS 裁判 | `node .tasks/G001-three-platform-ime-alignment/G001-T01-macos-native-alignment/verify_macos_native.mjs` | 8/8 passed，rc=0 |
| Linux 裁判 | `node .tasks/G001-three-platform-ime-alignment/G001-T02-linux-native-alignment/verify_linux_native.mjs` | 8/8 passed，rc=0 |
| Windows 裁判 | `node .tasks/G001-three-platform-ime-alignment/G001-T03-windows-native-alignment/verify_windows_native.mjs` | 10/10 passed，rc=0（宿主无 MSVC，原生编译检查按裁判规则跳过） |
| 相位 4 收口裁判 | `node .tasks/G001-three-platform-ime-alignment/G001-T04-cross-platform-qa-and-docs/verify_phase4_closure.mjs` | 5/5 passed，rc=0 |

环境说明：本机 `workspace-write` 沙箱拒绝 `/bin/ps`（`Operation not permitted`），会让两个既有 Phase 0 用例（`processCommandLine` / `looksLikeOurServer`）假失败；Xcode 自带 `python3 -m py_compile` 需要写工作区外的字节码缓存，也会让 T02 裁判的 `L-08` 假失败。上述两项已申请一次完整权限、按原命令复跑并取得表中全绿结果，期间未修改任何测试或放宽断言。

### 5.3 结论

`G001` 的四个子任务（T01 macOS、T02 Linux、T03 Windows、T04 跨端 QA 与文档）均按 `Base Commit d306d85` 的契约完成。三端视觉、菜单、控制协议与打包契约已由自动化回归测试锁定；`ime/shared/ui-spec.json` 是唯一视觉真相源；DSH 插件发布包（`package.json` 的 `files`）与 IME/`.tasks`/`docs` 保持零耦合。

